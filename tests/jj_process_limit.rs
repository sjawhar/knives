//! One knives process runs no more than `MAX_CONCURRENT_JJ_PROCESSES` `jj`
//! children at once, however wide the work it fans out.
//!
//! `status` compares each branch with the upstream trunk on threads sized by
//! the machine's CPU count. On a 288-CPU dev box that put 60 `jj` on one large
//! repository at once, and the kernel killed them at the session's memory cap.
//! The test runs the same per-repository gather as `status --all`, with two
//! repositories side by side and a worker for every branch. Each repository
//! fits within the cap on its own, but together they would exceed it.
//!
//! The only test in this file, so the binary it builds has no other thread
//! that reads `PATH` while the test changes it.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::commands::status;
use knives::config::FormerNames;
use knives::jj::MAX_CONCURRENT_JJ_PROCESSES;
use knives::store::Store;
use lab::{Lab, lab_entry, lab_fork};
use std::os::unix::fs::PermissionsExt as _;
use std::time::{Duration, Instant};

/// Counts the branch comparisons that reach `jj` through `PATH`, then runs
/// the real `jj` with the same arguments. The test holds the initial wave
/// so that even workers on a busy machine have time to reach the cap.
struct CountingJj {
    directory: tempfile::TempDir,
    previous_path: std::ffi::OsString,
}

impl CountingJj {
    fn install() -> Self {
        let real = lab::on_path("jj");
        let directory = tempfile::tempdir().expect("create counting jj directory");
        let path = |name: &str| directory.path().join(name);
        std::fs::write(path("current"), "0\n").expect("initialize counter");
        std::fs::write(path("max"), "0\n").expect("initialize maximum");
        std::fs::write(path("calls"), "").expect("initialize call log");
        // The counter's lock is a file the shell creates with O_EXCL
        // (noclobber), as the fake gh's is in `knives::forge::github`.
        // Rename the maximum because the watcher reads it without the lock.
        let script = format!(
            r#"#!/bin/sh
set -eu
if [ "${{4-}}" != diff ] || [ "${{5-}}" != --name-only ]; then
    exec '{real}' "$@"
fi
lock_counter() {{
    attempts=0
    until (set -C; : > '{lock}') 2>/dev/null; do
        attempts=$((attempts + 1))
        if [ "$attempts" -eq 1200 ]; then
            echo 'counting jj: timed out acquiring the counter lock' >&2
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
printf '%s\n' "$*" >> '{calls}'
rm '{lock}'
attempts=0
while [ ! -f '{released}' ]; do
    attempts=$((attempts + 1))
    if [ "$attempts" -eq 1200 ]; then
        echo 'counting jj: timed out waiting for the test to release the wave' >&2
        exit 1
    fi
    sleep 0.1
done
status=0
'{real}' "$@" || status=$?
lock_counter
printf '%s\n' "$(( $(cat '{current}') - 1 ))" > '{current}'
rm '{lock}'
exit "$status"
"#,
            lock = path("lock").display(),
            current = path("current").display(),
            max = path("max").display(),
            calls = path("calls").display(),
            released = path("released").display(),
            real = real.display(),
        );
        let jj = path("jj");
        std::fs::write(&jj, script).expect("write counting jj");
        std::fs::set_permissions(&jj, std::fs::Permissions::from_mode(0o755))
            .expect("make counting jj executable");
        let previous_path = std::env::var_os("PATH").expect("PATH");
        let search = std::env::join_paths(
            std::iter::once(directory.path().to_path_buf())
                .chain(std::env::split_paths(&previous_path)),
        )
        .expect("join PATH");
        // SAFETY: this file's one test is the only thread of its binary that
        // reads the environment (see the module documentation).
        unsafe { std::env::set_var("PATH", search) };
        Self {
            directory,
            previous_path,
        }
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.directory.path().join(name)).expect("read the counter")
    }

    fn maximum(&self) -> usize {
        self.read("max").trim().parse().expect("parse the maximum")
    }

    /// Let the first wave build up before comparing paths. Keep a full wave
    /// open briefly so a ninth comparison can expose a missing permit.
    fn release_first_wave(&self) -> usize {
        let mut deadline = Instant::now() + Duration::from_secs(60);
        let mut reached_cap = false;
        let first_wave = loop {
            let observed = self.maximum();
            let now = Instant::now();
            if observed > MAX_CONCURRENT_JJ_PROCESSES || now >= deadline {
                break observed;
            }
            if observed == MAX_CONCURRENT_JJ_PROCESSES && !reached_cap {
                reached_cap = true;
                deadline = now + Duration::from_secs(5);
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        std::fs::write(self.directory.path().join("released"), "").expect("release the wave");
        first_wave
    }

    fn calls(&self) -> Vec<String> {
        self.read("calls").lines().map(str::to_owned).collect()
    }
}

impl Drop for CountingJj {
    fn drop(&mut self) {
        // SAFETY: as in `install`.
        unsafe { std::env::set_var("PATH", &self.previous_path) };
    }
}

/// Ends this test process when the gathers have not finished within two
/// minutes. A permit that stops waking its waiters leaves the joins below
/// waiting forever, and a test that hangs reports nothing.
struct Watchdog {
    finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Watchdog {
    fn arm() -> Self {
        use std::sync::atomic::Ordering;
        let limit = Duration::from_secs(120);
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = std::sync::Arc::clone(&finished);
        std::thread::spawn(move || {
            let deadline = Instant::now() + limit;
            while Instant::now() < deadline {
                if seen.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if !seen.load(Ordering::SeqCst) {
                eprintln!(
                    "the gathers had not finished after {limit:?}; ending the test process rather than hang"
                );
                std::process::exit(101);
            }
        });
        Self { finished }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.finished
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn repositories_gathered_side_by_side_run_no_more_jj_at_once_than_the_cap() {
    const BRANCHES: usize = MAX_CONCURRENT_JJ_PROCESSES;

    let first = Lab::new();
    let second = Lab::new();
    let mut expected = Vec::new();
    for (name, lab) in [("first", &first), ("second", &second)] {
        for branch in 0..BRANCHES {
            let target = format!("feat/{name}-{branch}");
            lab.branch(&target, &format!("b{branch}.txt"), "branch\n");
            expected.push(target);
        }
    }
    let [first_entry, second_entry] = [&first, &second].map(lab_entry);
    let forks = [
        lab_fork(&first, "first", &first_entry),
        lab_fork(&second, "second", &second_entry),
    ];
    let state = tempfile::tempdir().expect("state directory");
    let store = Store::open(
        state.path().join("state.json"),
        &FormerNames::new(),
        &forks.each_ref().map(|fork| &fork.upstream),
    )
    .expect("open store");

    let options = status::Options {
        probe: true,
        forge: None,
        cache: None,
        registry: None,
        workers: BRANCHES,
    };
    let counting = CountingJj::install();
    let watchdog = Watchdog::arm();
    let (reports, first_wave) = std::thread::scope(|scope| {
        let watcher = scope.spawn(|| counting.release_first_wave());
        let gather = |fork: &knives::bind::Fork<'_>| status::gather(fork, &store, &options);
        let runs = forks
            .each_ref()
            .map(|fork| scope.spawn(move || gather(fork)));
        let first_wave = watcher.join().expect("the first wave is released");
        let reports = runs.map(|run| run.join().expect("join gather").expect("gather"));
        (reports, first_wave)
    });
    drop(watchdog);
    let (observed, calls) = (counting.maximum(), counting.calls());
    drop(counting);

    // Then: every fixture branch went through jj once, with a full wave at the cap.
    for report in reports {
        assert!(
            report.problems.is_empty(),
            "{}: gather through the counting jj reported {:?}",
            report.repo,
            report.problems
        );
    }
    let mut targets = calls
        .iter()
        .map(|call| {
            call.rsplit_once(" --to ")
                .expect("branch comparison")
                .1
                .to_owned()
        })
        .collect::<Vec<_>>();
    targets.sort_unstable();
    expected.sort_unstable();
    assert_eq!(targets, expected, "each fixture branch was compared once");
    assert_eq!(
        first_wave, MAX_CONCURRENT_JJ_PROCESSES,
        "observed {first_wave} concurrent jj processes before releasing the first wave"
    );
    assert!(
        (2..=MAX_CONCURRENT_JJ_PROCESSES).contains(&observed),
        "observed {observed} concurrent jj processes"
    );
}
