//! Whether something is still working in a workspace: the processes using it
//! now, and where its claim was taken.
//!
//! `finish` removes a workspace. A process still inside it (an agent's shell,
//! an editor, a duplicate harness of the same session) would lose its directory
//! and any edit it has not saved. [`live_users`] reads `/proc`, so it sees what
//! this process can see: processes of this user in this PID namespace. An agent
//! box runs in its own PID namespace under a remapped user, so its processes
//! are invisible from the host and from every other box; [`this_place`] names
//! the namespace a claim was taken in, so a `finish` from another one can be
//! told apart. [`this_boot`] names the kernel boot it was taken in: a PID
//! namespace, and every process in it, ends with its boot, so a claim taken
//! on this host in a boot that has ended has nothing left working anywhere
//! ([`taken`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A process with its working directory or an open file inside a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveUser {
    pub pid: u32,
    pub command: String,
    /// The working directory or open file that lies inside the directory.
    pub path: PathBuf,
}

impl std::fmt::Display for LiveUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "pid {} ({}) at {}",
            self.pid,
            self.command,
            self.path.display()
        )
    }
}

/// The variable a harness names its session by, and its value, as this
/// process sees them.
pub type Session<'a> = (&'a str, &'a str);

/// Programs that run a command on someone's behalf without being a harness:
/// shells and wrappers between a harness and the `knives` it runs.
const PASS_THROUGH: [&str; 19] = [
    "direnv",
    "tmux",
    "sh",
    "bash",
    "dash",
    "zsh",
    "fish",
    "ksh",
    "brush",
    "env",
    "timeout",
    "nice",
    "nohup",
    "stdbuf",
    "xargs",
    "setsid",
    "sudo",
    "script",
    "systemd-run",
];

/// The processes using `directory`, except the caller's own.
///
/// The caller's own are this process and its ancestors, and, when a harness
/// names the session (`session`), the processes its harness started that carry
/// the same session: its language servers and background jobs. The harness is
/// the nearest ancestor that is not a shell or a wrapper (`PASS_THROUGH`);
/// harnesses differ in whether their own environment carries the session, so
/// the environment cannot mark the boundary. A duplicate harness of the same
/// session is outside that harness's process tree, so it and what it started
/// are counted, even where both inherited the session from one launcher.
///
/// Empty where `/proc` cannot be read (not Linux).
///
/// The kernel reports each path the way its process reached it, through
/// whichever mount, so a process counts when its path is inside any spelling
/// of `directory` ([`crate::spelling::every`]): one working in `~/src/x`,
/// a bind mount of `/data/src/x`, works in `/data/src/x`.
pub fn live_users(directory: &Path, session: Option<Session<'_>>) -> Vec<LiveUser> {
    let spellings = crate::spelling::every(directory);
    if spellings.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let pids: Vec<u32> = entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    let users: Vec<LiveUser> = pids
        .iter()
        .filter_map(|&pid| using(pid, &spellings))
        .collect();
    if users.is_empty() {
        return users;
    }
    let parents: HashMap<u32, u32> = pids
        .iter()
        .filter_map(|&pid| Some((pid, parent_of(pid)?)))
        .collect();
    let own = ancestry(std::process::id(), &parents);
    let harness = session.and_then(|session| {
        own.iter()
            .skip(1)
            .find(|&&pid| !PASS_THROUGH.contains(&comm_of(pid).as_str()))
            .map(|&harness| (harness, session))
    });
    users
        .into_iter()
        .filter(|user| {
            !own.contains(&user.pid)
                && !harness.is_some_and(|(root, session)| {
                    ancestry(user.pid, &parents).contains(&root) && carries(user.pid, session)
                })
        })
        .collect()
}

/// The processes using `directory` that are not this run's own, with the
/// harness session read from the environment.
///
/// [`live_users`] takes the session as an argument so a test can state one;
/// every caller outside a test wants the one this process runs under, and
/// two of them spelled the same two steps.
pub fn others_using(directory: &Path) -> Vec<LiveUser> {
    let session = crate::commands::claim::harness_session();
    live_users(
        directory,
        session
            .as_ref()
            .map(|(name, value)| (*name, value.as_str())),
    )
}

/// The program name of `pid`, as `/proc/<pid>/comm` gives it.
fn comm_of(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|comm| comm.trim().to_owned())
        .unwrap_or_default()
}

/// This machine's host name, as the kernel gives it.
pub(crate) fn host_name() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

/// This process's place: the host name and the PID namespace it runs in. Two
/// processes in one place can see each other in `/proc`; an agent box is a
/// place of its own.
pub fn this_place() -> String {
    let host = host_name();
    let namespace = std::fs::read_link("/proc/self/ns/pid").map_or_else(
        |_| "pid:[unknown]".to_owned(),
        |link| link.display().to_string(),
    );
    format!("{host} {namespace}")
}

/// This kernel's boot: the id Linux draws at random as it boots
/// (`/proc/sys/kernel/random/boot_id`), or `None` where it cannot be read.
///
/// Every container on one kernel reads the same id, and a kernel that boots
/// again reads a new one. A pod made again after a restart, and a host that
/// booted again, read a new id under the same host name.
pub fn this_boot() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// Where a claim was taken, seen from this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// In this place: this host's PID namespace that this process runs in,
    /// in this boot or in a boot the claim does not record.
    Here,
    /// On this host, in a boot that has ended. The PID namespace it was
    /// taken in, and every process of it, ended with that boot, so nothing
    /// of that place can still work in the workspace.
    EndedBoot,
    /// In a place whose processes this one cannot see and whose end nothing
    /// shows: another host, another PID namespace of this boot, or another
    /// PID namespace of this host in a boot the claim does not record.
    Elsewhere,
}

/// Where a claim taken in `place` during `boot` was taken, seen from this
/// process.
///
/// `place` is a [`this_place`], and `boot` a [`this_boot`] where the claim
/// records one. `same_machine` says whether the claim was taken by the
/// ledger git directory this process reads it through, or kept in this
/// config home's own state file.
pub fn taken(place: &str, boot: Option<&str>, same_machine: bool) -> Taken {
    taken_from(
        (place, boot),
        (&this_place(), this_boot().as_deref()),
        same_machine,
    )
}

/// [`taken`] for a claim taken in `(place, boot)`, seen from the place and
/// boot `(here, now)`.
///
/// A boot other than `now` has ended only where the claim's host is this
/// one: a host runs one boot at a time. A host name alone does not show
/// that, since two live hosts can carry one name, or one name in full and
/// the other its first label: the claim must also be `same_machine`'s, a
/// machine being one ledger git directory on one host. Then the host is
/// the one its name names, letter case aside, or by its first label where
/// the name was given in full in one boot and shortened in the next
/// (INFRA-5936). Another host's boot, and a boot either side does not
/// record, say nothing: the claim is taken where it is taken.
fn taken_from(
    (place, boot): (&str, Option<&str>),
    (here, now): (&str, Option<&str>),
    same_machine: bool,
) -> Taken {
    let ended = matches!((boot, now), (Some(boot), Some(now)) if !boot.is_empty() && boot != now);
    if ended && same_machine && same_host(place, here) {
        Taken::EndedBoot
    } else if place == here {
        Taken::Here
    } else {
        Taken::Elsewhere
    }
}

/// Whether the places `one` and `other` carry one host name, the text before
/// the last space: the same name letter case aside, or one a single label
/// and the first label of the other. Two full names that differ past their
/// first label name two hosts, and an empty name none.
fn same_host(one: &str, other: &str) -> bool {
    let (one, other) = (host_of(one), host_of(other));
    let shortened = |full: &str, short: &str| {
        !short.contains('.')
            && full
                .split('.')
                .next()
                .is_some_and(|first| first.eq_ignore_ascii_case(short))
    };
    !one.is_empty()
        && !other.is_empty()
        && (one.eq_ignore_ascii_case(other) || shortened(one, other) || shortened(other, one))
}

/// The host name of `place` ([`this_place`]): the text before its last
/// space, or all of it where it holds none.
fn host_of(place: &str) -> &str {
    place.rsplit_once(' ').map_or(place, |(host, _)| host)
}

/// What of `pid` lies inside the directory spelled `spellings`: its working
/// directory, else the first open file there. `None` for a process this user
/// cannot inspect.
fn using(pid: u32, spellings: &[PathBuf]) -> Option<LiveUser> {
    let inside_directory =
        |path: &Path| spellings.iter().any(|spelling| path.starts_with(spelling));
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let inside = std::fs::read_link(proc.join("cwd"))
        .ok()
        .filter(|cwd| inside_directory(cwd))
        .or_else(|| {
            std::fs::read_dir(proc.join("fd"))
                .ok()?
                .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
                .map(|target| {
                    let shown = target.to_string_lossy();
                    shown
                        .strip_suffix(" (deleted)")
                        .map_or_else(|| target.clone(), PathBuf::from)
                })
                .find(|target| inside_directory(target))
        })?;
    Some(LiveUser {
        pid,
        command: command_of(pid),
        path: inside,
    })
}

/// The command line of `pid`, shortened for a refusal line.
fn command_of(pid: u32) -> String {
    let line = std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|bytes| {
            bytes
                .split(|&byte| byte == 0)
                .filter(|part| !part.is_empty())
                .map(String::from_utf8_lossy)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let line = if line.is_empty() { comm_of(pid) } else { line };
    let line = if line.is_empty() {
        "?".to_owned()
    } else {
        line
    };
    match line.char_indices().nth(120) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line,
    }
}

/// The parent of `pid`, from `/proc/<pid>/stat`: the field after the state,
/// which follows the command name's closing parenthesis.
fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// `pid` and its ancestors, nearest first.
fn ancestry(pid: u32, parents: &HashMap<u32, u32>) -> Vec<u32> {
    let mut chain = vec![pid];
    let mut current = pid;
    while let Some(parent) = parents
        .get(&current)
        .copied()
        .or_else(|| parent_of(current))
    {
        if parent == 0 || chain.contains(&parent) {
            break;
        }
        chain.push(parent);
        current = parent;
    }
    chain
}

/// Whether `pid`'s environment names `session`.
fn carries(pid: u32, (name, value): Session<'_>) -> bool {
    let wanted = format!("{name}={value}");
    std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|environ| {
        environ
            .split(|&byte| byte == 0)
            .any(|entry| entry == wanted.as_bytes())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_inside_the_directory_is_a_live_user() {
        let _lock = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("tempdir");
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .current_dir(directory.path())
            .spawn()
            .expect("spawn sleep");
        let users = live_users(directory.path(), None);
        let _ = child.kill();
        let _ = child.wait();
        assert!(users.iter().any(|user| user.pid == child.id()), "{users:?}");
    }

    #[test]
    fn this_process_inside_the_directory_is_not() {
        // A child another test is starting holds a copy of every file this
        // process has open, the held one too, until it execs: the lock keeps
        // every test that starts one out until this one is done.
        let _lock = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("tempdir");
        let file = std::fs::File::create(directory.path().join("held")).expect("create");
        let users = live_users(directory.path(), None);
        drop(file);
        assert!(users.is_empty(), "{users:?}");
    }

    #[test]
    fn a_place_names_the_host_and_the_pid_namespace() {
        assert!(this_place().contains(" pid:["), "{}", this_place());
    }

    #[test]
    fn this_boot_is_the_id_linux_drew_for_this_boot() {
        let read =
            std::fs::read_to_string("/proc/sys/kernel/random/boot_id").expect("read the boot id");
        assert_eq!(this_boot().as_deref(), Some(read.trim()));
    }

    const HERE: &str = "box-one pid:[4026532285]";
    const NOW: &str = "f59b7406-18ee-4e2e-b90d-b335047e5e25";
    const ENDED: &str = "3a0c9f1e-7d4b-4c2a-9e8f-5b6d7c8e9f00";

    #[test]
    fn a_claim_is_judged_by_its_host_its_boot_and_its_namespace() {
        let rows = [
            // This place, in this boot or a boot it does not record.
            ("box-one pid:[4026532285]", Some(NOW), Taken::Here),
            ("box-one pid:[4026532285]", None, Taken::Here),
            // Another namespace of this host in a boot that has ended: a pod
            // made again after a restart reads a new boot and namespace.
            ("box-one pid:[4026532292]", Some(ENDED), Taken::EndedBoot),
            // The same namespace number in a boot that has ended names
            // another namespace, which ended with its boot.
            ("box-one pid:[4026532285]", Some(ENDED), Taken::EndedBoot),
            // The host named in full in the boot that has ended, by its
            // first label in this one (INFRA-5936), or in other letter case.
            (
                "box-one.zone.internal pid:[4026531836]",
                Some(ENDED),
                Taken::EndedBoot,
            ),
            ("BOX-ONE pid:[4026531836]", Some(ENDED), Taken::EndedBoot),
            // Another namespace of this boot: an agent box this place cannot
            // see, which may still run.
            ("box-one pid:[4026532292]", Some(NOW), Taken::Elsewhere),
            // Another namespace of this host, in a boot it does not record.
            ("box-one pid:[4026532292]", None, Taken::Elsewhere),
            ("box-one pid:[4026532292]", Some(""), Taken::Elsewhere),
            // Another host, whatever its boot: it runs boots of its own.
            ("box-two pid:[4026532285]", Some(ENDED), Taken::Elsewhere),
            ("box-one-b pid:[4026532285]", Some(ENDED), Taken::Elsewhere),
            ("box-two pid:[4026532285]", None, Taken::Elsewhere),
        ];
        for (place, boot, expected) in rows {
            assert_eq!(
                taken_from((place, boot), (HERE, Some(NOW)), true),
                expected,
                "{place:?} during {boot:?}"
            );
        }
    }

    #[test]
    fn no_boot_ended_where_this_one_cannot_be_read() {
        assert_eq!(
            taken_from(
                ("box-one pid:[4026532292]", Some(ENDED)),
                (HERE, None),
                true
            ),
            Taken::Elsewhere
        );
    }

    #[test]
    fn two_full_host_names_that_differ_past_their_first_label_are_two_hosts() {
        let here = "ip-10-0-0-1.us-west-2.compute.internal pid:[4026531836]";
        assert_eq!(
            taken_from(
                ("ip-10-0-0-1.ec2.internal pid:[4026531836]", Some(ENDED)),
                (here, Some(NOW)),
                true
            ),
            Taken::Elsewhere
        );
        assert_eq!(
            taken_from(
                ("ip-10-0-0-1 pid:[4026531836]", Some(ENDED)),
                (here, Some(NOW)),
                true
            ),
            Taken::EndedBoot
        );
    }

    #[test]
    fn a_boot_has_ended_only_where_this_machine_took_the_claim() {
        // Two live hosts can carry one name, or `box-one` and
        // `box-one.zone.internal`, at once: their two boots are both
        // running, so a host name alone shows no boot has ended.
        for (place, same_machine, expected) in [
            ("box-one pid:[4026532292]", true, Taken::EndedBoot),
            ("box-one pid:[4026532292]", false, Taken::Elsewhere),
            // The same place is this one, whoever took the claim in it.
            ("box-one pid:[4026532285]", false, Taken::Here),
            ("BOX-ONE pid:[4026531836]", false, Taken::Elsewhere),
            (
                "box-one.zone.internal pid:[4026531836]",
                true,
                Taken::EndedBoot,
            ),
            (
                "box-one.zone.internal pid:[4026531836]",
                false,
                Taken::Elsewhere,
            ),
        ] {
            assert_eq!(
                taken_from((place, Some(ENDED)), (HERE, Some(NOW)), same_machine),
                expected,
                "{place:?}, same machine: {same_machine}"
            );
        }
    }
}
