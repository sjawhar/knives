//! The process-wide cap on the `jj` children one knives process runs at once.

use std::process::{Command, Output};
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

/// `command.output()`; when the command runs `jj`, run while holding one of
/// the [`MAX_CONCURRENT_JJ_PROCESSES`] permits ([`with_permit`]).
///
/// The command's own program decides whether it needs a permit, not a name
/// passed beside it that could disagree with what runs.
pub(super) fn output(command: &mut Command) -> std::io::Result<Output> {
    if command.get_program() == "jj" {
        with_permit(|| command.output())
    } else {
        command.output()
    }
}

/// Runs `run`, which runs one child to its exit, while holding one of the
/// [`MAX_CONCURRENT_JJ_PROCESSES`] permits: a `jj` child, or a child that
/// starts `jj` of its own one at a time.
///
/// The permit spans the child's whole life, spawn to exit: the cap counts
/// live children, so a permit given back after the spawn would let them
/// outnumber it. Nothing but the child runs under it, so a holder never waits
/// for another permit. No caller waits for a permit while it holds a lock a
/// `jj` child takes: the wide callers are read-only `--ignore-working-copy`
/// reads, and knives' own locks guard its state files, which `jj` never reads.
pub(super) fn with_permit<T>(run: impl FnOnce() -> T) -> T {
    let _permit = JJ_PROCESS_SEMAPHORE.acquire();
    run()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::MAX_CONCURRENT_JJ_PROCESSES;
    use crate::config::test_support::{EnvironmentGuard, environment_lock};

    /// A `jj` first on `PATH` that counts how many of it run at once, then
    /// stays until the test writes it a line on the `gate` FIFO. It prints
    /// nothing and exits 0.
    ///
    /// The test holds the gate open from the start, so a fake's open of it
    /// never waits, and a line written there stays until a fake reads it.
    struct FakeJj {
        directory: tempfile::TempDir,
        gate: fs::File,
        max: PathBuf,
    }

    impl FakeJj {
        fn install(environment: &EnvironmentGuard) -> Self {
            let directory = tempfile::tempdir().expect("create fake jj directory");
            let path = |name: &str| directory.path().join(name);
            let (lock, current, max, gate) =
                (path("lock"), path("current"), path("max"), path("gate"));
            fs::write(&current, "0\n").expect("initialize fake jj counter");
            fs::write(&max, "0\n").expect("initialize fake jj maximum");
            let status = Command::new("mkfifo")
                .arg(&gate)
                .status()
                .expect("create the fake jj gate");
            assert!(status.success(), "create the fake jj gate");
            // Read-write, so the open does not wait for a reader, and the
            // FIFO keeps the lines no fake has read yet.
            let gate_end = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&gate)
                .expect("open the fake jj gate");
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
        if [ "$local_attempts" -eq 200 ]; then
            echo 'fake jj: timed out acquiring the counter lock' >&2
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
            let jj = path("jj");
            fs::write(&jj, script).expect("write fake jj");
            fs::set_permissions(&jj, fs::Permissions::from_mode(0o755))
                .expect("make fake jj executable");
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

        fn repository(&self) -> &Path {
            self.directory.path()
        }

        fn maximum(&self) -> usize {
            fs::read_to_string(&self.max)
                .expect("read the most fake jj seen at once")
                .trim()
                .parse()
                .expect("parse the most fake jj seen at once")
        }

        /// Wait for one wave, then give any unbounded caller time to enter
        /// before releasing the fake children.
        fn most_at_once_after_a_cohort(&self) -> usize {
            let mut deadline = Instant::now() + Duration::from_secs(60);
            let mut reached_cap = false;
            loop {
                let observed = self.maximum();
                let now = Instant::now();
                if observed > MAX_CONCURRENT_JJ_PROCESSES || now >= deadline {
                    return observed;
                }
                if observed == MAX_CONCURRENT_JJ_PROCESSES && !reached_cap {
                    reached_cap = true;
                    deadline = now + Duration::from_secs(5);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// Lets `calls` fakes through the gate when dropped: on the way out of a
    /// failed assertion too, so a failure does not leave the workers waiting
    /// on their fakes and the scope waiting on the workers.
    struct Release<'a> {
        fake: &'a FakeJj,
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

    /// Twice the cap's calls, spread over the three ways this module starts
    /// `jj`, all at once: one cap's worth runs, and the rest wait for one to
    /// finish. Without the cap all of them run together.
    #[test]
    fn every_way_knives_starts_jj_waits_for_a_process_wide_permit() {
        const CALLS: usize = MAX_CONCURRENT_JJ_PROCESSES * 2;

        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        let fake = FakeJj::install(&environment);
        std::thread::scope(|scope| {
            let release = Release {
                fake: &fake,
                calls: CALLS,
            };
            // The gate holds the first children open while we start the rest.
            // A start barrier would strand the workers if a later spawn failed.
            let (attempted, attempts) = mpsc::channel();
            let workers = (0..CALLS)
                .map(|call| {
                    let attempted = attempted.clone();
                    let repository = fake.repository();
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
                fake.most_at_once_after_a_cohort(),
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
}
