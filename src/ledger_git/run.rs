//! Running `git` for the ledger: a local command run to completion, and a
//! fetch or push bounded in time so a remote that stops answering cannot hold
//! a report, or the ledger's lock, with it.
// allow: SIZE_OK: 1329 lines - a local run, a bounded fetch or push, its limits and the read of its output, with the timing scenarios beside the private functions they drive.

mod processes;

use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::{PipeReader, Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal};

use self::processes::{Activity, Processes};
use super::GitError;
use crate::lock::TransportBound;

/// How long one fetch or push of the ledger may run.
///
/// git waits with no limit of its own on a remote that takes the connection
/// and sends nothing, a connect that never completes, or an ssh session gone
/// quiet, and whatever waits on it waits too: a report, or a sweep holding
/// the ledger's lock. So one that does nothing for a minute ([`Activity`])
/// is ended: each machine's ref is a small tree of small files, and a
/// minute is many times the longest a healthy fetch or push of it goes
/// without a byte read or written, or a process started or ended.
///
/// One that keeps working runs on, up to seven minutes. On a loaded machine
/// the pre-push hooks a push runs can take about half a minute alone: on an
/// agent pod at load 8 to 14 on 4 CPUs, a ledger push spent 28 s of its
/// 42 s in Legion's pre-push leak guard, and `knives start` lost its claim
/// push to a fixed one-minute deadline three times running (INFRA-9156,
/// 2026-12-20). Seven minutes still end one that stays busy and never
/// finishes, so the waiters of a ledger repository's transport lock, who
/// wait while its holder shows work, are kept a bounded time
/// ([`crate::lock::LockWait::LEDGER`]): a pull holds that lock across one
/// fetch, and a sweep or a claim change, which hold it across a fetch and a
/// push or a push and a read, hold the ledger's own lock around it, and the
/// fetches and pushes of one hold of that take [`crate::lock::LEDGER_HOLD`]
/// at most together ([`transport_limits`]).
const TRANSPORT: Limits = Limits {
    idle: Some(Duration::from_mins(1)),
    ceiling: Duration::from_mins(7),
    held: None,
};
/// How long the push that publishes a release write may run
/// ([`publication_transcript`], [`super::push_ref`]).
///
/// A publication carries every commit of the write that the publish remote
/// lacks, which on a release line of a large fork can be many commits, and
/// the user's pre-push hooks run inside the push, where a hook can scan
/// each commit that the push sends. So [`TRANSPORT`]'s seven minutes are no
/// bound for it, and neither is its idle minute: packing many commits, git
/// reads them through memory maps and can go minutes without a byte read
/// or written, and the remote can take as long to check them. Half an hour
/// still ends a push to a remote that stopped answering.
const PUBLICATION: Limits = Limits {
    idle: None,
    ceiling: Duration::from_mins(30),
    held: None,
};
/// git abandons an HTTP transfer that runs below [`LOW_SPEED_BYTES`] bytes a
/// second for [`LOW_SPEED_SECONDS`] seconds, so a remote that stops answering
/// mid-transfer fails well before [`TRANSPORT`]'s idle minute.
const LOW_SPEED_BYTES: &str = "1000";
const LOW_SPEED_SECONDS: &str = "15";
/// How many times [`watch`] looks at a command's processes in each of its
/// idle limits: one that went idle is ended at most a twelfth of the limit
/// late. A look, every five seconds for [`TRANSPORT`], lists the `/proc`
/// directory and reads the `stat` file of each process in it, then the `io`
/// file of each of the command's ([`Processes`]).
const LOOKS_PER_IDLE: u32 = 12;
/// How long [`run_until`] goes on reading a command's output once its limits
/// ended it. Its processes are killed by then and their ends of the pipes
/// closed, so what they wrote is waiting to be read; a process that left the
/// command's tree, which the end does not reach, can hold the pipes open as
/// long as it lives, and knives, with the locks it holds, would wait as
/// long.
const GRACE: Duration = Duration::from_secs(3);

/// How long [`run_until`] lets a command run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Limits {
    /// How long it may go with no [`Activity`]; `None`: as long as it likes
    /// within `ceiling`.
    idle: Option<Duration>,
    /// How long it may run, start to finish, however busy.
    ceiling: Duration,
    /// How much of the twelve minutes the hold of the ledger's lock it runs
    /// under gives its fetches, pushes and transport-lock waits the ones
    /// before it left ([`crate::lock::LEDGER_HOLD`]): it is ended once it has
    /// run that long, and not started where nothing is left
    /// ([`Cutoff::Hold`]); `None` where this process holds no such lock.
    held: Option<Duration>,
}

impl Limits {
    /// These limits, which name no hold of their own, within what the locks
    /// this process holds ask of each fetch or push it runs (`bound`): a
    /// ceiling no longer than the one they ask, and what a hold of the
    /// ledger's lock has left.
    fn within(self, bound: TransportBound) -> Self {
        Self {
            ceiling: bound
                .each
                .map_or(self.ceiling, |each| each.min(self.ceiling)),
            held: bound.left,
            ..self
        }
    }
}

/// Why [`run_until`] ended a command before it exited, or did not start it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cutoff {
    /// None of its processes had read or written a byte through read and
    /// write calls, or started or exited, for `idle`; it had run for `ran`.
    Idle { idle: Duration, ran: Duration },
    /// `/proc` showed none of its processes, or not the bytes one of them
    /// had read and written, so whether they were at work could not be
    /// told: it was ended as an idle one is, after `idle` with no sign of
    /// work; it had run for `ran`.
    Unseen { idle: Duration, ran: Duration },
    /// It had run for `ceiling`, the longest it may.
    Ceiling { ceiling: Duration },
    /// The hold of the ledger's lock it ran under had no more time for the
    /// fetches, pushes and transport-lock waits it carries
    /// (`lock::LEDGER_HOLD`): it had run for `ran`, or, `None`, it was not
    /// started.
    Hold { ran: Option<Duration> },
}

impl fmt::Display for Cutoff {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Idle { idle, ran } => write!(
                formatter,
                "was ended after {}s: none of its processes had read or written a byte through \
                 read and write calls (files, pipes, ssh), or started or exited, for {}s, as \
                 when the remote stops answering",
                ran.as_secs(),
                idle.as_secs()
            ),
            Self::Unseen { idle, ran } => write!(
                formatter,
                "was ended after {}s: /proc showed none of its processes, or not the bytes one \
                 of them read and wrote, so knives could not tell whether it was still at work, \
                 and ended it as one idle for {}s",
                ran.as_secs(),
                idle.as_secs()
            ),
            Self::Ceiling { ceiling } => {
                write!(
                    formatter,
                    "was ended after {}s, the longest it may run",
                    ceiling.as_secs()
                )
            }
            Self::Hold { ran } => {
                match ran {
                    Some(ran) => write!(formatter, "was ended after {}s", ran.as_secs())?,
                    None => formatter.write_str("was not started")?,
                }
                write!(
                    formatter,
                    ": the knives command holding the ledger's lock had used the {} minutes \
                     one hold of it may spend fetching, pushing and waiting for transport locks",
                    crate::lock::LEDGER_HOLD.as_secs() / 60
                )
            }
        }
    }
}

/// Run `command` to completion, returning its stdout when it exits zero.
#[allow(
    clippy::redundant_pub_crate,
    reason = "re-exported through `ledger_git` for git commands run elsewhere in the crate"
)]
pub(crate) fn run(command: &mut Command) -> Result<Vec<u8>, GitError> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|source| GitError::Run {
            invocation: invocation(command),
            source,
        })?;
    succeeded(command, output)
}

/// [`run`] for a command that talks to a remote: one whose HTTP transfer
/// stalls fails, and one is ended that does nothing for [`TRANSPORT`]'s idle
/// minute, runs its seven, or outlasts what the locks this process holds
/// allow ([`transport_limits`]).
pub(super) fn transport(command: &mut Command) -> Result<Vec<u8>, GitError> {
    ledger_transport(command)?.answer(command)
}

/// The limits a ledger fetch, push or ls-remote runs within ([`transport`],
/// [`transport_transcript`]): [`TRANSPORT`]'s, within what the locks this
/// process holds ask of it (`bound`, [`crate::lock::transport_bound`]).
fn transport_limits(bound: TransportBound) -> Limits {
    TRANSPORT.within(bound)
}

/// `command`, a ledger fetch, push or ls-remote, run with the low-speed
/// limit within [`transport_limits`] of what the locks this process holds
/// ask now, until it exits or those limits end it ([`run_until`]); the time
/// it took is drawn from the hold of the ledger's lock it ran under
/// ([`crate::lock::drawing`]). The one place [`transport`] and
/// [`transport_transcript`] take their limits from, so the test that pins
/// [`transport_limits`] pins theirs.
fn ledger_transport(command: &mut Command) -> Result<Transcript, GitError> {
    limit_speed(command);
    crate::lock::drawing(doing(command), |bound| {
        run_until(command, transport_limits(bound))
    })
}

/// What a ledger transport is, as the signs of work of the locks this
/// process holds name it ([`crate::lock::drawing`]): its git command's
/// first word that names one.
fn doing(command: &Command) -> &'static str {
    command
        .get_args()
        .find_map(|arg| match arg.to_str()? {
            "fetch" => Some("fetching the ledger"),
            "push" => Some("pushing the ledger"),
            "ls-remote" => Some("asking the ledger's remote for its refs"),
            _ => None,
        })
        .unwrap_or("talking to the ledger's remote")
}

/// [`transport`], keeping everything git said however it ended: its exit
/// status, its stdout and its stderr.
///
/// For a command whose failure must be read, not only reported: a push
/// whose porcelain lines name each ref's fate even when git exits non-zero.
/// git runs with `LC_ALL=C`, so the messages that reading looks for are
/// git's own English ones whatever language the session speaks.
pub(super) fn transport_transcript(command: &mut Command) -> Result<Transcript, GitError> {
    command.env("LC_ALL", "C");
    ledger_transport(command)
}

/// [`transport_transcript`] for the push that publishes a release write,
/// within [`PUBLICATION`]'s limits rather than [`TRANSPORT`]'s and, as a
/// ledger push is, within what the locks this process holds ask and drawn
/// from the hold it runs under.
pub(super) fn publication_transcript(command: &mut Command) -> Result<Transcript, GitError> {
    limit_speed(command);
    command.env("LC_ALL", "C");
    crate::lock::drawing("pushing a release write", |bound| {
        run_until(command, PUBLICATION.within(bound))
    })
}

fn limit_speed(command: &mut Command) {
    command
        .env("GIT_HTTP_LOW_SPEED_LIMIT", LOW_SPEED_BYTES)
        .env("GIT_HTTP_LOW_SPEED_TIME", LOW_SPEED_SECONDS);
}

/// Everything a bounded command said, and how it ended.
#[derive(Debug)]
pub(super) struct Transcript {
    /// How it ended: its exit status, or why its limits ended it first.
    pub(super) status: Result<ExitStatus, Cutoff>,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

impl Transcript {
    /// Its stdout when it exited zero; otherwise the error [`transport`]
    /// gives for the same run.
    pub(super) fn answer(self, command: &Command) -> Result<Vec<u8>, GitError> {
        match self.status {
            Err(cutoff) => Err(ended(command, cutoff)),
            Ok(status) => succeeded(
                command,
                Output {
                    status,
                    stdout: self.stdout,
                    stderr: self.stderr,
                },
            ),
        }
    }

    /// Its stdout and stderr, each trimmed, with empty streams omitted.
    pub(super) fn said(&self) -> String {
        [&self.stdout, &self.stderr]
            .into_iter()
            .map(|bytes| String::from_utf8_lossy(bytes).trim().to_owned())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What went wrong, as one message: how the command ended, then its
    /// stdout and its stderr, each trimmed.
    pub(super) fn account(&self, command: &Command) -> String {
        let said = self.said();
        match self.status {
            Err(cutoff) if said.is_empty() => ended(command, cutoff).to_string(),
            Err(cutoff) => format!("{}; it had printed: {said}", ended(command, cutoff)),
            Ok(_) => GitError::Failed {
                invocation: invocation(command),
                stderr: said,
            }
            .to_string(),
        }
    }
}

fn ended(command: &Command, cutoff: Cutoff) -> GitError {
    GitError::Ended {
        invocation: invocation(command),
        cutoff,
    }
}

/// Run `command` until it exits or `limits` end it, ending it then with
/// every process it started; what it said either way. Where the hold of the
/// ledger's lock `limits` name has no time left, it is not started
/// ([`Cutoff::Hold`]). An error says whether the command started: one that
/// could not be started is [`GitError::Run`], and one that started and
/// could not then be read is [`GitError::Unread`] or, where its limits
/// ended it meanwhile, [`GitError::Ended`], so a caller can tell a push the
/// remote never received from one it may have applied.
///
/// The command runs in a process group of its own, and its processes are
/// that group and each process descended from one of them ([`Processes`]):
/// the helpers git starts for a transport (`git-remote-https`, `ssh`), the
/// hooks and credential helpers it runs, and what those move to a group or
/// session of their own (`setsid`, or `timeout` without `--foreground`, as
/// Legion's pre-push check runs its work). [`watch`] counts the work of all
/// of them and ends all of them: any one holding git's output pipes would
/// leave the read of its output waiting. A process that left the tree, as
/// a daemon does, is no longer the command's, and the end does not reach
/// it; where it holds those pipes, they are read for [`GRACE`] after the
/// end and no longer ([`said`]). The group also keeps a Ctrl-C meant for
/// knives from reaching git; a fetch or push left running that way still
/// ends at its own low-speed limit or writes only the remote's copy of a
/// ref.
///
/// A command that exited by itself keeps its own exit status, also where
/// its limits then end what it left running while holding its output, such
/// as a process a hook started in the background: git had finished and
/// said all it would, and a claim push that landed must not read as one
/// whose outcome is unknown ([`super::push_claim`]). So does one that
/// exits in the moment between [`watch`]'s last look and the end.
fn run_until(command: &mut Command, limits: Limits) -> Result<Transcript, GitError> {
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
    if limits.held.is_some_and(|held| held.is_zero()) {
        return Err(ended(command, Cutoff::Hold { ran: None }));
    }
    let not_run = |command: &Command, source: std::io::Error| GitError::Run {
        invocation: invocation(command),
        source,
    };
    // `ending` is closed once the watchdog is done, which it is before the
    // command is only where it ended it ([`said`]).
    let (ended_by_watchdog, ending) = std::io::pipe().map_err(|source| not_run(command, source))?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|source| not_run(command, source))?;
    let started = Instant::now();
    let group = Pid::from_child(&child);
    let stdout = child
        .stdout
        .take()
        .map(|pipe| File::from(OwnedFd::from(pipe)));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| File::from(OwnedFd::from(pipe)));
    let (finished, waiting) = std::sync::mpsc::channel::<()>();
    let (output, cutoff) = std::thread::scope(|scope| {
        let watchdog = scope.spawn(move || {
            let cutoff = watch(group, limits, started, &waiting);
            drop(ending);
            cutoff
        });
        let output = said([stdout.as_ref(), stderr.as_ref()], &ended_by_watchdog).and_then(
            |[stdout, stderr]| {
                Ok(Output {
                    status: child.wait()?,
                    stdout,
                    stderr,
                })
            },
        );
        drop(finished);
        let cutoff = watchdog
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (output, cutoff)
    });
    match (output, cutoff) {
        (Ok(output), cutoff) => {
            // The end's SIGKILL reached the command itself only where that
            // is what it died of; otherwise it had exited first.
            let ended_it = output.status.signal() == Some(Signal::KILL.as_raw());
            Ok(Transcript {
                status: cutoff.filter(|_| ended_it).map_or(Ok(output.status), Err),
                stdout: output.stdout,
                stderr: output.stderr,
            })
        }
        (Err(_), Some(cutoff)) => Err(ended(command, cutoff)),
        (Err(source), None) => Err(GitError::Unread {
            invocation: invocation(command),
            source,
        }),
    }
}

/// What a command wrote to its stdout and its stderr (`pipes`), each read
/// until it closes; once `ended` closes, as [`run_until`]'s watchdog closes
/// it after it ends the command, for [`GRACE`] more at most.
///
/// The pipes are read without blocking whenever `poll` finds one ready, so
/// neither fills while the other is read, as with
/// [`std::process::Child::wait_with_output`], and the read can stop while
/// a process outside the command still holds them open.
fn said(pipes: [Option<&File>; 2], ended: &PipeReader) -> std::io::Result<[Vec<u8>; 2]> {
    use rustix::event::{PollFd, PollFlags, Timespec};
    let mut open = pipes;
    for pipe in open.iter().flatten() {
        rustix::io::ioctl_fionbio(pipe, true)?;
    }
    let mut said = [Vec::new(), Vec::new()];
    // When the read stops: [`GRACE`] after `ended` closes.
    let mut grace: Option<Instant> = None;
    let mut polled = Vec::with_capacity(3);
    loop {
        polled.clear();
        polled.extend(
            open.iter()
                .flatten()
                .map(|pipe| PollFd::new(*pipe, PollFlags::IN)),
        );
        if polled.is_empty() {
            return Ok(said);
        }
        let timeout = match grace {
            None => {
                polled.push(PollFd::new(ended, PollFlags::IN));
                None
            }
            Some(end) => {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(said);
                }
                Some(Timespec::try_from(left).map_err(std::io::Error::other)?)
            }
        };
        match rustix::event::poll(&mut polled, timeout.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        if grace.is_none() && polled.last().is_some_and(|end| !end.revents().is_empty()) {
            grace = Some(Instant::now() + GRACE);
        }
        for (pipe, said) in open.iter_mut().zip(&mut said) {
            let Some(mut reading) = *pipe else {
                continue;
            };
            match reading.read_to_end(said) {
                Ok(_) => *pipe = None,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// Wait until `finished` hangs up, which it does once the command is done,
/// looking at what the command in `group` does meanwhile; where `limits`
/// say it must be ended, end it ([`Processes::end`]) and say why.
fn watch(group: Pid, limits: Limits, started: Instant, finished: &Receiver<()>) -> Option<Cutoff> {
    let mut processes = Processes::new();
    let look = limits.idle.map(|idle| idle / LOOKS_PER_IDLE);
    let mut last = match look {
        Some(_) => processes.activity(group),
        None => Activity::default(),
    };
    let mut since = started;
    let ceiling = started + limits.ceiling;
    // Where the hold of the ledger's lock has less time left, the command
    // ends when it has run that long.
    let held = limits
        .held
        .filter(|held| *held < limits.ceiling)
        .map(|held| started + held);
    let end = held.unwrap_or(ceiling);
    let cutoff = loop {
        let left = end.saturating_duration_since(Instant::now());
        let wait = look.map_or(left, |look| look.min(left));
        if !matches!(finished.recv_timeout(wait), Err(RecvTimeoutError::Timeout)) {
            return None;
        }
        let now = Instant::now();
        let ran = now.duration_since(started);
        if now >= end {
            break if held.is_some() {
                Cutoff::Hold { ran: Some(ran) }
            } else {
                Cutoff::Ceiling {
                    ceiling: limits.ceiling,
                }
            };
        }
        let Some(idle) = limits.idle else {
            continue;
        };
        let activity = processes.activity(group);
        if activity != last {
            last = activity;
            since = now;
        } else if now.duration_since(since) >= idle {
            break if activity.seen() {
                Cutoff::Idle { idle, ran }
            } else {
                Cutoff::Unseen { idle, ran }
            };
        }
    };
    processes.end(group);
    Some(cutoff)
}

/// [`run`], with `input` written to the command's stdin.
///
/// The input is written from its own thread: git answers as it reads, and a
/// command whose stdout pipe fills while this side is still writing would wait
/// on a reader that is itself waiting on it.
pub(super) fn run_with_input(command: &mut Command, input: &[u8]) -> Result<Vec<u8>, GitError> {
    let failed_to_run = |command: &Command| {
        let invocation = invocation(command);
        move |source| GitError::Run { invocation, source }
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed_to_run(command))?;
    let stdin = child.stdin.take();
    let (written, output) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.map_or(Ok(()), |mut stdin| stdin.write_all(input)));
        let output = child.wait_with_output();
        let written = writer
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (written, output)
    });
    // A command that failed has usually closed its stdin too: its own error,
    // not the broken pipe, is the one worth reporting.
    let answer = succeeded(command, output.map_err(failed_to_run(command))?)?;
    written.map_err(failed_to_run(command))?;
    Ok(answer)
}

pub(super) fn succeeded(command: &Command, output: Output) -> Result<Vec<u8>, GitError> {
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(GitError::Failed {
            invocation: invocation(command),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

pub(super) fn output_error(command: &Command, expected: &'static str) -> GitError {
    GitError::Output {
        invocation: invocation(command),
        expected,
    }
}

/// `command` as one line, for an error message.
pub(super) fn invocation(command: &Command) -> String {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(OsStr::to_string_lossy)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use super::*;
    use crate::config::test_support::environment_lock;

    /// Limits a test can wait out: idle for a second and a half, and half a
    /// minute in all, under no hold of the ledger's lock.
    const QUICK: Limits = Limits {
        idle: Some(Duration::from_millis(1500)),
        ceiling: Duration::from_secs(30),
        held: None,
    };

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    /// A script that starts a process every tenth of a second for `seconds`
    /// and prints nothing, as git does while a hook of its works.
    fn busy_for(seconds: u32) -> String {
        format!(
            "i=0; while [ $i -lt {} ]; do sleep 0.1; i=$((i + 1)); done",
            seconds * 10
        )
    }

    /// `git <args>` in `directory`, which must succeed.
    fn git(directory: &Path, args: &[&str]) {
        let output = crate::bind::git(directory)
            .args(args)
            .env("GIT_AUTHOR_NAME", "lab")
            .env("GIT_AUTHOR_EMAIL", "lab@example.invalid")
            .env("GIT_COMMITTER_NAME", "lab")
            .env("GIT_COMMITTER_EMAIL", "lab@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A repository with one commit and a bare remote `origin` beside it,
    /// whose pre-receive hook runs `hook`; the push of `main` there.
    ///
    /// A local remote's receive-pack, and so its hook, runs in the push's
    /// process group, as the pre-push hook of a push to any remote does.
    fn push_to_a_remote_whose_hook_runs(dir: &Path, hook: &str) -> Command {
        let remote = dir.join("remote.git");
        let local = dir.join("local");
        std::fs::create_dir_all(&local).unwrap();
        git(dir, &["init", "--quiet", "--bare", "remote.git"]);
        git(&local, &["init", "--quiet", "--initial-branch", "main"]);
        git(&local, &["commit", "--quiet", "--allow-empty", "-m", "one"]);
        git(
            &local,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        let hooks = dir.join("remote-hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let script = hooks.join("pre-receive");
        std::fs::write(&script, format!("#!/bin/sh\n{hook}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(
            &remote,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );
        let mut push = crate::bind::git(&local);
        push.args(["push", "--porcelain", "origin", "main:main"]);
        push
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_that_keeps_working_past_its_idle_limit_runs_to_its_end() {
        let _lock = environment_lock();
        // Given: a command that prints nothing for 4 s, more than twice its
        // idle limit, while it starts a process every tenth of a second.
        let mut command = sh(&busy_for(4));

        // When: it runs within the limits.
        let began = Instant::now();
        let transcript = run_until(&mut command, QUICK).unwrap();

        // Then: it was let finish.
        let took = began.elapsed();
        assert!(
            transcript.status.as_ref().is_ok_and(ExitStatus::success),
            "after {took:?}: {}",
            transcript.account(&command)
        );
        assert!(took >= Duration::from_secs(4), "{took:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_push_whose_hook_works_past_the_idle_limit_lands() {
        let _lock = environment_lock();
        // Given: a push that says nothing for 4 s while a hook it runs keeps
        // working, as a slow pre-push hook on a loaded machine does.
        let dir = tempfile::tempdir().unwrap();
        let mut push = push_to_a_remote_whose_hook_runs(dir.path(), &busy_for(4));

        // When: it runs within the limits.
        limit_speed(&mut push);
        let transcript = run_until(&mut push, QUICK).unwrap();

        // Then: it lands.
        assert!(
            transcript.status.as_ref().is_ok_and(ExitStatus::success),
            "{}",
            transcript.account(&push)
        );
        let pushed = String::from_utf8_lossy(&transcript.stdout);
        assert!(
            pushed.contains("refs/heads/main:refs/heads/main"),
            "{pushed}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_that_does_nothing_is_ended_at_its_idle_limit_with_all_it_started() {
        let _lock = environment_lock();
        // Given: a shell waiting on a `sleep` that holds its output pipes for a
        // minute and does nothing.
        let mut command = sh("sleep 60; true");

        // When: it runs within the limits.
        let began = Instant::now();
        let transcript = run_until(&mut command, QUICK).unwrap();

        // Then: it is ended for doing nothing, soon after its idle limit,
        // `sleep` with it: the read of its output would wait out the minute.
        let took = began.elapsed();
        let Err(cutoff @ Cutoff::Idle { idle, ran }) = transcript.status else {
            panic!("not ended as idle: {:?}", transcript.status);
        };
        assert_eq!(idle, Duration::from_millis(1500));
        assert!(ran >= idle && took < Duration::from_secs(10), "{took:?}");
        let account = transcript.account(&command);
        assert!(
            account.starts_with(&format!("sh -c sleep 60; true {cutoff}")),
            "{account}"
        );
        // And: a caller that wants only the answer gets the same end.
        assert!(
            matches!(
                transcript.answer(&command),
                Err(GitError::Ended { cutoff: answered, .. }) if answered == cutoff
            ),
            "{cutoff:?}"
        );
    }

    #[test]
    fn a_command_that_exits_by_itself_keeps_its_status_when_its_limits_end_what_it_left() {
        let _lock = environment_lock();
        // Given: a shell that exits 3 at once and leaves behind a `sleep`
        // that holds its output pipes and does nothing, as a process a hook
        // starts in the background can.
        let mut command = sh("sleep 60 & exit 3");

        // When: it runs within the limits.
        let began = Instant::now();
        let transcript = run_until(&mut command, QUICK).unwrap();

        // Then: the `sleep` is ended once idle, and the transcript gives the
        // shell's own status, not the limit that ended what it left.
        let took = began.elapsed();
        assert!(
            transcript
                .status
                .as_ref()
                .is_ok_and(|status| status.code() == Some(3)),
            "{:?}",
            transcript.status
        );
        assert!(
            took >= Duration::from_millis(1500) && took < Duration::from_secs(10),
            "{took:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn work_a_hook_moves_to_a_session_of_its_own_counts_as_the_commands() {
        let _lock = environment_lock();
        // Given: a shell that waits, printing nothing, on work that `setsid`
        // moved to a session and group of its own and that keeps starting a
        // process every tenth of a second for 4 s, as Legion's pre-push check
        // runs its work.
        let mut command = sh(&format!("setsid sh -c '{}'; true", busy_for(4)));

        // When: it runs within the limits.
        let began = Instant::now();
        let transcript = run_until(&mut command, QUICK).unwrap();

        // Then: that work kept it from going idle; it was let finish.
        let took = began.elapsed();
        assert!(
            transcript.status.as_ref().is_ok_and(ExitStatus::success),
            "after {took:?}: {}",
            transcript.account(&command)
        );
        assert!(took >= Duration::from_secs(4), "{took:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_is_ended_with_what_it_moved_to_a_session_of_its_own() {
        let _lock = environment_lock();
        // Given: a shell waiting on a `sleep` that `setsid` moved out of its
        // group, holding its output pipes for a minute and doing nothing.
        let mut command = sh("setsid sleep 60; true");

        // When: it runs within the limits.
        let began = Instant::now();
        let transcript = run_until(&mut command, QUICK).unwrap();

        // Then: it is ended as idle, `sleep` with it: its output closed at
        // the end, so the read of it did not wait out the grace it would
        // give a `sleep` the end missed.
        let took = began.elapsed();
        assert!(
            matches!(transcript.status, Err(Cutoff::Idle { .. })),
            "{:?}",
            transcript.status
        );
        let idle = QUICK.idle.unwrap();
        assert!(took < idle + GRACE, "{took:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_left_the_command_holding_its_output_keeps_the_run_a_grace_past_its_end() {
        let _lock = environment_lock();
        // Given: a shell that says a line, starts a process that leaves its
        // tree (a session of its own, its parent gone) holding the shell's
        // output pipes for a minute, then waits a minute doing nothing.
        let dir = tempfile::tempdir().unwrap();
        let holder = dir.path().join("holder");
        let mut command = sh(&format!(
            "echo said; (setsid sh -c 'echo $$ > {}; exec sleep 60' &); sleep 60",
            holder.display()
        ));

        // When: it runs within the limits.
        let began = Instant::now();
        let transcript = run_until(&mut command, QUICK).unwrap();
        let took = began.elapsed();
        // The end does not reach a process outside the command: end it here.
        let pid: i32 = std::fs::read_to_string(&holder)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let _ = rustix::process::kill_process(Pid::from_raw(pid).unwrap(), Signal::KILL);

        // Then: it was ended as idle, what it said is kept, and its output
        // was read for the grace after the end and no longer.
        assert!(
            matches!(transcript.status, Err(Cutoff::Idle { .. })),
            "{:?}",
            transcript.status
        );
        assert_eq!(transcript.stdout, b"said\n");
        let idle = QUICK.idle.unwrap();
        assert!(
            took >= idle + GRACE && took < idle + GRACE + Duration::from_secs(5),
            "{took:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_whose_only_work_is_moving_bytes_runs_past_its_idle_limit() {
        let _lock = environment_lock();
        // Given: a shell reading a FIFO that gets a byte every tenth of a
        // second for 4 s with its `read`, a read call for each byte, and
        // printing them at the end: no process starts or exits while it
        // works. A `cat` may splice, which the counters do not count.
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo");
        let made = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        // Opened for reading too, so the open does not wait for a reader.
        let mut writer = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap();
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                "IFS= read -r line < \"$1\"; printf %s \"$line\"",
                "sh",
            ])
            .arg(&fifo);

        // When: it runs within the limits while the bytes come.
        let transcript = std::thread::scope(|scope| {
            scope.spawn(move || {
                for _ in 0..40 {
                    writer.write_all(b"x").unwrap();
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
            run_until(&mut command, QUICK).unwrap()
        });

        // Then: it was let finish, with every byte.
        assert!(
            transcript.status.as_ref().is_ok_and(ExitStatus::success),
            "{}",
            transcript.account(&command)
        );
        assert_eq!(transcript.stdout.len(), 40);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_fetch_from_a_remote_that_takes_the_connection_and_never_answers_is_ended_as_idle() {
        let _lock = environment_lock();
        // Given: an address whose listener never accepts; the kernel completes
        // the connection all the same, and nothing ever answers on it.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let mut command = crate::bind::git_command();
        command.args(["ls-remote", &format!("http://{address}/ledger")]);
        limit_speed(&mut command);

        // When: git asks it for its refs within the limits.
        let began = Instant::now();
        let transcript = run_until(&mut command, QUICK).unwrap();

        // Then: git and its helper, waiting, are seen to do nothing, and are
        // ended long before git's own low-speed limit would end them.
        let took = began.elapsed();
        assert!(
            matches!(transcript.status, Err(Cutoff::Idle { .. })),
            "{:?} after {took:?}: {}",
            transcript.status,
            transcript.account(&command)
        );
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    #[test]
    fn a_command_proc_shows_no_process_of_is_ended_as_unseen_at_its_idle_limit() {
        // Given: a group no process can be in (pids stop at 2^22), its
        // command still running.
        let nobody = Pid::from_raw(i32::MAX).unwrap();
        let (_running, finished) = std::sync::mpsc::channel::<()>();

        // When: it is watched within the limits.
        let began = Instant::now();
        let cutoff = watch(nobody, QUICK, began, &finished);

        // Then: it is ended at its idle limit as unseen, never as idle.
        let Some(Cutoff::Unseen { idle, ran }) = cutoff else {
            panic!("not ended as unseen: {cutoff:?}");
        };
        assert_eq!(Some(idle), QUICK.idle);
        assert!(
            ran >= idle && began.elapsed() < Duration::from_secs(10),
            "{ran:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_busy_command_is_ended_when_the_hold_of_the_ledgers_lock_runs_out_and_runs_on_with_no_hold()
    {
        let _lock = environment_lock();
        // Given: a command that keeps working for 4 s, and a hold of the
        // ledger's lock with 2 s of it left.
        let began = Instant::now();
        let held = Limits {
            held: Some(Duration::from_secs(2)),
            ..QUICK
        };
        let mut command = sh(&busy_for(4));

        // When: it runs within the limits under that hold.
        let transcript = run_until(&mut command, held).unwrap();

        // Then: it is ended once it has run what the hold had left, busy as
        // it is.
        let took = began.elapsed();
        assert!(
            matches!(transcript.status, Err(Cutoff::Hold { ran: Some(_) })),
            "{:?} after {took:?}",
            transcript.status
        );
        assert!(
            took >= Duration::from_secs(2) && took < Duration::from_secs(4),
            "{took:?}"
        );

        // When: the same command runs under no hold. Then: it is let finish.
        let mut again = sh(&busy_for(4));
        let finished = run_until(&mut again, QUICK).unwrap();
        assert!(
            finished.status.as_ref().is_ok_and(ExitStatus::success),
            "{}",
            finished.account(&again)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn busy_transports_under_one_hold_of_the_ledgers_lock_together_take_no_longer_than_its_time() {
        // A hold bounds every fetch and push of its process: run on its own.
        let Some(_ran) = crate::config::test_support::own_process(
            "ledger_git::run::tests::busy_transports_under_one_hold_of_the_ledgers_lock_together_take_no_longer_than_its_time",
        ) else {
            return;
        };
        let _lock = environment_lock();
        // Given: one hold of the ledger's lock with 8 s of it left, and two
        // transports that keep working, one for 2 s and one for a minute.
        let hold = Duration::from_secs(8);
        let _hold = crate::lock::Bounding::hold_with(hold);
        let mut first = sh(&busy_for(2));
        let mut second = sh(&busy_for(60));
        let mut third = sh("true");

        // When: they run under that hold one after the other, then a third.
        let began = Instant::now();
        let landed = ledger_transport(&mut first).unwrap();
        let first_took = began.elapsed();
        let cut = ledger_transport(&mut second).unwrap();
        let unstarted = ledger_transport(&mut third);

        // Then: the first finished, the second was ended once it had run
        // what the first left, so the two took no longer than the hold had,
        // and the third was not started.
        assert!(
            landed.status.as_ref().is_ok_and(ExitStatus::success),
            "{}",
            landed.account(&first)
        );
        let Err(Cutoff::Hold { ran: Some(ran) }) = cut.status else {
            panic!("{:?}", cut.status);
        };
        assert!(
            first_took + ran <= hold + Duration::from_millis(1500)
                && first_took + ran + Duration::from_millis(1500) >= hold,
            "{first_took:?}, then {ran:?}"
        );
        assert!(
            matches!(
                unstarted,
                Err(GitError::Ended {
                    cutoff: Cutoff::Hold { ran: None },
                    ..
                })
            ),
            "{unstarted:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_transport_after_long_local_work_under_a_hold_still_has_all_the_holds_time() {
        // A hold bounds every fetch and push of its process: run on its own.
        let Some(_ran) = crate::config::test_support::own_process(
            "ledger_git::run::tests::a_transport_after_long_local_work_under_a_hold_still_has_all_the_holds_time",
        ) else {
            return;
        };
        let _lock = environment_lock();
        // Given: a hold of the ledger's lock with 20 s of it left, which then
        // works locally for 15 s, as a sweep reads each peer's tree before
        // its push.
        let _hold = crate::lock::Bounding::hold_with(Duration::from_secs(20));
        std::thread::sleep(Duration::from_secs(15));

        // When: a transport that keeps working for 8 s, longer than the hold
        // has left on the clock, runs under it.
        let mut push = sh(&busy_for(8));
        let transcript = ledger_transport(&mut push).unwrap();

        // Then: it lands: the local work drew nothing from the hold.
        assert!(
            transcript.status.as_ref().is_ok_and(ExitStatus::success),
            "{}",
            transcript.account(&push)
        );
    }

    #[test]
    fn a_command_is_not_started_once_the_hold_of_the_ledgers_lock_has_no_time_left() {
        let _lock = environment_lock();
        // Given: a command that would leave a file, and a hold of the
        // ledger's lock with no time left.
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");
        let mut command = Command::new("touch");
        command.arg(&marker);
        let over = Limits {
            held: Some(Duration::ZERO),
            ..QUICK
        };

        // When: it runs within the limits under that hold.
        let answer = run_until(&mut command, over);

        // Then: it was not started, and the error says why.
        let Err(
            error @ GitError::Ended {
                cutoff: Cutoff::Hold { ran: None },
                ..
            },
        ) = answer
        else {
            panic!("started: {answer:?}");
        };
        assert!(!marker.exists());
        assert_eq!(
            error.to_string(),
            format!(
                "touch {} was not started: the knives command holding the ledger's lock had \
                 used the 12 minutes one hold of it may spend fetching, pushing and waiting for \
                 transport locks",
                marker.display()
            )
        );
    }

    #[test]
    fn a_ledger_transport_runs_within_its_own_limits_cut_to_what_the_held_locks_ask() {
        // Given: no lock asking anything; then a hold of the ledger's lock
        // with five minutes left, with a caller asking each run be a minute;
        // then a caller asking more than a transport takes.
        let held = TransportBound {
            left: Some(Duration::from_mins(5)),
            each: Some(Duration::from_mins(1)),
        };
        let generous = TransportBound {
            left: None,
            each: Some(Duration::from_mins(30)),
        };

        // Then: a fetch, push or ls-remote has an idle minute and seven in
        // all, cut to the minute asked and to what the hold has left; a
        // longer ask cuts nothing.
        assert_eq!(
            transport_limits(TransportBound::default()),
            Limits {
                idle: Some(Duration::from_mins(1)),
                ceiling: Duration::from_mins(7),
                held: None,
            }
        );
        assert_eq!(
            transport_limits(held),
            Limits {
                idle: Some(Duration::from_mins(1)),
                ceiling: Duration::from_mins(1),
                held: Some(Duration::from_mins(5)),
            }
        );
        assert_eq!(transport_limits(generous).ceiling, Duration::from_mins(7));
    }

    #[test]
    fn a_ledger_transport_is_let_run_past_the_old_minute_and_ends_before_a_lock_waiter_gives_up() {
        // Given: the limits every ledger fetch, push and ls-remote runs
        // within, how long the fetches and pushes of one hold of the
        // ledger's lock may take together, and how long a command waits for
        // either ledger lock.
        let Limits {
            idle,
            ceiling,
            held,
        } = TRANSPORT;
        let hold = crate::lock::LEDGER_HOLD;
        let wait = crate::lock::LockWait::LEDGER.deadline;

        // Then: nothing a fixed minute let finish is ended for idling, and a
        // busy one runs past that minute.
        assert!(
            idle.is_some_and(|idle| idle >= Duration::from_mins(1)),
            "{idle:?}"
        );
        assert!(ceiling > Duration::from_mins(1), "{ceiling:?}");
        assert_eq!(held, None);
        // And: a waiter for a transport lock outlasts the one fetch a pull
        // holds it across; a hold of the ledger's lock, under which a sweep
        // or a claim change holds a transport lock across more, gives its
        // first fetch or push all of its ceiling and ends the rest before
        // their time adds up to a waiter's for either lock.
        assert!(ceiling < wait, "{ceiling:?}");
        assert!(ceiling < hold && hold < wait, "{hold:?}");
    }

    #[test]
    fn a_release_writes_push_is_never_ended_for_quiet_and_has_its_half_hour() {
        // Given: the limits of the push that publishes a release write.
        let Limits {
            idle,
            ceiling,
            held,
        } = PUBLICATION;

        // Then: quiet never ends it, and it has half an hour.
        assert_eq!(idle, None);
        assert_eq!(ceiling, Duration::from_mins(30));
        assert_eq!(held, None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_that_works_without_end_is_ended_at_its_ceiling() {
        let _lock = environment_lock();
        // Given: a command that keeps working and never finishes.
        let mut command = sh(&busy_for(60));
        let limits = Limits {
            idle: Some(Duration::from_secs(2)),
            ceiling: Duration::from_secs(5),
            held: None,
        };

        // When: it runs within limits of 2 s idle and 5 s in all.
        let began = Instant::now();
        let transcript = run_until(&mut command, limits).unwrap();

        // Then: it is ended at the ceiling.
        let took = began.elapsed();
        assert_eq!(
            transcript.status.err(),
            Some(Cutoff::Ceiling {
                ceiling: Duration::from_secs(5)
            })
        );
        assert!(took < Duration::from_secs(12), "{took:?}");
    }

    #[test]
    fn with_no_idle_limit_a_quiet_command_runs_on_to_its_ceiling() {
        let _lock = environment_lock();
        let limits = Limits {
            idle: None,
            ceiling: Duration::from_secs(4),
            held: None,
        };
        // Given: a command quiet for 2 s, then one quiet for a minute.
        // When: each runs with no idle limit and a ceiling of 4 s.
        let mut quiet = sh("sleep 2; true");
        let finished = run_until(&mut quiet, limits).unwrap();
        let mut silent = sh("sleep 60; true");
        let ended = run_until(&mut silent, limits).unwrap();

        // Then: the first finishes; the second is ended at the ceiling.
        assert!(
            finished.status.as_ref().is_ok_and(ExitStatus::success),
            "{}",
            finished.account(&quiet)
        );
        assert_eq!(
            ended.status.err(),
            Some(Cutoff::Ceiling {
                ceiling: Duration::from_secs(4)
            })
        );
    }

    #[test]
    fn each_cutoff_says_how_long_it_ran_and_why() {
        // Given: one cutoff of each kind, and the end of a hold of the
        // ledger's lock both during a run and before one.
        let idle = Cutoff::Idle {
            idle: Duration::from_secs(60),
            ran: Duration::from_secs(97),
        };
        let unseen = Cutoff::Unseen {
            idle: Duration::from_secs(60),
            ran: Duration::from_secs(61),
        };
        let ceiling = Cutoff::Ceiling {
            ceiling: Duration::from_mins(7),
        };
        let held = Cutoff::Hold {
            ran: Some(Duration::from_secs(95)),
        };
        let unstarted = Cutoff::Hold { ran: None };

        // Then: each says how long the command ran, or that it never did,
        // and why.
        assert_eq!(
            idle.to_string(),
            "was ended after 97s: none of its processes had read or written a byte through read \
             and write calls (files, pipes, ssh), or started or exited, for 60s, as when the \
             remote stops answering"
        );
        assert_eq!(
            unseen.to_string(),
            "was ended after 61s: /proc showed none of its processes, or not the bytes one of \
             them read and wrote, so knives could not tell whether it was still at work, and \
             ended it as one idle for 60s"
        );
        assert_eq!(
            ceiling.to_string(),
            "was ended after 420s, the longest it may run"
        );
        assert_eq!(
            held.to_string(),
            "was ended after 95s: the knives command holding the ledger's lock had used the 12 \
             minutes one hold of it may spend fetching, pushing and waiting for transport locks"
        );
        assert_eq!(
            unstarted.to_string(),
            "was not started: the knives command holding the ledger's lock had used the 12 \
             minutes one hold of it may spend fetching, pushing and waiting for transport locks"
        );
    }
}
