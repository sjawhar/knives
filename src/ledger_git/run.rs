//! Running `git` for the ledger: a local command run to completion, and a
//! fetch or push bounded in time so a remote that stops answering cannot hold
//! a report, or the ledger's lock, with it.

use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use super::GitError;

/// How long one fetch or push of the ledger may run, start to finish, before
/// it is ended.
///
/// git waits with no limit of its own on a remote that takes the connection
/// and sends nothing, a connect that never completes, or an ssh session gone
/// quiet, and whatever waits on it waits too: a report, or a sweep holding
/// the ledger's lock. Each machine's ref is a small tree of small files, so
/// a minute is many times what a healthy fetch or push takes.
const TRANSPORT_DEADLINE: Duration = Duration::from_secs(60);
/// How long the push that publishes a release write may run, start to
/// finish, before it is ended ([`publication_transcript`],
/// [`super::push_ref`]).
///
/// A publication carries every commit of the write that the publish remote
/// lacks, which on a release line of a large fork can be many commits, and
/// the user's pre-push hooks run inside the push, where a hook can scan
/// each commit that the push sends. So a minute is no bound for it. Half an
/// hour still ends a push to a remote that stopped answering; the ledger's
/// own fetch and push keep [`TRANSPORT_DEADLINE`].
const PUBLICATION_DEADLINE: Duration = Duration::from_mins(30);
/// git abandons an HTTP transfer that runs below [`LOW_SPEED_BYTES`] bytes a
/// second for [`LOW_SPEED_SECONDS`] seconds, so a remote that stops answering
/// mid-transfer fails well before [`TRANSPORT_DEADLINE`].
const LOW_SPEED_BYTES: &str = "1000";
const LOW_SPEED_SECONDS: &str = "15";

const TERM_GRACE: Duration = Duration::from_secs(1);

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
/// stalls fails, and one still running at [`TRANSPORT_DEADLINE`] is ended.
pub(super) fn transport(command: &mut Command) -> Result<Vec<u8>, GitError> {
    limit_speed(command);
    run_until(command, TRANSPORT_DEADLINE)?.answer(command)
}

/// [`transport`], keeping everything git said however it ended: its exit
/// status, its stdout and its stderr.
///
/// For a command whose failure must be read, not only reported: a push
/// whose porcelain lines name each ref's fate even when git exits non-zero.
/// git runs with `LC_ALL=C`, so the messages that reading looks for are
/// git's own English ones whatever language the session speaks.
pub(super) fn transport_transcript(command: &mut Command) -> Result<Transcript, GitError> {
    transcript_until(command, TRANSPORT_DEADLINE)
}

/// [`transport_transcript`] for the push that publishes a release write,
/// ended at [`PUBLICATION_DEADLINE`] rather than [`TRANSPORT_DEADLINE`].
pub(super) fn publication_transcript(command: &mut Command) -> Result<Transcript, GitError> {
    transcript_until(command, PUBLICATION_DEADLINE)
}

/// `command` run with the low-speed limit and `LC_ALL=C`, in a process group
/// of its own, until it exits or has run for `deadline` ([`run_until`]).
fn transcript_until(command: &mut Command, deadline: Duration) -> Result<Transcript, GitError> {
    limit_speed(command);
    command.env("LC_ALL", "C");
    run_until(command, deadline)
}

fn limit_speed(command: &mut Command) {
    command
        .env("GIT_HTTP_LOW_SPEED_LIMIT", LOW_SPEED_BYTES)
        .env("GIT_HTTP_LOW_SPEED_TIME", LOW_SPEED_SECONDS);
}

/// Everything a bounded command said, and how it ended.
#[derive(Debug)]
pub(super) struct Transcript {
    /// How it exited; `None` when its deadline ended it first.
    pub(super) status: Option<ExitStatus>,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    deadline: Duration,
}

impl Transcript {
    /// Its stdout when it exited zero; otherwise the error [`transport`]
    /// gives for the same run.
    pub(super) fn answer(self, command: &Command) -> Result<Vec<u8>, GitError> {
        match self.status {
            None => Err(self.ended(command)),
            Some(status) => succeeded(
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
            None if said.is_empty() => self.ended(command).to_string(),
            None => format!("{}; it had printed: {said}", self.ended(command)),
            Some(_) => GitError::Failed {
                invocation: invocation(command),
                stderr: said,
            }
            .to_string(),
        }
    }

    fn ended(&self, command: &Command) -> GitError {
        GitError::Deadline {
            invocation: invocation(command),
            deadline: self.deadline,
        }
    }
}

/// Run `command` until it exits or reaches `deadline`, keeping what it said.
/// At the deadline, let Git remove its lock files before forcing it to stop.
///
/// The command runs in a process group of its own, so ending it reaches the
/// helpers git starts for a transport (`git-remote-https`, `ssh`): they hold
/// its output pipes, and ending git alone would leave the read of its output
/// waiting on them. The same group keeps a Ctrl-C meant for knives from
/// reaching git; a fetch or push left running that way still ends at its own
/// low-speed limit or writes only the remote's copy of a ref.
fn run_until(command: &mut Command, deadline: Duration) -> Result<Transcript, GitError> {
    use rustix::process::{Pid, Signal, kill_process_group};
    use std::os::unix::process::CommandExt as _;

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|source| GitError::Run {
            invocation: invocation(command),
            source,
        })?;
    let until = Instant::now() + deadline;
    let group = Pid::from_child(&child);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (finished, drained) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || {
            let stderr = scope.spawn(move || read_pipe(stderr));
            let stdout = read_pipe(stdout);
            let stderr = stderr
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            drop(finished);
            (stdout, stderr)
        });
        let status = wait_before(&mut child, &drained, until);
        let ended = matches!(status, Ok(None));
        let status = if ended {
            let _ = kill_process_group(group, Signal::TERM);
            std::thread::sleep(TERM_GRACE);
            // Helpers can outlive the leader without holding either pipe.
            // Keep the leader unreaped so this group ID cannot be recycled.
            let _ = kill_process_group(group, Signal::KILL);
            child.wait().map(|_| None)
        } else {
            status
        };
        let (stdout, stderr) = reader
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        status
            .and_then(|status| {
                Ok(Transcript {
                    status,
                    stdout: stdout?,
                    stderr: stderr?,
                    deadline,
                })
            })
            .map_err(|source| {
                let invocation = invocation(command);
                if ended {
                    GitError::Deadline {
                        invocation,
                        deadline,
                    }
                } else {
                    GitError::Run { invocation, source }
                }
            })
    })
}

fn read_pipe(pipe: Option<impl Read>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

fn wait_before(
    child: &mut Child,
    drained: &Receiver<()>,
    until: Instant,
) -> io::Result<Option<ExitStatus>> {
    // The leader's exit is not enough: a helper can still hold either pipe.
    // Do not reap the leader while a group signal may still be needed.
    if matches!(
        drained.recv_timeout(until.saturating_duration_since(Instant::now())),
        Err(RecvTimeoutError::Timeout)
    ) {
        return Ok(None);
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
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

/// Run `command`, a git that answers each request written to its stdin
/// before it reads the next (`cat-file --batch`), with `talk` holding the
/// conversation: it writes each request, reads the answer, and gives what
/// it asked and git answered where it cannot read an answer. `expected`
/// says what it reads, for that error.
///
/// stderr is read from its own thread, so a git that says much there never
/// waits on a reader that is waiting on it. Once `talk` returns, git's
/// input is closed: git ends at the end of its input. Where `talk` read
/// every answer, git must then say nothing more on stdout: an answer past
/// the last one asked fails the read. Where it did not, the unread answers
/// end git rather than leaving it waiting to write. Where git failed, its
/// own error is the one returned, with its exit status. git is killed and
/// waited on whatever `talk` does, a panic too, before the stderr reader is
/// joined, so a git that holds stderr open cannot hold up the unwinding.
pub(super) fn converse<T>(
    command: &mut Command,
    expected: &'static str,
    talk: impl FnOnce(&mut dyn Write, &mut dyn BufRead) -> Result<T, String>,
) -> Result<T, GitError> {
    let failed_to_run = |command: &Command| {
        let invocation = invocation(command);
        move |source| GitError::Run { invocation, source }
    };
    let mut child = Reaped(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(failed_to_run(command))?,
    );
    let stdin = child.0.stdin.take();
    let stdout = child.0.stdout.take();
    let stderr = child.0.stderr.take();
    let (answer, status, said) = std::thread::scope(move |scope| {
        let drained = scope.spawn(move || read_pipe(stderr));
        // Held in here, the guard goes before the scope joins the reader.
        let mut child = child;
        let answer = match (stdin, stdout) {
            (Some(mut stdin), Some(stdout)) => {
                let mut answers = BufReader::new(stdout);
                let answer = talk(&mut stdin, &mut answers);
                drop(stdin);
                Some(answer.and_then(|answer| {
                    let mut more = Vec::new();
                    match (&mut answers).take(64).read_to_end(&mut more) {
                        Ok(0) => Ok(answer),
                        Ok(_) => Err(format!(
                            "git answered more than was asked: `{}`",
                            String::from_utf8_lossy(&more).trim_end()
                        )),
                        Err(error) => {
                            Err(format!("could not read the end of git's answers: {error}"))
                        }
                    }
                }))
            }
            _ => None,
        };
        let status = child.0.wait();
        let said = drained
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (answer, status, said)
    });
    let status = status.map_err(failed_to_run(command))?;
    let said = said.map_err(failed_to_run(command))?;
    let said = String::from_utf8_lossy(&said).trim().to_owned();
    if !status.success() {
        return Err(GitError::Failed {
            invocation: invocation(command),
            stderr: if said.is_empty() {
                format!("it ended with {status} and said nothing")
            } else {
                format!("{said} (it ended with {status})")
            },
        });
    }
    match answer {
        Some(Ok(answer)) => Ok(answer),
        Some(Err(detail)) => Err(GitError::Answer {
            invocation: invocation(command),
            expected,
            detail,
        }),
        None => Err(output_error(command, expected)),
    }
}

/// A child process that is waited on when this goes, so that one left by an
/// unwinding conversation ([`converse`]) does not stay a zombie. One waited
/// on already is not signalled.
struct Reaped(std::process::Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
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
#[allow(clippy::expect_used, reason = "fixture failures should fail the test")]
mod tests {
    use std::time::Instant;

    use super::{Command, Duration, GitError, run, run_until};

    const TEST_DEADLINE: Duration = Duration::from_secs(1);

    #[test]
    fn watchdog_releases_a_prepared_packed_refs_transaction() {
        let repository = tempfile::tempdir().expect("temporary Git repository");
        let git = |args: &[&str]| {
            run(Command::new("git")
                .current_dir(repository.path())
                .env("GIT_DEFAULT_REF_FORMAT", "files")
                .args(args))
            .expect("Git command in the test repository");
        };
        git(&["init", "-q"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "seed",
        ]);
        git(&["branch", "victim"]);
        git(&["branch", "probe"]);
        git(&["pack-refs", "--all"]);
        let packed_refs = || {
            std::fs::read_to_string(repository.path().join(".git/packed-refs"))
                .expect("packed refs")
        };
        assert!(
            packed_refs()
                .lines()
                .any(|line| line.ends_with(" refs/heads/probe")),
            "the follow-up deletion must need the packed-refs lock"
        );
        run(Command::new("mkfifo")
            .current_dir(repository.path())
            .arg("transaction-input"))
        .expect("transaction's input pipe");

        // Keep stdin open from outside Git's process group: otherwise the
        // watchdog can close it before Git gets the signal and let Git exit.
        let mut writer = Command::new("sh")
            .current_dir(repository.path())
            .args([
                "-ec",
                r"
                exec >transaction-input
                printf 'start\ndelete refs/heads/victim\nprepare\n'
                remaining=100
                while [ ! -f .git/packed-refs.lock ] && [ $remaining -gt 0 ]; do
                    remaining=$((remaining - 1))
                    sleep 0.01
                done
                if [ -f .git/packed-refs.lock ]; then
                    : >lock-observed
                fi
                exec sleep 10
                ",
            ])
            .spawn()
            .expect("transaction's input writer");
        let mut command = Command::new("sh");
        command
            .current_dir(repository.path())
            .args(["-c", "exec git update-ref --stdin <transaction-input"]);
        let transcript = run_until(&mut command, TEST_DEADLINE);
        let _ = writer.kill();
        writer.wait().expect("reap transaction's input writer");
        let transcript = transcript.expect("watchdog transcript");

        assert!(
            repository.path().join("lock-observed").is_file()
                && transcript.stdout.ends_with(b"prepare: ok\n"),
            "Git must have prepared the transaction and held packed-refs.lock: {transcript:?}"
        );
        assert!(matches!(
            transcript.answer(&command),
            Err(GitError::Deadline { deadline, .. }) if deadline == TEST_DEADLINE
        ));

        git(&[
            "-c",
            "core.packedRefsTimeout=0",
            "update-ref",
            "-d",
            "refs/heads/probe",
        ]);
        assert!(
            !packed_refs()
                .lines()
                .any(|line| line.ends_with(" refs/heads/probe"))
        );
        assert!(!repository.path().join(".git/packed-refs.lock").exists());
    }

    #[test]
    fn watchdog_gives_term_grace_then_kills_a_pipe_holding_helper() {
        let start = Instant::now();
        let transcript = run_until(
            Command::new("sh").args([
                "-c",
                r#"
                trap 'sleep 0.1; echo "TERM cleanup complete" >&2; exit 0' TERM
                sh -c 'trap "" TERM; echo "helper ready"; exec sleep 10' &
                wait
                "#,
            ]),
            TEST_DEADLINE,
        )
        .expect("watchdog transcript");

        assert!(transcript.status.is_none(), "{transcript:?}");
        assert_eq!(transcript.stdout, b"helper ready\n");
        assert_eq!(transcript.stderr, b"TERM cleanup complete\n");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "the watchdog waited {elapsed:?} for the TERM-ignoring helper"
        );
    }

    #[test]
    fn watchdog_kills_a_term_ignoring_helper_with_no_output_pipes() {
        let directory = tempfile::tempdir().expect("temporary helper directory");
        let start = Instant::now();
        let transcript = run_until(
            Command::new("sh").current_dir(directory.path()).args([
                "-c",
                r#"
                trap 'echo "leader cleaned up" >&2; exit 0' TERM
                (
                    trap '' TERM
                    : >helper-ready
                    sleep 3
                    : >deferred-work
                ) >/dev/null 2>&1 &
                wait
                "#,
            ]),
            TEST_DEADLINE,
        )
        .expect("watchdog transcript");

        assert!(directory.path().join("helper-ready").is_file());
        assert!(transcript.status.is_none(), "{transcript:?}");
        assert_eq!(transcript.stderr, b"leader cleaned up\n");

        std::thread::sleep(Duration::from_secs(5).saturating_sub(start.elapsed()));
        assert!(
            !directory
                .path()
                .join("deferred-work")
                .try_exists()
                .expect("check for the helper's deferred write"),
            "a same-group helper survived the watchdog after both output pipes closed"
        );
    }

    #[test]
    fn a_child_left_by_an_unwinding_conversation_is_reaped() {
        // Given: a running child, held as a conversation holds its git.
        let child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        // When: what holds it unwinds.
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = super::Reaped(child);
            panic!("the conversation broke");
        }));
        // Then: the child is gone, not left a zombie.
        assert!(unwound.is_err());
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "process {pid} is still there"
        );
    }

    #[test]
    fn a_conversation_that_unwinds_kills_a_git_that_holds_stderr_open() {
        // Given: a git that keeps stderr open and never ends on its own.
        let start = Instant::now();
        let mut command = Command::new("sh");
        command.args(["-c", "echo $$; exec sleep 30"]);
        // When: the conversation breaks after reading the git's pid.
        let pid = std::sync::Mutex::new(None);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::converse(&mut command, "a pid", |_, answers| -> Result<(), String> {
                let mut line = String::new();
                answers.read_line(&mut line).expect("read the pid");
                *pid.lock().expect("pid") = Some(line.trim().to_owned());
                std::panic::panic_any("the conversation broke")
            })
        }));
        // Then: the unwinding ends at once, and the git is gone.
        assert!(unwound.is_err());
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "the unwinding waited {elapsed:?} for a git that held stderr open"
        );
        let pid = pid.lock().expect("pid").clone().expect("the git's pid");
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "process {pid} is still there"
        );
    }

    #[test]
    fn an_answer_past_the_last_one_asked_fails_the_conversation() {
        // Given: a git that answers the one request, then says more.
        let mut command = Command::new("sh");
        command.args(["-c", "read line; echo \"$line\"; echo unexpected bytes"]);
        // When: the conversation asks one thing and reads one answer.
        let answer = super::converse(&mut command, "one line", |requests, answers| {
            requests
                .write_all(b"asked\n")
                .map_err(|error| error.to_string())?;
            let mut line = String::new();
            answers
                .read_line(&mut line)
                .map_err(|error| error.to_string())?;
            Ok(line)
        });
        // Then: the read fails, and says what came past the answer.
        let error = answer
            .expect_err("an answer past the last asked")
            .to_string();
        assert!(error.contains("unexpected bytes"), "{error}");
    }

    #[test]
    fn a_git_that_fails_names_its_exit_status_with_what_it_said() {
        // Given: a git that says why it fails, then exits 47, a number its
        // command line does not spell.
        let mut command = Command::new("sh");
        command.args(["-c", "echo it broke >&2; exit $((40 + 7))"]);
        // When: a conversation runs it.
        let answer = super::converse(&mut command, "nothing", |_, _| Ok(()));
        // Then: the error names both.
        let error = answer.expect_err("a failed git").to_string();
        assert!(
            error.contains("it broke") && error.contains("47"),
            "{error}"
        );
    }
}
