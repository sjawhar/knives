//! The process-wide cap on the `jj` children one knives process runs at once.

use std::io::{self, Read};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Condvar, Mutex};

/// The most `jj` child processes one knives process runs at once.
///
/// Each `jj` loads its repository's operation log and commit index for
/// itself, so its memory is its repository's size, not its work's: on a dev
/// box's lean4 checkout one holds up to 2.9 GiB resident. Several commands
/// fan work out over threads sized by the machine's CPU count (`status` gives
/// one repository's branch comparisons up to `available_parallelism` threads,
/// 288 on that box), and a CPU count says nothing about memory. On 2026-12-25
/// a session on that box held 60 `jj` at once, twice (100.6 and 113.4 GiB
/// resident between them), and the kernel killed them at its 109 GiB cap.
///
/// Eight at 3 GiB each is 24 GiB, 22% of that cap, whatever the registry's
/// size: `status --all` over 64 large repositories still runs eight. That
/// leaves room for knives' own threads (7.7 GiB resident at the first kill)
/// and for a second knives command in the same session. Eight is also the cap
/// `audit` already put on its `jj diff` scan, for the same reason.
pub const MAX_CONCURRENT_JJ_PROCESSES: usize = 8;

#[derive(Debug)]
struct JjProcessSemaphore {
    available: Mutex<usize>,
    released: Condvar,
}

impl JjProcessSemaphore {
    const fn new(permits: usize) -> Self {
        Self {
            available: Mutex::new(permits),
            released: Condvar::new(),
        }
    }

    fn acquire(&'static self) -> JjProcessPermit {
        let mut available = self
            .available
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *available == 0 {
            available = self
                .released
                .wait(available)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *available -= 1;
        drop(available);
        JjProcessPermit { semaphore: self }
    }

    fn release(&self) {
        let mut available = self
            .available
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *available += 1;
        self.released.notify_one();
        drop(available);
    }
}

#[derive(Debug)]
struct JjProcessPermit {
    semaphore: &'static JjProcessSemaphore,
}

impl Drop for JjProcessPermit {
    fn drop(&mut self) {
        self.semaphore.release();
    }
}

static JJ_PROCESS_SEMAPHORE: JjProcessSemaphore =
    JjProcessSemaphore::new(MAX_CONCURRENT_JJ_PROCESSES);

/// `command.output()`; a command that runs `jj` runs under a permit
/// ([`output_under_permit`]).
///
/// The command's own program decides whether it needs a permit, not a name
/// passed beside it that could disagree with what runs.
pub(super) fn output(command: &mut Command) -> io::Result<Output> {
    if command.get_program() == "jj" {
        output_under_permit(command)
    } else {
        command.output()
    }
}

/// Runs `command` to its exit, as `Command::output` does, while holding one
/// of the [`MAX_CONCURRENT_JJ_PROCESSES`] permits: a `jj` command, or one
/// whose child starts `jj` of its own one at a time.
///
/// The permit spans the child's whole life, spawn to exit: the cap counts
/// live children, so a permit given back while one still runs would let them
/// outnumber it. Nothing but the child runs under it, so a holder never waits
/// for another permit. No caller waits for a permit while it holds a lock a
/// `jj` child takes: the wide callers are read-only `--ignore-working-copy`
/// reads, and knives' own locks guard its state files, which `jj` never reads.
pub(super) fn output_under_permit(command: &mut Command) -> io::Result<Output> {
    let _permit = JJ_PROCESS_SEMAPHORE.acquire();
    output_reaped(command, read_to_end)
}

fn read_to_end(pipe: &mut dyn Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// `Command::output` (stdin closed, stdout and stderr captured, each pipe
/// drained by `read`), with the child gone by the time it returns, however
/// it returns.
///
/// A failure on either pipe, an error or a panic, kills the child, so the
/// other pipe closes and its reader ends: a child that holds one pipe open
/// cannot hold the run, and its caller's permit, after the other failed.
fn output_reaped(
    command: &mut Command,
    read: impl Fn(&mut dyn Read) -> io::Result<Vec<u8>> + Sync,
) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Outside the scope, so the stderr reader can kill it too. It is reaped
    // when this function returns, however it returns ([`Reaped`]).
    let child = Mutex::new(Reaped(command.spawn()?));
    let (mut stdout, mut stderr) = {
        let mut child = lock(&child);
        (child.0.stdout.take(), child.0.stderr.take())
    };
    std::thread::scope(|scope| {
        // An error or a panic on the stdout side kills the child before the
        // scope joins the stderr reader, whose pipe the child's death closes.
        let _kill = KillOnExit(&child);
        let (read, child) = (&read, &child);
        let stderr = scope.spawn(move || {
            let drained = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                stderr
                    .as_mut()
                    .map_or_else(|| Ok(Vec::new()), |pipe| read(pipe))
            }));
            if !matches!(drained, Ok(Ok(_))) {
                kill_unreaped(child);
            }
            drained.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        });
        let stdout = stdout
            .as_mut()
            .map_or_else(|| Ok(Vec::new()), |pipe| read(pipe))?;
        let stderr = stderr
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        let status = lock(child).0.wait()?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    })
}

fn lock(child: &Mutex<Reaped>) -> std::sync::MutexGuard<'_, Reaped> {
    child
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Kills the child unless it has been reaped; [`Reaped`] reaps it later.
fn kill_unreaped(child: &Mutex<Reaped>) {
    let mut child = lock(child);
    if !matches!(child.0.try_wait(), Ok(Some(_))) {
        let _ = child.0.kill();
    }
}

/// Kills the child when dropped, unless it has been reaped.
struct KillOnExit<'a>(&'a Mutex<Reaped>);

impl Drop for KillOnExit<'_> {
    fn drop(&mut self) {
        kill_unreaped(self.0);
    }
}

/// A child that is killed and reaped when it is dropped unreaped, before the
/// caller's permit is given back.
#[derive(Debug)]
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        // `wait` keeps the status it read, so a reaped child is never
        // signalled again: its pid may be another process's by now.
        if matches!(self.0.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
#[allow(
    clippy::redundant_pub_crate,
    reason = "crate-visible test helpers are consumed from sibling test modules"
)]
pub(crate) mod test_support {
    use std::fs;
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use crate::config::test_support::EnvironmentGuard;

    /// How long a test of the cap may run before its [`Watchdog`] ends it.
    pub(crate) const WATCHDOG_LIMIT: Duration = Duration::from_secs(120);

    /// Ends this test process when the test it guards has not finished within
    /// `limit`. A permit that stops waking its waiters leaves the test's
    /// joins waiting forever, and a test that hangs reports nothing.
    #[derive(Debug)]
    pub(crate) struct Watchdog {
        finished: Arc<AtomicBool>,
    }

    impl Watchdog {
        pub(crate) fn arm(test: &'static str) -> Self {
            let finished = Arc::new(AtomicBool::new(false));
            let seen = Arc::clone(&finished);
            std::thread::spawn(move || {
                let deadline = Instant::now() + WATCHDOG_LIMIT;
                while Instant::now() < deadline {
                    if seen.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                if !seen.load(Ordering::SeqCst) {
                    eprintln!(
                        "{test}: not finished after {WATCHDOG_LIMIT:?}; ending the test process rather than hang"
                    );
                    std::process::exit(101);
                }
            });
            Self { finished }
        }
    }

    impl Drop for Watchdog {
        fn drop(&mut self) {
            self.finished.store(true, Ordering::SeqCst);
        }
    }

    /// A `program` first on `PATH` that counts how many of it run at once,
    /// then stays until the test writes it a line on the `gate` FIFO. It
    /// prints nothing and exits 0.
    ///
    /// The test holds the gate open from the start, so a fake's open of it
    /// never waits, and a line written there stays until a fake reads it.
    #[derive(Debug)]
    pub(crate) struct GatedFake {
        directory: tempfile::TempDir,
        gate: fs::File,
        max: PathBuf,
    }

    impl GatedFake {
        pub(crate) fn install(environment: &EnvironmentGuard, program: &str) -> Self {
            let directory = tempfile::tempdir().expect("create fake directory");
            let path = |name: &str| directory.path().join(name);
            let (lock, current, max, gate) =
                (path("lock"), path("current"), path("max"), path("gate"));
            fs::write(&current, "0\n").expect("initialize fake counter");
            fs::write(&max, "0\n").expect("initialize fake maximum");
            let status = Command::new("mkfifo")
                .arg(&gate)
                .status()
                .expect("create the fake's gate");
            assert!(status.success(), "create the fake's gate");
            // Read-write, so the open does not wait for a reader, and the
            // FIFO keeps the lines no fake has read yet.
            let gate_end = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&gate)
                .expect("open the fake's gate");
            // The counter's lock is a file the shell creates with O_EXCL
            // (noclobber), as the fake gh's is in `forge::github`: a mkdir lock
            // let two processes hold it at once on uutils coreutils. The
            // maximum is replaced whole by a rename, since the test reads it
            // without the lock.
            let script = format!(
                r#"#!/bin/sh
set -eu
lock_counter() {{
    local_attempts=0
    until (set -C; : > '{lock}') 2>/dev/null; do
        local_attempts=$((local_attempts + 1))
        if [ "$local_attempts" -eq 1200 ]; then
            echo 'fake: timed out acquiring the counter lock' >&2
            exit 1
        fi
        sleep 0.05
    done
}}
lock_counter
active=$(( $(cat '{current}') + 1 ))
printf '%s\n' "$active" > '{current}'
if [ "$active" -gt "$(cat '{max}')" ]; then
    printf '%s\n' "$active" > '{max}.new'
    mv '{max}.new' '{max}'
fi
rm '{lock}'
IFS= read -r _ < '{gate}'
lock_counter
printf '%s\n' "$(( $(cat '{current}') - 1 ))" > '{current}'
rm '{lock}'
"#,
                lock = lock.display(),
                current = current.display(),
                max = max.display(),
                gate = gate.display(),
            );
            let fake = path(program);
            fs::write(&fake, script).expect("write fake");
            fs::set_permissions(&fake, fs::Permissions::from_mode(0o755))
                .expect("make fake executable");
            let search = std::env::var_os("PATH").unwrap_or_default();
            let search = std::env::join_paths(
                std::iter::once(directory.path().to_path_buf())
                    .chain(std::env::split_paths(&search)),
            )
            .expect("join PATH");
            environment.set("PATH", search.to_str().expect("utf-8 PATH"));
            Self {
                directory,
                gate: gate_end,
                max,
            }
        }

        pub(crate) fn directory(&self) -> &Path {
            self.directory.path()
        }

        pub(crate) fn maximum(&self) -> usize {
            fs::read_to_string(&self.max)
                .expect("read the most fakes seen at once")
                .trim()
                .parse()
                .expect("parse the most fakes seen at once")
        }

        /// The most fakes at once, read once `cap` of them have entered (or a
        /// minute has passed) and then up to five seconds more: the time any
        /// call the cap does not hold back has to enter too. It returns as
        /// soon as one past `cap` enters.
        pub(crate) fn most_at_once_after_a_wave(&self, cap: usize) -> usize {
            let mut deadline = Instant::now() + Duration::from_secs(60);
            let mut reached_cap = false;
            loop {
                let observed = self.maximum();
                let now = Instant::now();
                if observed > cap || now >= deadline {
                    return observed;
                }
                if observed == cap && !reached_cap {
                    reached_cap = true;
                    deadline = now + Duration::from_secs(5);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        /// A guard that lets `calls` fakes through the gate when dropped: on
        /// the way out of a failed assertion too, so a failure does not leave
        /// callers waiting on their fakes and a scope waiting on the callers.
        pub(crate) const fn release_on_drop(&self, calls: usize) -> Release<'_> {
            Release { fake: self, calls }
        }
    }

    /// See [`GatedFake::release_on_drop`].
    #[derive(Debug)]
    pub(crate) struct Release<'a> {
        fake: &'a GatedFake,
        calls: usize,
    }

    impl Drop for Release<'_> {
        fn drop(&mut self) {
            let mut gate = &self.fake.gate;
            for _ in 0..self.calls {
                let _ = writeln!(gate, "release");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::MAX_CONCURRENT_JJ_PROCESSES;
    use super::test_support::{GatedFake, Watchdog};
    use crate::config::test_support::{EnvironmentGuard, environment_lock};

    /// Twice the cap's calls, spread over the three ways this module starts
    /// `jj`, all at once: one cap's worth runs, and the rest wait for one to
    /// finish. Without the cap all of them run together.
    #[test]
    fn every_way_knives_starts_jj_waits_for_a_process_wide_permit() {
        const CALLS: usize = MAX_CONCURRENT_JJ_PROCESSES * 2;

        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        let fake = GatedFake::install(&environment, "jj");
        let _watchdog = Watchdog::arm("every_way_knives_starts_jj_waits_for_a_process_wide_permit");
        std::thread::scope(|scope| {
            let release = fake.release_on_drop(CALLS);
            // The gate holds the first children open while we start the rest.
            // A start barrier would strand the workers if a later spawn failed.
            let (attempted, attempts) = mpsc::channel();
            let workers = (0..CALLS)
                .map(|call| {
                    let attempted = attempted.clone();
                    let repository = fake.directory();
                    scope.spawn(move || {
                        attempted.send(()).expect("report the call attempt");
                        let ran = match call % 3 {
                            0 => crate::jj::command_args("jj", &["root"]).map(drop),
                            1 => crate::jj::command_output("jj", &["root"]).map(drop),
                            _ => crate::jj::changed_files_for_diff_args(repository, &[]).map(drop),
                        };
                        ran.expect("fake jj succeeds");
                    })
                })
                .collect::<Vec<_>>();
            drop(attempted);
            let deadline = Instant::now() + Duration::from_secs(60);
            for _ in 0..CALLS {
                attempts
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("each jj worker attempts a call");
            }
            assert_eq!(
                fake.most_at_once_after_a_wave(MAX_CONCURRENT_JJ_PROCESSES),
                MAX_CONCURRENT_JJ_PROCESSES,
                "{CALLS} calls started at once: a cap's worth of jj may run, and only that"
            );
            drop(release);
            for worker in workers {
                worker.join().expect("jj worker does not panic");
            }
        });
        let observed = fake.maximum();
        assert!(
            observed <= MAX_CONCURRENT_JJ_PROCESSES,
            "observed {observed} concurrent jj processes; the cap is {MAX_CONCURRENT_JJ_PROCESSES}"
        );
    }

    /// When draining a child's pipes fails, by an error or a panic, the child
    /// is killed and reaped before the run returns, so it cannot outlive the
    /// permit its caller holds.
    #[test]
    fn a_child_whose_pipes_fail_is_gone_when_its_run_returns() {
        let _environment = environment_lock();
        let directory = tempfile::tempdir().expect("create the child's directory");
        let pid_file = directory.path().join("pid");
        let child = directory.path().join("child");
        std::fs::write(
            &child,
            format!(
                "#!/bin/sh\necho $$ > '{}'\nexec sleep 10\n",
                pid_file.display()
            ),
        )
        .expect("write the child");
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o755))
            .expect("make the child executable");
        let started = || {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(pid) = std::fs::read_to_string(&pid_file)
                    .ok()
                    .and_then(|text| text.trim().parse::<u32>().ok())
                {
                    return pid;
                }
                assert!(Instant::now() < deadline, "the child wrote no pid");
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        for panics in [false, true] {
            let _ = std::fs::remove_file(&pid_file);
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::output_reaped(&mut Command::new(&child), |_pipe| {
                    started();
                    assert!(!panics, "an injected panic while draining a pipe");
                    Err(io::Error::other("an injected pipe read error"))
                })
            }));
            assert!(
                matches!(&ran, Ok(Err(_))) != panics,
                "the run ended as injected (panic: {panics}): {:?}",
                ran.as_ref()
                    .map(|result| result.as_ref().map(|output| output.status))
            );
            let pid = started();
            assert!(
                !Path::new(&format!("/proc/{pid}")).exists(),
                "the child {pid} is still a process after its run returned (panic: {panics})"
            );
        }
    }

    /// A failure while draining stderr alone, by an error or a panic, kills
    /// the child too: one that keeps stdout open must not hold its caller,
    /// and the permit, until it exits on its own.
    #[test]
    fn a_child_whose_stderr_fails_while_stdout_stays_open_is_gone_promptly() {
        let _environment = environment_lock();
        let directory = tempfile::tempdir().expect("create the child's directory");
        let pid_file = directory.path().join("pid");
        let child = directory.path().join("child");
        // One byte on stderr marks that pipe for the reader; stdout stays
        // open, and silent, for thirty seconds.
        std::fs::write(
            &child,
            format!(
                "#!/bin/sh\necho $$ > '{}'\nprintf E >&2\nexec sleep 30\n",
                pid_file.display()
            ),
        )
        .expect("write the child");
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o755))
            .expect("make the child executable");
        let pid = || {
            std::fs::read_to_string(&pid_file)
                .expect("the child wrote its pid")
                .trim()
                .parse::<u32>()
                .expect("parse the child's pid")
        };

        for panics in [false, true] {
            let _ = std::fs::remove_file(&pid_file);
            let started = Instant::now();
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::output_reaped(&mut Command::new(&child), |pipe| {
                    let mut first = [0; 1];
                    let read = pipe.read(&mut first)?;
                    if first.get(..read) == Some(b"E".as_slice()) {
                        assert!(!panics, "an injected panic while draining stderr");
                        return Err(io::Error::other("an injected stderr read error"));
                    }
                    let mut rest = first.get(..read).unwrap_or_default().to_vec();
                    pipe.read_to_end(&mut rest)?;
                    Ok(rest)
                })
            }));
            let took = started.elapsed();
            assert!(
                matches!(&ran, Ok(Err(_))) != panics,
                "the run ended as injected (panic: {panics}): {:?}",
                ran.as_ref()
                    .map(|result| result.as_ref().map(|output| output.status))
            );
            assert!(
                took < Duration::from_secs(10),
                "the run took {took:?} with stdout held open (panic: {panics}); the child sleeps 30 s"
            );
            let pid = pid();
            assert!(
                !Path::new(&format!("/proc/{pid}")).exists(),
                "the child {pid} is still a process after its run returned (panic: {panics})"
            );
        }
    }
}
