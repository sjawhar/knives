//! The landed probes of a `knives status` stopped at any moment leave its
//! repository as they found it.
//!
//! The landed probe replays each branch onto the upstream trunk. When those
//! replays went into the repository, git took `packed-refs.lock` for each
//! replayed commit, and a `status` that a harness stopped at its time limit
//! while it held the lock left the file behind: every jj write in that clone
//! then failed until someone deleted it. Here `status` is stopped at several
//! moments, among them the first lock file it creates. After each stop the
//! repository holds no lock file, its operation log is as it was, and the next
//! jj write succeeds.
//!
//! Not covered: the open at the start of `status` still merges divergent
//! operation heads into the repository, and that merge can write commits,
//! keep refs and `packed-refs.lock`. The fixture has one operation head.

#![cfg(target_os = "linux")]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use std::mem::MaybeUninit;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use lab::{Lab, extend_branch, knives_command, operation_ids};
use rustix::fs::inotify;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};

/// How one run of `knives status` is stopped.
#[derive(Clone, Copy, Debug)]
enum Stop {
    /// With this signal, the moment it creates its first lock file in `.git`.
    AtFirstLock(Signal),
    /// With this signal, this long after it starts.
    After(Duration, Signal),
}

/// What a run created in `.git` and whether it was stopped before it ended.
struct Run {
    stop: Stop,
    created_locks: Vec<String>,
    stopped: bool,
}

/// A fork of eight three-commit branches, two of which conflict with a trunk
/// that has moved on, and a registry that names it. Its refs are packed, as a
/// clone's are once git has collected garbage in it: only then does a ref
/// update take `packed-refs.lock`.
fn fork_with_branches() -> (Lab, tempfile::TempDir) {
    let lab = Lab::new();
    for index in 0..8 {
        let name = format!("feat/b{index}");
        let file = if index % 4 == 0 {
            "shared.txt".to_owned()
        } else {
            format!("b{index}.txt")
        };
        lab.branch(&name, &file, "one\n");
        extend_branch(&lab, &name, &file, "two\n");
        extend_branch(&lab, &name, &format!("more{index}.txt"), "three\n");
    }
    lab.upstream_trunk_file("shared.txt", "upstream\n");
    git(&lab.work, &["pack-refs", "--all"]);
    assert!(
        lab.work.join(".git/packed-refs").exists(),
        "fixture: the refs are packed"
    );
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.lab]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/lab.git\"\n",
            lab.upstream.display()
        ),
    )
    .expect("write registry");
    (lab, home)
}

fn git(directory: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// Run `knives status` with its landed probe, stopped as `stop` says, and
/// return once every process of its group has ended.
fn run_status(lab: &Lab, home: &Path, stop: Stop) -> Run {
    let git_dir = lab.work.join(".git");
    let events = inotify::init(inotify::CreateFlags::CLOEXEC).expect("start inotify");
    let _ = inotify::add_watch(&events, &git_dir, inotify::WatchFlags::CREATE)
        .expect("watch the repository's git directory");
    let wake = tempfile::tempdir().expect("create a wake directory");
    let wake_watch = inotify::add_watch(&events, wake.path(), inotify::WatchFlags::CREATE)
        .expect("watch the wake directory");
    let mut child = knives_command(
        &lab.work,
        home,
        lab.temp_path(),
        &["--text", "status", "lab", "--no-github"],
    )
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .process_group(0)
    .spawn()
    .expect("start knives status");
    let group = Pid::from_child(&child);
    let (created_locks, stopped) = std::thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            let mut buffer = [MaybeUninit::<u8>::uninit(); 4096];
            let mut reader = inotify::Reader::new(&events, &mut buffer);
            let mut created = Vec::new();
            let mut stopped = false;
            loop {
                let event = reader.next().expect("read an inotify event");
                if event.wd() == wake_watch {
                    break;
                }
                let name = event
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if Path::new(&name)
                    .extension()
                    .is_none_or(|extension| extension != "lock")
                {
                    continue;
                }
                if let Stop::AtFirstLock(signal) = stop
                    && !stopped
                {
                    let _ = kill_process_group(group, signal);
                    stopped = true;
                }
                created.push(name);
            }
            (created, stopped)
        });
        let timed = match stop {
            Stop::After(delay, signal) => stop_after(&mut child, group, delay, signal),
            Stop::AtFirstLock(_) => false,
        };
        let _ = child.wait().expect("wait for knives status");
        wait_for_group(group);
        std::fs::write(wake.path().join("ended"), "").expect("wake the watcher");
        let (created, at_lock) = watcher.join().expect("the watcher panicked");
        (created, at_lock || timed)
    });
    Run {
        stop,
        created_locks,
        stopped,
    }
}

/// Stop `child`'s group with `signal` once `delay` has passed, unless it
/// ended first; whether it was stopped.
fn stop_after(child: &mut Child, group: Pid, delay: Duration, signal: Signal) -> bool {
    let deadline = Instant::now() + delay;
    loop {
        if child.try_wait().expect("poll knives status").is_some() {
            return false;
        }
        if Instant::now() >= deadline {
            let _ = kill_process_group(group, signal);
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Wait up to a minute until no process of `group` is left, the `jj`
/// children of a stopped knives included.
fn wait_for_group(group: Pid) {
    for _ in 0..6_000 {
        if test_kill_process_group(group).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = kill_process_group(group, Signal::KILL);
    panic!("a process of the stopped status was still running after a minute");
}

/// Every lock file under `directory`.
fn lock_files(directory: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![directory.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).expect("read a repository directory") {
            let path = entry.expect("read a directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "lock")
            {
                found.push(path);
            }
        }
    }
    found
}

/// Whether jj can write in `repository` now: a new commit writes a git
/// object and a ref, as every jj command that changes a commit does.
fn jj_can_write(repository: &Path) -> Result<(), String> {
    let output = Command::new("jj")
        .args([
            "--ignore-working-copy",
            "new",
            "root()",
            "--no-edit",
            "-m",
            "written after a stopped status",
        ])
        .current_dir(repository)
        .output()
        .expect("run jj");
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

#[test]
fn a_status_stopped_at_any_moment_leaves_no_lock_and_jj_still_writes() {
    // Given: a fork with several branches to probe, its refs packed
    let (lab, home) = fork_with_branches();
    let stops = [
        Stop::AtFirstLock(Signal::TERM),
        Stop::AtFirstLock(Signal::KILL),
        Stop::After(Duration::ZERO, Signal::TERM),
        Stop::After(Duration::from_millis(30), Signal::KILL),
        Stop::After(Duration::from_millis(100), Signal::TERM),
        Stop::After(Duration::from_millis(250), Signal::KILL),
        Stop::After(Duration::from_millis(600), Signal::TERM),
    ];

    let mut failures = Vec::new();
    let mut stopped = 0;
    for stop in stops {
        // When: `status` runs and is stopped
        let operations = operation_ids(&lab.work);
        let run = run_status(&lab, home.path(), stop);

        // Then: it took no lock it could leave behind, left none, and
        // recorded no operation; and jj writes in the repository again
        let left = lock_files(&lab.work.join(".git"));
        let recorded = operation_ids(&lab.work) != operations;
        let write = jj_can_write(&lab.work);
        stopped += usize::from(run.stopped);
        if !run.created_locks.is_empty() || !left.is_empty() || recorded || write.is_err() {
            failures.push(format!(
                "stopped {:?} (before it ended: {}): created {:?}; left {left:?}; \
                 recorded an operation: {recorded}; next jj write: {write:?}",
                run.stop, run.stopped, run.created_locks
            ));
        }
        for lock in left {
            std::fs::remove_file(lock).expect("clear a leftover lock for the next run");
        }
    }
    // A control: runs that all ended before their stop would show nothing.
    assert!(
        stopped >= 2,
        "only {stopped} of the runs were stopped before they ended"
    );
    assert!(
        failures.is_empty(),
        "a stopped `knives status` can leave the repository locked:\n{}",
        failures.join("\n")
    );
}
