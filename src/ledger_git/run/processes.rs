//! What a ledger fetch or push's processes do, as `/proc` shows them: which
//! processes are the command's, whether they are at work, and how to end
//! them all ([`super::run_until`]'s watchdog).

use std::io::Read as _;
use std::path::Path;

use rustix::process::{Pid, Signal};

/// How many bytes of `/proc`'s directory entries a look reads at a time:
/// some 250 entries of a process id each, so a machine of a thousand
/// processes is listed in four reads ([`Processes::list`]).
#[cfg(target_os = "linux")]
const LISTING_BYTES: usize = 8192;

/// What a command's processes have done so far, as `/proc` shows them:
/// which they are ([`Processes`]), and how many bytes they have read and
/// written through read and write calls (`rchar` and `wchar` of
/// `/proc/<pid>/io`, which count files, pipes and an ssh connection, and
/// take in the children each process has waited for). Two looks that
/// differ mean the command did something in between: a fetch's data flows
/// through a pipe from `git-remote-https` to git, a push's the other way,
/// and a hook or credential helper starts processes and reads files. A
/// socket read with `recv` or written with `send`, as an HTTP library may
/// do, is not counted; what goes through it goes through that pipe too.
/// Nor are bytes moved with `splice`: the CI runner's `cat` (Ubuntu 26.04)
/// moved 4 KiB through a pipe with no change to the counters, which a
/// splice explains. A hook that only moves bytes so for a minute is ended
/// as idle, as the fixed minute before it ended every fetch and push.
///
/// CPU time does not count: a process waiting on a socket still wakes for
/// its timers. A push to an address that never answered gained a CPU tick
/// every twelve seconds or so while its bytes stood still (an agent pod,
/// 2026-12-20).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Activity {
    /// How many processes the command has; 0 where `/proc` shows none.
    members: u32,
    /// The sum of their process ids, so that one exiting and another
    /// starting between two looks still tell them apart.
    pids: u64,
    /// The bytes they have read and written, of those whose bytes `/proc`
    /// gives.
    bytes: u64,
    /// How many of them `/proc` gives no bytes for: their `/proc/<pid>/io`
    /// cannot be read. A process that is not dumpable (one that made itself
    /// so, or runs a setuid binary) shows in `stat` with its group while its
    /// `io` is refused (an agent pod, 2026-12-20), and a kernel without I/O
    /// accounting has no `io` at all.
    unread: u32,
}

impl Activity {
    /// Whether this look saw what the command was doing: at least one of
    /// its processes, and the bytes of each. Only then may the command be
    /// called idle ([`super::Cutoff::Idle`]); otherwise it is
    /// [`super::Cutoff::Unseen`].
    pub(super) const fn seen(&self) -> bool {
        self.members > 0 && self.unread == 0
    }
}

/// A command's processes, as a look at `/proc` lists them: those in its
/// process group, and each descended from one of them by parent links, to
/// any depth. A look reuses the list and the path the last one allocated,
/// and reads `/proc`'s entries into a buffer on the stack, so once the list
/// has grown to fit the machine's processes, a look allocates nothing: a
/// watch looks at every process of the machine every few seconds.
///
/// A look trusts `/proc` only where it shows this process's own pid
/// namespace ([`proc_is_ours`]). Through any other it lists nothing, so it
/// never calls the command idle ([`super::Cutoff::Unseen`]), and an end
/// kills the command's process group alone.
#[derive(Debug)]
pub(super) struct Processes {
    /// Whether `/proc` shows this process's own pid namespace.
    ours: bool,
    /// Every process the last look listed, the command's first.
    listed: Vec<Listed>,
    /// How many at the front of `listed` are the command's.
    count: usize,
    /// The path of the `/proc` file being read.
    path: String,
}

/// One process as its `/proc/<pid>/stat` gives it.
#[derive(Debug, Clone, Copy)]
struct Listed {
    pid: i32,
    parent: i32,
    group: i32,
}

impl Processes {
    /// Looks at `/proc` as this process finds it ([`proc_is_ours`]).
    pub(super) fn new() -> Self {
        Self::seeing(proc_is_ours())
    }

    /// Looks that list what `/proc` shows only where `ours`, where it shows
    /// this process's own pid namespace.
    const fn seeing(ours: bool) -> Self {
        Self {
            ours,
            listed: Vec::new(),
            count: 0,
            path: String::new(),
        }
    }

    /// What the command in `group` has done, as `/proc` shows it now.
    pub(super) fn activity(&mut self, group: Pid) -> Activity {
        let mut buffer = [0; 512];
        self.look(group, &mut buffer);
        let mut activity = Activity::default();
        for index in 0..self.count {
            let Some(&process) = self.listed.get(index) else {
                break;
            };
            let bytes = self
                .read(process.pid, "io", &mut buffer)
                .and_then(bytes_moved);
            activity.members += 1;
            activity.unread += u32::from(bytes.is_none());
            activity.pids = activity
                .pids
                .wrapping_add(process.pid.unsigned_abs().into());
            activity.bytes = activity.bytes.wrapping_add(bytes.unwrap_or(0));
        }
        activity
    }

    /// End the command in `group`: SIGKILL to the group, and to each of its
    /// processes outside it that a look lists, which it does only through
    /// this process's own `/proc`. They are listed first, while the parents
    /// that make them the command's still live.
    pub(super) fn end(&mut self, group: Pid) {
        self.look(group, &mut [0; 512]);
        // Already gone is as good as ended.
        let _ = rustix::process::kill_process_group(group, Signal::KILL);
        let outside = self
            .listed
            .iter()
            .take(self.count)
            .filter(|process| process.group != group.as_raw_pid());
        for process in outside {
            if let Some(pid) = Pid::from_raw(process.pid) {
                let _ = rustix::process::kill_process(pid, Signal::KILL);
            }
        }
    }

    /// List every process `/proc` shows, and put the command's first; list
    /// none where `/proc` is not this process's own pid namespace's, or
    /// could not be listed to its end: a list cut short could leave out the
    /// command's processes and read as one gone idle.
    fn look(&mut self, group: Pid, buffer: &mut [u8]) {
        self.listed.clear();
        self.count = 0;
        if self.ours && !self.list(buffer) {
            self.listed.clear();
        }
        self.count = take_in(&mut self.listed, group.as_raw_pid());
    }

    /// Add to `listed` every process `/proc` shows, reading its entries
    /// [`LISTING_BYTES`] at a time into a buffer on the stack
    /// ([`rustix::fs::RawDir`]), where the standard library allocates for
    /// each entry; whether the listing reached its end.
    #[cfg(target_os = "linux")]
    fn list(&mut self, buffer: &mut [u8]) -> bool {
        use rustix::fs::{Mode, OFlags, RawDir};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let Ok(directory) = rustix::fs::open(c"/proc", flags, Mode::empty()) else {
            return false;
        };
        let mut names = [std::mem::MaybeUninit::uninit(); LISTING_BYTES];
        let mut entries = RawDir::new(directory, &mut names);
        while let Some(entry) = entries.next() {
            let Ok(entry) = entry else {
                return false;
            };
            let Some(pid) = entry
                .file_name()
                .to_str()
                .ok()
                .and_then(|name| name.parse().ok())
            else {
                continue;
            };
            if let Some((parent, in_group)) =
                self.read(pid, "stat", buffer).and_then(parent_and_group)
            {
                self.listed.push(Listed {
                    pid,
                    parent,
                    group: in_group,
                });
            }
        }
        true
    }

    /// No `/proc` to list off Linux: nothing listed.
    #[cfg(not(target_os = "linux"))]
    const fn list(&mut self, _: &mut [u8]) -> bool {
        false
    }

    /// The start of `/proc/<pid>/<name>`, as much of it as `buffer` holds;
    /// `None` where it cannot be read.
    fn read<'b>(&mut self, pid: i32, name: &str, buffer: &'b mut [u8]) -> Option<&'b [u8]> {
        use std::fmt::Write as _;
        self.path.clear();
        write!(self.path, "/proc/{pid}/{name}").ok()?;
        let read = std::fs::File::open(&self.path)
            .and_then(|mut file| file.read(buffer))
            .ok()?;
        buffer.get(..read)
    }
}

/// Whether `/proc` shows this process's own pid namespace: its `self` link
/// names this process's pid.
///
/// A process in a pid namespace nested in another can see a `/proc`
/// mounted for the outer one, which names each process by its pid there. A
/// look through it would count strangers' work as the command's, and a kill
/// by one of its pids could reach any process here, this namespace's init
/// among them.
fn proc_is_ours() -> bool {
    std::fs::read_link("/proc/self").is_ok_and(|link| names_pid(&link, std::process::id()))
}

/// Whether `link`, as a `/proc/self` link reads, names the pid `pid`.
fn names_pid(link: &Path, pid: u32) -> bool {
    link.to_str().and_then(|text| text.parse::<u32>().ok()) == Some(pid)
}

/// Move to the front of `listed` the processes in `group` and each whose
/// parent is one moved there, to any depth; how many they are.
fn take_in(listed: &mut [Listed], group: i32) -> usize {
    let mut taken = 0;
    loop {
        let before = taken;
        for index in before..listed.len() {
            let Some(&candidate) = listed.get(index) else {
                break;
            };
            let theirs = listed.get(..taken).unwrap_or_default();
            if candidate.group == group
                || theirs.iter().any(|process| process.pid == candidate.parent)
            {
                listed.swap(taken, index);
                taken += 1;
            }
        }
        if taken == before {
            return taken;
        }
    }
}

/// The parent and the process group a `/proc/<pid>/stat` line names: the
/// second and third fields after the closing parenthesis of the command
/// name (state, parent, group). The name may hold parentheses itself, and
/// nothing after it does; what follows it is ASCII.
fn parent_and_group(stat: &[u8]) -> Option<(i32, i32)> {
    let close = stat.iter().rposition(|&byte| byte == b')')?;
    let mut fields = std::str::from_utf8(stat.get(close + 1..)?)
        .ok()?
        .split_ascii_whitespace()
        .skip(1);
    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
}

/// `rchar` and `wchar` of a `/proc/<pid>/io`, added together; `None` where
/// it does not give both, so a file of another shape is never read as no
/// bytes moved.
fn bytes_moved(io: &[u8]) -> Option<u64> {
    let io = std::str::from_utf8(io).ok()?;
    let count = |name: &str| {
        io.lines()
            .find_map(|line| line.strip_prefix(name))?
            .parse::<u64>()
            .ok()
    };
    Some(count("rchar: ")?.wrapping_add(count("wchar: ")?))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::config::test_support::environment_lock;

    /// A look at the command in `group`, as `watch` takes one.
    fn look(group: Pid) -> Activity {
        Processes::new().activity(group)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_look_at_a_group_sees_its_bytes_move_and_sees_them_stand_still() {
        let _lock = environment_lock();
        // Given: a shell in a process group of its own, reading a pipe with
        // its `read`, which takes each byte with a read call, which the
        // counters count. The `cat` of Ubuntu 26.04, the CI runner, moved
        // 4 KiB through a pipe with no change to them (2026-12-21): it
        // splices.
        let mut shell = Command::new("sh")
            .args(["-c", "IFS= read -r line"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let group = Pid::from_child(&shell);

        // When: nothing is written to it. Then: two looks in a row agree,
        // once it is past its start, and see the one process and its bytes.
        let began = Instant::now();
        let mut last = look(group);
        let still = loop {
            std::thread::sleep(Duration::from_millis(200));
            let now = look(group);
            if now == last || began.elapsed() > Duration::from_secs(10) {
                break now;
            }
            last = now;
        };
        assert_eq!(still, last, "two looks never agreed");
        assert_eq!(still.members, 1);
        assert!(still.seen(), "{still:?}");

        // When: 4 KiB pass through it. Then: a look differs once the shell has
        // had the CPU to read them, which a loaded machine can delay.
        shell
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&[b'x'; 4096])
            .unwrap();
        let written = Instant::now();
        let moved = loop {
            std::thread::sleep(Duration::from_millis(50));
            let now = look(group);
            if now.bytes >= still.bytes + 4096 || written.elapsed() > Duration::from_secs(10) {
                break now;
            }
        };
        assert_eq!(moved.members, 1);
        assert!(
            moved.bytes >= still.bytes + 4096,
            "{still:?} then {moved:?}"
        );

        // When: it has exited. Then: a look sees no process.
        drop(shell.stdin.take());
        shell.wait().unwrap();
        assert_eq!(look(group), Activity::default());
    }

    #[test]
    fn only_a_proc_self_link_naming_this_processs_pid_is_its_own_namespaces() {
        // Given: this process's pid, as its own pid namespace numbers it.
        let pid = 4242;

        // Then: a `/proc/self` link naming it shows this namespace; one
        // naming another pid, or no pid, does not.
        assert!(names_pid(Path::new("4242"), pid));
        assert!(!names_pid(Path::new("17"), pid));
        assert!(!names_pid(Path::new("self"), pid));
        assert!(!names_pid(Path::new(""), pid));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_look_through_another_namespaces_proc_sees_nothing_and_its_end_kills_the_group_alone() {
        let _lock = environment_lock();
        // Given: `cat` in a process group of its own, waiting on its stdin,
        // and this process's `/proc`, which is its own namespace's.
        assert!(proc_is_ours());
        let mut cat = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let group = Pid::from_child(&cat);

        // When: it is looked at as through a `/proc` of another namespace,
        // and through this one.
        let blind = Processes::seeing(false).activity(group);
        let seeing = Processes::new().activity(group);

        // Then: the first sees no process, so it can never call the command
        // idle; the second sees `cat`.
        assert_eq!(blind, Activity::default());
        assert!(!blind.seen());
        assert_eq!(seeing.members, 1);

        // When: it is ended as through the first. Then: its group is killed
        // all the same.
        Processes::seeing(false).end(group);
        let status = cat.wait().unwrap();
        assert_eq!(status.signal(), Some(Signal::KILL.as_raw()), "{status:?}");
    }

    #[test]
    fn a_stat_line_names_its_parent_and_group_after_the_last_parenthesis() {
        // Given: stat lines, one of a command whose name holds `) (`.
        let plain = b"4242 (git) S 4200 4242 4200 0 -1 4194560 120 0 0 0 1 0 0 0 20";
        let odd = b"4243 (a) S 9 (b) S 4242 4242 4200 0 -1 4194560 120 0 0 0 1 0 0 0";

        // Then: each names its parent and group 4242; a line cut short
        // names neither.
        assert_eq!(parent_and_group(plain), Some((4200, 4242)));
        assert_eq!(parent_and_group(odd), Some((4242, 4242)));
        assert_eq!(parent_and_group(b"4244 (git) S 1"), None);
    }

    #[test]
    fn a_look_takes_in_the_group_and_every_descendant_of_it_and_nothing_else() {
        // Given: a group 10 of two processes, a child of one moved to group
        // 20, its child in turn, and processes that descend from none.
        let listed = |pid, parent, group| Listed { pid, parent, group };
        let mut processes = [
            listed(31, 21, 20),
            listed(5, 1, 5),
            listed(21, 11, 20),
            listed(11, 10, 10),
            listed(10, 3, 10),
            listed(40, 5, 40),
        ];

        // When: the command in group 10 is taken in.
        let taken = take_in(&mut processes, 10);

        // Then: the group and both descendants come first, and only they.
        let mut theirs: Vec<i32> = processes
            .get(..taken)
            .unwrap()
            .iter()
            .map(|process| process.pid)
            .collect();
        theirs.sort_unstable();
        assert_eq!(theirs, [10, 11, 21, 31]);
    }

    #[test]
    fn an_io_file_counts_bytes_read_and_written_and_one_without_both_counts_none() {
        // Given: an io file, and files that give neither count or one only.
        let io = b"rchar: 1200\nwchar: 34\nsyscr: 9\nsyscw: 3\nread_bytes: 4096\n\
                   write_bytes: 0\ncancelled_write_bytes: 0\n";

        // Then: the first counts `rchar` and `wchar` and nothing else; the
        // others count none, never zero bytes.
        assert_eq!(bytes_moved(io), Some(1234));
        assert_eq!(bytes_moved(b""), None);
        assert_eq!(bytes_moved(b"rchar: 1200\n"), None);
    }

    #[test]
    fn a_look_that_could_not_read_the_bytes_of_one_process_has_not_seen_the_command() {
        // Given: a look at two processes, one of whose `io` could not be
        // read, and the same look with both read.
        let blind = Activity {
            members: 2,
            pids: 8485,
            bytes: 1234,
            unread: 1,
        };
        let clear = Activity { unread: 0, ..blind };

        // Then: only the second has seen the command, so only it may call
        // it idle; a look at no process has seen nothing.
        assert!(!blind.seen());
        assert!(clear.seen());
        assert!(!Activity::default().seen());
    }
}
