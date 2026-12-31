//! `knives finish` never loses work: it snapshots the workspace into jj before
//! forgetting or removing it, and refuses while something may still be working
//! there — another process on this machine inside the workspace, or a claim
//! taken in a place (another host or agent box) whose processes it cannot see.
//! A place on this host in a boot that has ended is not one: nothing of it runs.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

#[path = "common/race.rs"]
mod race;

use lab::{Lab, another_place_on_this_host, ended_boot, release_test_home, this_boot};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};

const OWNER: &str = "ses_fff688";

fn start(lab: &Lab, home: &tempfile::TempDir) -> PathBuf {
    let started = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "start",
            "feat/gamma",
            "--repo",
            "demo",
            "--why",
            "carry the queue fix",
        ],
    )
    .env("KNIVES_OWNER", OWNER)
    .output()
    .expect("start");
    assert!(started.status.success(), "{started:?}");
    let workspace = lab.work.parent().expect("parent").join("feat-gamma");
    assert!(workspace.join(".jj").is_dir(), "fixture: no workspace");
    workspace
}

fn finish(lab: &Lab, home: &tempfile::TempDir, extra: &[&str]) -> Output {
    let mut args = vec!["--text", "finish", "feat/gamma", "--repo", "demo"];
    args.extend_from_slice(extra);
    lab::knives_command(&lab.work, home.path(), lab.temp_path(), &args)
        .env("KNIVES_OWNER", OWNER)
        .output()
        .expect("finish")
}

fn shown(output: &Output) -> String {
    format!(
        "status {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// What `state.json` records about the branch's claim, null where it records
/// none.
fn claim_state(home: &tempfile::TempDir) -> Value {
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("state.json")).expect("read state"),
    )
    .expect("parse state");
    state["claims"]["demo/feat/gamma"].clone()
}

fn claim_held(home: &tempfile::TempDir) -> bool {
    claim_state(home)["owner"] == Value::String(OWNER.to_owned())
}

/// Whether `state.json` records any claim on the branch, whoever holds it.
fn claim_recorded(home: &tempfile::TempDir) -> bool {
    !claim_state(home).is_null()
}

/// The fork's ledger entries, oldest first.
fn ledger_entries(home: &tempfile::TempDir) -> Vec<knives::ledger::Entry> {
    knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries
}

fn jj(checkout: &Path, args: &[&str]) -> String {
    let output = Command::new("jj")
        .arg("--ignore-working-copy")
        .args(args)
        .current_dir(checkout)
        .output()
        .expect("run jj");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A `sleep` that stops when dropped.
struct Sleeper(Child);

impl Sleeper {
    fn spawn(configure: impl FnOnce(&mut Command)) -> Self {
        let mut command = Command::new("sleep");
        command.arg("120");
        configure(&mut command);
        Self(command.spawn().expect("spawn sleep"))
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Record in `state.json` that the branch's claim was taken in `place`,
/// during `boot`, or during no boot it records.
fn claim_taken_in(home: &tempfile::TempDir, place: &str, boot: Option<&str>) {
    let path = home.path().join("state.json");
    let mut state: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read state"))
            .expect("parse state");
    let claim = state["claims"]["demo/feat/gamma"]
        .as_object_mut()
        .expect("start recorded a claim");
    assert!(
        claim.get("place").is_some_and(Value::is_string),
        "start recorded no place: {claim:?}"
    );
    claim.insert("place".to_owned(), Value::String(place.to_owned()));
    claim.remove("boot");
    if let Some(boot) = boot {
        claim.insert("boot".to_owned(), Value::String(boot.to_owned()));
    }
    std::fs::write(&path, state.to_string()).expect("write state");
}

#[test]
fn finish_keeps_an_edit_no_jj_command_has_seen_and_names_its_commit() {
    // Given: a file written in the workspace after the last jj command there
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    std::fs::write(workspace.join("notes.txt"), "draft\n").expect("write the edit");

    // When: the branch is finished
    let finished = finish(&lab, &home, &[]);

    // Then: the edit is in a commit of the repository, the one finish names
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(!workspace.exists(), "{}", shown(&finished));
    let carrying = jj(
        &lab.work,
        &[
            "log",
            "--no-graph",
            "-r",
            r#"files("notes.txt")"#,
            "-T",
            r#"commit_id.short(12) ++ "\n""#,
        ],
    );
    assert!(
        !carrying.trim().is_empty(),
        "no commit holds the edit: {}",
        shown(&finished)
    );
    let stdout = String::from_utf8_lossy(&finished.stdout);
    let commit = stdout
        .split("its working copy is kept as change ")
        .nth(1)
        .and_then(|rest| rest.split("(commit ").nth(1))
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("finish named no commit: {}", shown(&finished)));
    assert_eq!(
        jj(&lab.work, &["file", "show", "-r", commit, "notes.txt"]),
        "draft\n"
    );
}

#[test]
fn finish_releases_the_claim_and_keeps_the_workspace_when_jj_cannot_snapshot_every_file() {
    // Given: a new file over jj's default snapshot.max-new-file-size (1 MiB)
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    std::fs::write(workspace.join("big.bin"), vec![b'x'; 2 * 1024 * 1024]).expect("write");

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);

    // Then: it exits incomplete, naming what jj refused, and the claim is gone:
    // the branch is not locked to a session that has already walked away
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("big.bin"), "{}", shown(&refused));
    assert!(stderr.contains("claim released"), "{}", shown(&refused));
    assert!(!claim_recorded(&home), "{}", shown(&refused));
    let entries = ledger_entries(&home);
    assert_eq!(
        entries.last().map(|entry| entry.text.as_str()),
        Some("claim released"),
        "was: {entries:?}"
    );
    assert_eq!(
        entries
            .last()
            .and_then(|entry| entry.claim_change.as_deref()),
        Some("released"),
        "was: {entries:?}"
    );

    // And: the directory and the workspace are exactly as they were, so the
    // next `start` of this branch adopts them with the edit still in place
    assert!(workspace.join("big.bin").is_file());
    let names = jj(&lab.work, &["workspace", "list", "-T", r#"name ++ "\n""#]);
    assert!(names.contains("feat-gamma"), "{names}");
}

#[test]
fn finish_refuses_while_a_process_works_in_the_workspace() {
    // Given: a process (not knives, not its ancestors, not its session's) with
    // its working directory in the workspace
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let sleeper = Sleeper::spawn(|command| {
        command.current_dir(&workspace);
    });

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses and names the process; nothing changed
    assert_eq!(refused.status.code(), Some(2), "{}", shown(&refused));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!("pid {} (sleep 120)", sleeper.pid())),
        "{}",
        shown(&refused)
    );
    assert!(workspace.is_dir());
    assert!(claim_held(&home));

    // When: the process is gone
    drop(sleeper);
    let finished = finish(&lab, &home, &[]);

    // Then: finish goes through
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(!workspace.exists());
}

#[test]
fn finish_refusing_a_live_process_escapes_the_control_characters_of_its_command() {
    // Given: a process in the workspace whose command line carries terminal
    // control characters, which the session that started it chose. The start
    // refusal escapes this same list (src/commands/start.rs, claim_evidence);
    // the finish refusal prints it, so it is text a terminal reads too.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let sleeper = Sleeper::spawn(|command| {
        use std::os::unix::process::CommandExt;
        command
            .current_dir(&workspace)
            .arg0("sleep\u{1b}]0;held\u{7}");
    });

    // When: the holder finishes the branch
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses and names the process, and no control character of that
    // command line survived into the terminal
    assert_eq!(refused.status.code(), Some(2), "{}", shown(&refused));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!("pid {}", sleeper.pid())),
        "{}",
        shown(&refused)
    );
    assert!(
        !stderr.contains('\u{1b}'),
        "an escape character reached the terminal: {stderr:?}"
    );
    assert!(
        !stderr.contains('\u{7}'),
        "a bell character reached the terminal: {stderr:?}"
    );
}

#[test]
fn finish_refuses_while_a_process_holds_a_file_in_the_workspace_open() {
    // Given: a process elsewhere with a file of the workspace open
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    std::fs::write(workspace.join("notes.txt"), "draft\n").expect("write");
    let held = std::fs::File::open(workspace.join("notes.txt")).expect("open");
    let sleeper = Sleeper::spawn(|command| {
        command.current_dir(lab.temp_path()).stdin(held);
    });

    // When: the branch is finished, then forced
    let refused = finish(&lab, &home, &[]);
    let forced = finish(&lab, &home, &["--force", "--why", "the reader is a test"]);

    // Then: the plain finish names the process; the forced one goes through
    assert_eq!(refused.status.code(), Some(2), "{}", shown(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(&format!("pid {}", sleeper.pid())),
        "{}",
        shown(&refused)
    );
    assert!(forced.status.success(), "{}", shown(&forced));
    assert!(!workspace.exists());
}

#[test]
fn the_finishing_sessions_own_processes_do_not_count() {
    // Given: a process of the finishing session (its harness started it, so it
    // carries the session) working in the workspace
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let _own = Sleeper::spawn(|command| {
        command.current_dir(&workspace).env("KNIVES_OWNER", OWNER);
    });

    // When: the branch is finished by that session
    let finished = finish(&lab, &home, &[]);

    // Then: it goes through
    assert!(finished.status.success(), "{}", shown(&finished));
}

#[test]
fn a_duplicate_harness_of_the_same_session_counts() {
    // Given: a process carrying the finishing session that the finishing
    // harness did not start: orphaned away from this test's process tree, as a
    // second harness of the session would be
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let spawned = Command::new("sh")
        .args([
            "-c",
            "cd \"$1\" && nohup sleep 120 >/dev/null 2>&1 & echo $!",
            "sh",
        ])
        .arg(&workspace)
        .env("KNIVES_OWNER", OWNER)
        .output()
        .expect("spawn the duplicate");
    let pid = String::from_utf8_lossy(&spawned.stdout).trim().to_owned();
    assert!(!pid.is_empty(), "{spawned:?}");

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);
    let _ = Command::new("kill").arg(&pid).status();

    // Then: the duplicate is named and nothing changed
    assert_eq!(refused.status.code(), Some(2), "{}", shown(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(&format!("pid {pid} ")),
        "{}",
        shown(&refused)
    );
    assert!(workspace.is_dir());
    assert!(claim_held(&home));
}

#[test]
fn a_duplicate_under_the_same_launcher_counts() {
    // Given: one launcher that carries the session starts a duplicate working
    // in the workspace and, beside it, the harness (`python3`) whose shell runs
    // `knives finish`: knives ← bash ← python3 ← sh, duplicate ← sh
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let script = r#"
        ws=$1; shift
        (cd "$ws" && exec sleep 120) &
        duplicate=$!
        echo "duplicate $duplicate" >&2
        python3 -c 'import subprocess, sys; sys.exit(subprocess.call(sys.argv[1:]))' \
            bash -c '"$@"; exit $?' bash "$@"
        status=$?
        kill "$duplicate"
        exit "$status"
    "#;
    let mut command = Command::new("sh");
    command
        .args(["-c", script, "sh"])
        .arg(&workspace)
        .arg(env!("CARGO_BIN_EXE_knives"))
        .args(["--text", "finish", "feat/gamma", "--repo", "demo"])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .env("KNIVES_OWNER", OWNER);
    let refused = command.output().expect("run the launcher");

    // Then: the duplicate is named and nothing changed
    let stderr = String::from_utf8_lossy(&refused.stderr);
    let duplicate = stderr
        .lines()
        .find_map(|line| line.strip_prefix("duplicate "))
        .unwrap_or_else(|| panic!("no duplicate started: {}", shown(&refused)))
        .to_owned();
    assert_eq!(refused.status.code(), Some(2), "{}", shown(&refused));
    assert!(
        stderr.contains(&format!("pid {duplicate} ")),
        "{}",
        shown(&refused)
    );
    assert!(workspace.is_dir());
    assert!(claim_held(&home));
}

#[test]
fn a_forced_release_over_another_owners_claim_records_the_live_process() {
    // The release leaves the displaced owner's workspace as it is, and it
    // still reads it: the live-process gate is what `--force` passes here,
    // and the one entry carries both the forced release and what was working
    // in the directory.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let sleeper = Sleeper::spawn(|command| {
        command.current_dir(&workspace);
    });

    // When: another session releases the claim by force
    let forced = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "finish",
            "feat/gamma",
            "--repo",
            "demo",
            "--force",
            "--why",
            "the owner session died",
        ],
    )
    .env("KNIVES_OWNER", "agent-two")
    .output()
    .expect("force finish another owner's claim");

    // Then: the release goes through, the entry names the process it went
    // over beside the claim it ended, and the directory is untouched
    assert!(forced.status.success(), "{}", shown(&forced));
    let entries = ledger_entries(&home);
    let released = entries.last().expect("an entry for the release");
    assert!(
        released
            .text
            .contains(&format!("released {OWNER}'s claim by force")),
        "was: {released:?}"
    );
    assert!(
        released.text.contains(&format!(
            "finished by force while in use by pid {} (sleep 120)",
            sleeper.pid()
        )) && released.text.ends_with(": the owner session died"),
        "was: {released:?}"
    );
    assert_eq!(released.claim_change.as_deref(), Some("released"));
    assert_eq!(released.previous_owner.as_deref(), Some(OWNER));
    assert!(!claim_recorded(&home), "{}", shown(&forced));
    assert!(workspace.is_dir(), "{}", shown(&forced));
}

#[test]
fn the_owners_forced_release_over_a_live_process_records_its_why() {
    // The claim's own holder, finishing in the place it claimed from, passes
    // only the live-process gate with `--force --why`: that reason is why the
    // claim was released, and the entry's field says so, not only its prose.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let sleeper = Sleeper::spawn(|command| {
        command.current_dir(&workspace);
    });

    // When: the owner finishes by force over the process
    let forced = finish(
        &lab,
        &home,
        &["--force", "--why", "the owner forces its own"],
    );

    // Then: the release entry carries the `--why` as the claim change's reason
    assert!(forced.status.success(), "{}", shown(&forced));
    let entries = ledger_entries(&home);
    let released = entries.last().expect("an entry for the release");
    assert_eq!(
        released.claim_change.as_deref(),
        Some("released"),
        "was: {released:?}"
    );
    assert!(
        released.text.contains(&format!(
            "finished by force while in use by pid {} (sleep 120)",
            sleeper.pid()
        )),
        "was: {released:?}"
    );
    assert_eq!(
        released.claim_change_why.as_deref(),
        Some("the owner forces its own"),
        "was: {released:?}"
    );
    assert!(
        released.previous_owner.is_none(),
        "the owner displaced nobody: {released:?}"
    );
    assert!(!claim_recorded(&home), "{}", shown(&forced));
}

/// Moves the workspace at `workspace` to a sibling and leaves `workspace` a
/// chain of two symbolic links to it; returns where it now is.
fn behind_two_links(workspace: &Path) -> PathBuf {
    let real = workspace.with_file_name("feat-gamma-real");
    let middle = workspace.with_file_name("feat-gamma-middle");
    std::fs::rename(workspace, &real).expect("move the workspace");
    std::os::unix::fs::symlink(&real, &middle).expect("link the middle");
    std::os::unix::fs::symlink(&middle, workspace).expect("link the path");
    real
}

#[test]
fn finish_keeps_the_edit_of_a_workspace_behind_a_chain_of_links_and_removes_it() {
    // Given: the workspace `start` opened, with an edit, moved and reached
    // through two symbolic links
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    std::fs::write(workspace.join("notes.txt"), "draft\n").expect("write the edit");
    let real = behind_two_links(&workspace);

    // When: the branch is finished
    let finished = finish(&lab, &home, &[]);

    // Then: the edit is in a commit; the directory and the link at the path
    // are removed, and only then the registration
    assert!(finished.status.success(), "{}", shown(&finished));
    let carrying = jj(
        &lab.work,
        &[
            "log",
            "--no-graph",
            "-r",
            r#"files("notes.txt")"#,
            "-T",
            r#"commit_id.short(12) ++ "\n""#,
        ],
    );
    assert!(!carrying.trim().is_empty(), "{}", shown(&finished));
    assert!(
        std::fs::symlink_metadata(&real).is_err(),
        "the directory behind the links survived: {}",
        shown(&finished)
    );
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "the link at the path survived: {}",
        shown(&finished)
    );
    let names = jj(&lab.work, &["workspace", "list", "-T", r#"name ++ "\n""#]);
    assert!(!names.contains("feat-gamma"), "{names}");
}

#[test]
fn finish_refuses_a_link_to_a_workspace_start_recorded_no_directory_for() {
    // Given: the workspace reached through two symbolic links, under a claim
    // an older knives took, which recorded no directory
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let real = behind_two_links(&workspace);
    let path = home.path().join("state.json");
    let mut state: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read state"))
            .expect("parse state");
    state
        .as_object_mut()
        .expect("state object")
        .remove("workspaces");
    std::fs::write(&path, state.to_string()).expect("write state");

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses, naming the link and the directory it leads to; the
    // directory, the link, the registration and the claim stay
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    let target = real.canonicalize().expect("resolve the directory");
    assert!(
        stderr.contains(&format!(
            "{} is a symbolic link to {}",
            workspace.display(),
            target.display()
        )),
        "{}",
        shown(&refused)
    );
    assert!(real.join(".jj").is_dir());
    assert!(std::fs::symlink_metadata(&workspace).is_ok());
    let names = jj(&lab.work, &["workspace", "list", "-T", r#"name ++ "\n""#]);
    assert!(names.contains("feat-gamma"), "{names}");
    assert!(claim_held(&home));

    // When: `start` takes the directory as the workspace, as the refusal
    // says, and the branch is finished again
    start(&lab, &home);
    let finished = finish(&lab, &home, &[]);

    // Then: the directory and the link go, then the registration
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(
        std::fs::symlink_metadata(&real).is_err(),
        "{}",
        shown(&finished)
    );
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "{}",
        shown(&finished)
    );
    let names = jj(&lab.work, &["workspace", "list", "-T", r#"name ++ "\n""#]);
    assert!(!names.contains("feat-gamma"), "{names}");
}

#[test]
fn finish_does_not_forget_an_unreadable_workspace_behind_a_link() {
    // Given: the workspace reached through a symbolic link, its state corrupt
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let real = behind_two_links(&workspace);
    std::fs::write(real.join(".jj/working_copy/checkout"), b"\xff\xfe garbage")
        .expect("corrupt the working-copy state");

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses; the workspace stays registered and the claim held
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    let names = jj(&lab.work, &["workspace", "list", "-T", r#"name ++ "\n""#]);
    assert!(names.contains("feat-gamma"), "{names}");
    assert!(claim_held(&home));
}

/// The names of the workspaces the checkout's repository lists, one a line.
fn workspace_names(checkout: &Path) -> String {
    jj(checkout, &["workspace", "list", "-T", r#"name ++ "\n""#])
}

/// The C source of a library that, loaded into a process, moves the
/// directory `KNIVES_TEST_CHECKED` names to `KNIVES_TEST_MOVE_TO` and puts
/// the one at `KNIVES_TEST_SUBSTITUTE` in its place, once, right before the
/// first open of that path that follows no symbolic link at its end: a
/// removal's open, after every check of the directory. It says so on stderr.
const REPLACE_BEFORE_OPEN: &str = r#"
#undef _FORTIFY_SOURCE
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <unistd.h>

typedef int (*open_fn)(const char *, int, ...);
typedef int (*openat_fn)(int, const char *, int, ...);

static int fired;

/* Whether `path`, opened relative to `fd`, names `checked`. */
static int names_checked(int fd, const char *path, const char *checked)
{
    if (strcmp(path, checked) == 0) {
        return 1;
    }
    const char *slash = strrchr(checked, '/');
    if (slash == NULL || fd == AT_FDCWD || strcmp(path, slash + 1) != 0) {
        return 0;
    }
    char link[64];
    char parent[4096];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t length = readlink(link, parent, sizeof parent);
    return length == slash - checked && memcmp(parent, checked, (size_t)length) == 0;
}

static void replace_before(int fd, const char *path, int flags)
{
    const char *checked = getenv("KNIVES_TEST_CHECKED");
    if (fired || checked == NULL || (flags & O_NOFOLLOW) == 0 ||
        !names_checked(fd, path, checked)) {
        return;
    }
    fired = 1;
    const char *aside = getenv("KNIVES_TEST_MOVE_TO");
    const char *substitute = getenv("KNIVES_TEST_SUBSTITUTE");
    if (aside == NULL || substitute == NULL || rename(checked, aside) != 0 ||
        rename(substitute, checked) != 0) {
        perror("replacement fixture");
        _exit(78);
    }
    fputs("replacement fixture: put another directory at the checked path before its open\n",
          stderr);
}

static mode_t mode_of(int flags, va_list args)
{
    return ((flags & O_CREAT) != 0 || (flags & O_TMPFILE) == O_TMPFILE) ? va_arg(args, mode_t) : 0;
}

#define OPEN_AT(name)                                                                    \
    int name(int fd, const char *path, int flags, ...)                                   \
    {                                                                                    \
        va_list args;                                                                    \
        va_start(args, flags);                                                           \
        mode_t mode = mode_of(flags, args);                                              \
        va_end(args);                                                                    \
        replace_before(fd, path, flags);                                                 \
        openat_fn real = (openat_fn)dlsym(RTLD_NEXT, #name);                             \
        return real(fd, path, flags, mode);                                              \
    }

#define OPEN(name)                                                                       \
    int name(const char *path, int flags, ...)                                           \
    {                                                                                    \
        va_list args;                                                                    \
        va_start(args, flags);                                                           \
        mode_t mode = mode_of(flags, args);                                              \
        va_end(args);                                                                    \
        replace_before(AT_FDCWD, path, flags);                                           \
        open_fn real = (open_fn)dlsym(RTLD_NEXT, #name);                                 \
        return real(path, flags, mode);                                                  \
    }

OPEN_AT(openat)
OPEN_AT(openat64)
OPEN(open)
OPEN(open64)
"#;

/// [`REPLACE_BEFORE_OPEN`], built in `scratch`.
fn replacement_fixture(scratch: &Path) -> PathBuf {
    let source = scratch.join("replace_before_open.c");
    let library = scratch.join("replace_before_open.so");
    std::fs::write(&source, REPLACE_BEFORE_OPEN).expect("write the fixture's source");
    let built = Command::new("cc")
        .args([
            "-Wall", "-Wextra", "-Werror", "-O2", "-shared", "-fPIC", "-o",
        ])
        .arg(&library)
        .arg(&source)
        .arg("-ldl")
        .output()
        .expect("run cc");
    assert!(
        built.status.success(),
        "fixture: cc failed: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    library
}

/// [`finish`] with `library` ([`REPLACE_BEFORE_OPEN`]) loaded, to put the
/// directory at `substitute` in place of the one at `checked`, which goes to
/// `aside`.
fn finish_replacing(
    lab: &Lab,
    home: &tempfile::TempDir,
    library: &Path,
    [checked, aside, substitute]: [&Path; 3],
) -> Output {
    lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    )
    .env("KNIVES_OWNER", OWNER)
    .env("LD_PRELOAD", library)
    .env("KNIVES_TEST_CHECKED", checked)
    .env("KNIVES_TEST_MOVE_TO", aside)
    .env("KNIVES_TEST_SUBSTITUTE", substitute)
    .output()
    .expect("finish")
}

/// The workspace `start` opened, reached through two symbolic links, where
/// it now is, and another directory beside it with a file of its own.
fn linked_workspace_beside_another(lab: &Lab, home: &tempfile::TempDir) -> (PathBuf, PathBuf) {
    let workspace = start(lab, home);
    let real = behind_two_links(&workspace)
        .canonicalize()
        .expect("resolve the workspace");
    let other = real.with_file_name("unrelated");
    std::fs::create_dir(&other).expect("create the other directory");
    std::fs::write(other.join("sentinel.txt"), "not a workspace\n").expect("write its file");
    (real, other)
}

#[test]
fn finish_removes_nothing_of_a_directory_put_in_place_of_the_workspace_after_its_check() {
    // Given: the workspace `start` opened, reached through two symbolic
    // links, and a fixture that puts another directory at the workspace's
    // path once every check is done, right before the removal opens it
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let (real, other) = linked_workspace_beside_another(&lab, &home);
    let workspace = lab.work.parent().expect("parent").join("feat-gamma");
    let aside = real.with_file_name("feat-gamma-aside");
    let fixture = tempfile::tempdir().expect("fixture directory");

    // When: the branch is finished with the fixture loaded
    let refused = finish_replacing(
        &lab,
        &home,
        &replacement_fixture(fixture.path()),
        [&real, &aside, &other],
    );

    // Then: the directory was replaced, and finish removed nothing of the
    // one it found: it names the path and says the finish is not done; the
    // directory moved aside, the link and the registration stay
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("replacement fixture: put another directory"),
        "the fixture did not fire: {}",
        shown(&refused)
    );
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    assert!(
        real.join("sentinel.txt").is_file(),
        "the directory put in place was removed: {}",
        shown(&refused)
    );
    let stdout = String::from_utf8_lossy(&refused.stdout);
    assert!(
        stdout.contains(&format!("{}, which the symbolic link", real.display()))
            && stdout.contains("another was put in its place"),
        "{}",
        shown(&refused)
    );
    assert!(aside.join(".jj").is_dir(), "{}", shown(&refused));
    assert!(
        std::fs::symlink_metadata(&workspace).is_ok_and(|found| found.is_symlink()),
        "{}",
        shown(&refused)
    );
    assert!(workspace_names(&lab.work).contains("feat-gamma"));
    assert!(
        claim_held(&home),
        "the claim was released: {}",
        shown(&refused)
    );
}

#[test]
fn finish_with_the_replacement_fixture_loaded_and_nothing_replaced_removes_the_workspace() {
    // Given: the case above, with the fixture watching a path nothing opens
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let (real, other) = linked_workspace_beside_another(&lab, &home);
    let workspace = lab.work.parent().expect("parent").join("feat-gamma");
    let unopened = real.with_file_name("never-opened");
    let fixture = tempfile::tempdir().expect("fixture directory");

    // When: the branch is finished with the fixture loaded
    let finished = finish_replacing(
        &lab,
        &home,
        &replacement_fixture(fixture.path()),
        [&unopened, &real.with_file_name("aside"), &other],
    );

    // Then: nothing was replaced; the directory and the link go, then the
    // registration, and the other directory stays
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(
        !String::from_utf8_lossy(&finished.stderr).contains("replacement fixture"),
        "{}",
        shown(&finished)
    );
    assert!(
        std::fs::symlink_metadata(&real).is_err(),
        "{}",
        shown(&finished)
    );
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "{}",
        shown(&finished)
    );
    assert!(other.join("sentinel.txt").is_file());
    assert!(!workspace_names(&lab.work).contains("feat-gamma"));
}

/// `finish feat/gamma` by its owner with the race fixture at `library`
/// loaded, set as `settings` say ([`race::with_race`]). With
/// `KNIVES_TEST_RACE_TRACE` set, the fixture names each `statx` it counts,
/// and the output is printed: how a `stat:N` row finds its `N`.
fn finish_racing(
    lab: &Lab,
    home: &tempfile::TempDir,
    library: &Path,
    settings: &[(&str, &Path)],
) -> Output {
    let mut command = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    );
    command.env("KNIVES_OWNER", OWNER);
    race::with_race(&mut command, library, settings);
    let trace = std::env::var_os("KNIVES_TEST_RACE_TRACE").is_some();
    if trace {
        command.env("KNIVES_RACE_TRACE", "1");
    }
    let output = command.output().expect("finish");
    if trace {
        eprintln!("{}", shown(&output));
    }
    output
}

/// Whether the race fixture acted in `output`'s run, at `at` ("open",
/// "removal" or "stat").
fn raced(output: &Output, at: &str) -> bool {
    String::from_utf8_lossy(&output.stderr).contains(&format!("race fixture: acted at the {at}"))
}

/// A copy of the workspace at `workspace`, made at `copy` with every file
/// and jj's state in it, plus a file of its own, which is returned.
fn copy_of_workspace(workspace: &Path, copy: &Path) -> PathBuf {
    let copied = Command::new("cp")
        .arg("-a")
        .arg(workspace)
        .arg(copy)
        .output()
        .expect("run cp");
    assert!(copied.status.success(), "{copied:?}");
    let only = copy.join("copy-only.txt");
    std::fs::write(&only, "the copy's own\n").expect("write the copy's file");
    only
}

/// The workspace `start` opened, a copy of it beside it, and where the race
/// fixture moves the workspace when it puts the copy in its place: the
/// workspace, the copy, the copy's own file and that place.
fn workspace_and_copy(lab: &Lab, home: &tempfile::TempDir) -> [PathBuf; 4] {
    let workspace = start(lab, home);
    let copy = workspace.with_file_name("feat-gamma-copy");
    let only = copy_of_workspace(&workspace, &copy);
    let aside = workspace.with_file_name("feat-gamma-aside");
    [workspace, copy, only, aside]
}

/// Finishes feat/gamma where the race fixture puts the copy
/// ([`workspace_and_copy`]) in place of the workspace right after the
/// `count`th `statx` of the workspace's path.
fn finish_swapping_after_stat(
    lab: &Lab,
    home: &tempfile::TempDir,
    [workspace, copy, _, aside]: &[PathBuf; 4],
    count: &str,
) -> Output {
    let fixture = tempfile::tempdir().expect("fixture directory");
    finish_racing(
        lab,
        home,
        &race::race_fixture(fixture.path()),
        &[
            ("AT", Path::new(count)),
            ("CHECKED", workspace),
            ("MOVE_FROM", workspace),
            ("MOVE_TO", aside),
            ("SUBSTITUTE", copy),
            ("PUT_AT", workspace),
        ],
    )
}

#[test]
fn finish_refuses_a_copy_put_in_place_of_the_workspace_after_its_record_matched() {
    // Given: the workspace `start` opened, and a copy of it with a file of
    // its own, which the race fixture puts at the workspace's path right
    // after the read that matched the path to the directory `start` opened
    // (the third `statx` of the path: the first two read jj's record of
    // it), before the directory there is read for the disposal
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let paths = workspace_and_copy(&lab, &home);
    let [workspace, _, only, aside] = &paths;

    // When: the branch is finished
    let refused = finish_swapping_after_stat(&lab, &home, &paths, "stat:3");

    // Then: the copy is not the directory `start` opened, so it is refused
    // and nothing changed: the copy and its file, the workspace moved aside,
    // the registration and the claim all stay
    assert!(
        raced(&refused, "stat"),
        "the fixture did not act: {}",
        shown(&refused)
    );
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(&format!(
            "{} is not the directory `knives start` opened as its workspace",
            workspace.display()
        )),
        "{}",
        shown(&refused)
    );
    assert!(
        workspace
            .join(only.file_name().expect("file name"))
            .is_file(),
        "the copy was removed: {}",
        shown(&refused)
    );
    assert!(aside.join(".jj").is_dir(), "{}", shown(&refused));
    assert!(workspace_names(&lab.work).contains("feat-gamma"));
    assert!(claim_held(&home), "{}", shown(&refused));
}

#[test]
fn finish_refuses_a_copy_put_in_place_of_the_workspace_before_its_record_matched() {
    // Given: the case above, with the copy put in place one read earlier,
    // before the read that matches the path to the directory `start` opened
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let paths = workspace_and_copy(&lab, &home);
    let [workspace, _, only, aside] = &paths;

    // When: the branch is finished
    let refused = finish_swapping_after_stat(&lab, &home, &paths, "stat:2");

    // Then: the copy is refused as a copy, and nothing changed
    assert!(
        raced(&refused, "stat"),
        "the fixture did not act: {}",
        shown(&refused)
    );
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("it is a copy of it, or one made since"),
        "{}",
        shown(&refused)
    );
    assert!(
        workspace
            .join(only.file_name().expect("file name"))
            .is_file()
    );
    assert!(aside.join(".jj").is_dir());
    assert!(workspace_names(&lab.work).contains("feat-gamma"));
    assert!(claim_held(&home));
}

#[test]
fn finish_leaves_a_directory_put_in_place_of_the_emptied_workspace_before_it_goes() {
    // Given: the workspace `start` opened, and an empty directory of no
    // workspace, which the race fixture puts at the workspace's path once
    // the workspace is emptied, right before the step that removes the
    // directory itself by its name
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let aside = workspace.with_file_name("feat-gamma-aside");
    let theirs = workspace.with_file_name("theirs");
    std::fs::create_dir(&theirs).expect("create the other directory");
    let fixture = tempfile::tempdir().expect("fixture directory");

    // When: the branch is finished
    let refused = finish_racing(
        &lab,
        &home,
        &race::race_fixture(fixture.path()),
        &[
            ("AT", Path::new("remove")),
            ("CHECKED", &workspace),
            ("MOVE_FROM", &workspace),
            ("MOVE_TO", &aside),
            ("SUBSTITUTE", &theirs),
            ("PUT_AT", &workspace),
        ],
    );

    // Then: the other directory is left at the path, and the finish is not
    // done: the registration and the claim stay
    assert!(
        raced(&refused, "removal"),
        "the fixture did not act: {}",
        shown(&refused)
    );
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    assert!(
        workspace.is_dir(),
        "the directory put in place was removed: {}",
        shown(&refused)
    );
    assert!(
        String::from_utf8_lossy(&refused.stdout).contains("another entry was put at its path"),
        "{}",
        shown(&refused)
    );
    assert!(aside.is_dir(), "{}", shown(&refused));
    assert!(workspace_names(&lab.work).contains("feat-gamma"));
    assert!(claim_held(&home), "{}", shown(&refused));
}

#[test]
fn finish_with_the_race_fixture_watching_a_path_nothing_removes_removes_the_workspace() {
    // Given: the workspace `start` opened, and the race fixture watching for
    // the removal of a path nothing removes
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let theirs = workspace.with_file_name("theirs");
    std::fs::create_dir(&theirs).expect("create the other directory");
    let fixture = tempfile::tempdir().expect("fixture directory");

    // When: the branch is finished
    let finished = finish_racing(
        &lab,
        &home,
        &race::race_fixture(fixture.path()),
        &[
            ("AT", Path::new("remove")),
            ("CHECKED", &workspace.with_file_name("never-removed")),
            ("MOVE_FROM", &workspace),
            ("MOVE_TO", &workspace.with_file_name("aside")),
            ("SUBSTITUTE", &theirs),
            ("PUT_AT", &workspace),
        ],
    );

    // Then: the fixture did nothing; the workspace goes, then its
    // registration and the claim, and the other directory stays
    assert!(!raced(&finished, "removal"), "{}", shown(&finished));
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "{}",
        shown(&finished)
    );
    assert!(theirs.is_dir());
    assert!(!workspace_names(&lab.work).contains("feat-gamma"));
    assert!(!claim_held(&home), "{}", shown(&finished));
}

/// Finishes feat/gamma, taken up behind two symbolic links
/// ([`started_behind_two_links`]), where the race fixture, at the call `at`
/// on `checked`, moves the link at the workspace's path aside and writes a
/// regular file there; the directory the links led to and the path.
fn finish_putting_a_file_at_the_link(
    at: &str,
    checked: Option<&str>,
) -> (Output, Lab, tempfile::TempDir, PathBuf, PathBuf) {
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let real = started_behind_two_links(&lab, &home)
        .canonicalize()
        .expect("resolve the workspace");
    let workspace = lab.work.parent().expect("parent").join("feat-gamma");
    let fixture = tempfile::tempdir().expect("fixture directory");
    let checked = checked.map_or_else(
        || {
            if at == "open" {
                real.clone()
            } else {
                workspace.clone()
            }
        },
        |name| workspace.with_file_name(name),
    );
    let output = finish_racing(
        &lab,
        &home,
        &race::race_fixture(fixture.path()),
        &[
            ("AT", Path::new(at)),
            ("CHECKED", &checked),
            ("MOVE_FROM", &workspace),
            (
                "MOVE_TO",
                &workspace.with_file_name("feat-gamma-link-aside"),
            ),
            ("WRITE_AT", &workspace),
        ],
    );
    (output, lab, home, real, workspace)
}

/// Asserts that `refused` removed the directory the links led to, `real`,
/// and left the regular file the race fixture put at the link's path,
/// `workspace`, with the registration and the claim.
fn assert_file_at_the_link_kept(
    refused: &Output,
    (lab, home): (&Lab, &tempfile::TempDir),
    (real, workspace): (&Path, &Path),
) {
    assert_eq!(refused.status.code(), Some(3), "{}", shown(refused));
    assert_eq!(
        std::fs::read_to_string(workspace).ok().as_deref(),
        Some("theirs\n"),
        "the file put at the link's path was removed: {}",
        shown(refused)
    );
    assert!(
        String::from_utf8_lossy(&refused.stdout).contains("is no longer the symbolic link to it"),
        "{}",
        shown(refused)
    );
    assert!(
        std::fs::symlink_metadata(real).is_err(),
        "{}",
        shown(refused)
    );
    assert!(workspace_names(&lab.work).contains("feat-gamma"));
    assert!(claim_held(home), "{}", shown(refused));
}

#[test]
fn finish_leaves_a_file_put_at_the_link_while_the_workspace_behind_it_is_removed() {
    // Given: the workspace taken up behind two symbolic links, and the race
    // fixture, at the removal's open of the directory they lead to, moves the
    // link at the workspace's path aside and writes a file there
    // When: the branch is finished
    let (refused, lab, home, real, workspace) = finish_putting_a_file_at_the_link("open", None);

    // Then: the directory goes, but what is at the path is no longer the
    // link: it is left, and the finish is not done
    assert!(
        raced(&refused, "open"),
        "the fixture did not act: {}",
        shown(&refused)
    );
    assert_file_at_the_link_kept(&refused, (&lab, &home), (&real, &workspace));
}

#[test]
fn finish_leaves_a_file_put_at_the_link_right_before_the_link_goes() {
    // Given: the case above, with the file put at the link's path right
    // before the step that removes the link by its name
    // When: the branch is finished
    let (refused, lab, home, real, workspace) = finish_putting_a_file_at_the_link("remove", None);

    // Then: the file is left, and the finish is not done
    assert!(
        raced(&refused, "removal"),
        "the fixture did not act: {}",
        shown(&refused)
    );
    assert_file_at_the_link_kept(&refused, (&lab, &home), (&real, &workspace));
}

#[test]
fn finish_with_the_race_fixture_watching_a_path_nothing_removes_removes_the_link_and_workspace() {
    // Given: the case above, with the fixture watching a path nothing
    // removes
    // When: the branch is finished
    let (finished, lab, home, real, workspace) =
        finish_putting_a_file_at_the_link("remove", Some("never-removed"));

    // Then: the fixture did nothing; the directory and the link go, then the
    // registration and the claim
    assert!(!raced(&finished, "removal"), "{}", shown(&finished));
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(
        std::fs::symlink_metadata(&real).is_err(),
        "{}",
        shown(&finished)
    );
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "{}",
        shown(&finished)
    );
    assert!(!workspace_names(&lab.work).contains("feat-gamma"));
    assert!(!claim_held(&home), "{}", shown(&finished));
}

/// The workspace `start` opened, reached through two symbolic links and
/// taken up again through them, so that `start` recorded the directory they
/// lead to; where it now is.
fn started_behind_two_links(lab: &Lab, home: &tempfile::TempDir) -> PathBuf {
    let workspace = start(lab, home);
    let real = behind_two_links(&workspace);
    start(lab, home);
    real
}

#[test]
fn finish_keeps_a_workspace_the_links_at_its_path_no_longer_lead_to() {
    // Given: the workspace taken up through two symbolic links, with an edit
    // no jj command has seen, then the middle link pointed at nothing
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let real = started_behind_two_links(&lab, &home);
    let workspace = lab.work.parent().expect("parent").join("feat-gamma");
    let edit = real.join("notes.txt");
    std::fs::write(&edit, "draft\n").expect("write the edit");
    let middle = workspace.with_file_name("feat-gamma-middle");
    std::fs::remove_file(&middle).expect("remove the middle link");
    std::os::unix::fs::symlink("absent", &middle).expect("point the middle link at nothing");

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses, naming the path and the directory still there; the
    // directory, its edit, the registration and the claim stay
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    let target = real.canonicalize().expect("resolve the directory");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(&format!(
            "{} does not lead to {}",
            workspace.display(),
            target.display()
        )),
        "{}",
        shown(&refused)
    );
    assert!(edit.is_file(), "{}", shown(&refused));
    assert!(workspace_names(&lab.work).contains("feat-gamma"));
    assert!(claim_held(&home), "{}", shown(&refused));

    // When: the path is linked to the directory again, as the refusal says,
    // and the branch is finished again
    std::fs::remove_file(&workspace).expect("remove the link at the path");
    std::os::unix::fs::symlink(&target, &workspace).expect("link the path to the directory");
    let finished = finish(&lab, &home, &[]);

    // Then: the edit is in a commit; the directory and the link go, then the
    // registration
    assert!(finished.status.success(), "{}", shown(&finished));
    let carrying = jj(
        &lab.work,
        &[
            "log",
            "--no-graph",
            "-r",
            r#"files("notes.txt")"#,
            "-T",
            r#"commit_id.short(12) ++ "\n""#,
        ],
    );
    assert!(!carrying.trim().is_empty(), "{}", shown(&finished));
    assert!(
        std::fs::symlink_metadata(&target).is_err(),
        "{}",
        shown(&finished)
    );
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "{}",
        shown(&finished)
    );
    assert!(!workspace_names(&lab.work).contains("feat-gamma"));
}

#[test]
fn finish_forgets_a_workspace_whose_directory_is_gone_from_behind_its_links() {
    // Given: the workspace taken up through two symbolic links, then its
    // directory removed, so the links lead to nothing
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let real = started_behind_two_links(&lab, &home);
    std::fs::remove_dir_all(&real).expect("remove the directory");

    // When: the branch is finished
    let finished = finish(&lab, &home, &[]);

    // Then: nothing of it survives, so its registration is forgotten and the
    // claim released
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(!workspace_names(&lab.work).contains("feat-gamma"));
    assert!(!claim_recorded(&home), "{}", shown(&finished));
}

#[test]
fn the_start_finish_names_for_a_workspace_jj_added_behind_links_takes_it_up_for_removal() {
    // Given: feat-gamma's workspace added by jj, which no knives claim holds,
    // then moved and reached through two symbolic links
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = lab.work.parent().expect("parent").join("feat-gamma");
    let added = Command::new("jj")
        .args(["workspace", "add", "--name", "feat-gamma"])
        .arg(&workspace)
        .current_dir(&lab.work)
        .output()
        .expect("run jj");
    assert!(added.status.success(), "{added:?}");
    let real = behind_two_links(&workspace);

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses, keeps the directory and the registration, and names
    // a `knives start` to take the directory up
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    assert!(real.join(".jj").is_dir());
    assert!(workspace_names(&lab.work).contains("feat-gamma"));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    let printed = stderr
        .split('`')
        .find(|part| part.starts_with("knives start "))
        .unwrap_or_else(|| panic!("no `knives start` printed: {}", shown(&refused)));

    // When: that command is run as printed, from the checkout
    let words: Vec<&str> = printed.split_whitespace().skip(1).collect();
    let started = lab::knives_command(&lab.work, home.path(), lab.temp_path(), &words)
        .env("KNIVES_OWNER", OWNER)
        .output()
        .expect("start");

    // Then: it takes the directory up, and the next finish removes the
    // directory and the link, then the registration
    assert!(started.status.success(), "`{printed}`: {}", shown(&started));
    let finished = finish(&lab, &home, &[]);
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(
        std::fs::symlink_metadata(&real).is_err(),
        "{}",
        shown(&finished)
    );
    assert!(
        std::fs::symlink_metadata(&workspace).is_err(),
        "{}",
        shown(&finished)
    );
    assert!(!workspace_names(&lab.work).contains("feat-gamma"));
}

#[test]
fn finish_does_not_forget_a_workspace_whose_repository_pointer_cannot_be_read() {
    // Given: the workspace's `.jj/repo` pointer leads nowhere, so what is at
    // the path cannot be told apart from a workspace with work in it
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    std::fs::write(workspace.join(".jj/repo"), "../nowhere/repo").expect("break the pointer");

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses; the workspace stays registered and the claim held
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    let names = jj(&lab.work, &["workspace", "list", "-T", r#"name ++ "\n""#]);
    assert!(names.contains("feat-gamma"), "{names}");
    assert!(claim_held(&home));
    assert!(workspace.is_dir());
}

#[test]
fn finish_does_not_forget_a_workspace_it_cannot_look_into() {
    use std::os::unix::fs::PermissionsExt as _;
    // Given: the workspace's `.jj` cannot be read, so what is under it cannot
    // be told from a workspace with work in it
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let state = workspace.join(".jj");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o000)).expect("chmod");

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    // Then: it refuses; the workspace stays registered and the claim held
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    let names = jj(&lab.work, &["workspace", "list", "-T", r#"name ++ "\n""#]);
    assert!(names.contains("feat-gamma"), "{names}");
    assert!(claim_held(&home));
    assert!(workspace.is_dir());
}

#[test]
fn finish_touches_nothing_before_it_holds_the_branchs_lock() {
    // Given: another command about this branch holds its lock
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let held = knives::store::BranchLock::acquire_beside(
        &home.path().join("state.json"),
        &knives::ids::UpstreamName::new("demo"),
        &knives::ids::BranchName::new("feat/gamma"),
    )
    .expect("hold the branch's lock");

    // When: a finish runs while that command holds it, and is waiting for it
    let mut finishing = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    )
    .env("KNIVES_OWNER", OWNER)
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .spawn()
    .expect("spawn finish");
    let waiting = lab::waits_for_a_lock(
        &mut finishing,
        &home.path().join("branch-locks/demo/feat-gamma.lock"),
    );

    // Then: it has taken nothing: no snapshot, no forget, no removal
    assert!(waiting, "the finish did not wait for the branch's lock");
    assert!(workspace.is_dir(), "the workspace went before the lock");
    assert!(claim_held(&home), "the claim went before the lock");
    let names = jj(&lab.work, &["workspace", "list", "-T", r#"name ++ "\n""#]);
    assert!(names.contains("feat-gamma"), "{names}");

    // When: the lock is free
    drop(held);
    let finished = finishing.wait_with_output().expect("wait for finish");

    // Then: the finish goes through
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(!workspace.exists());
}

#[test]
fn a_finish_waiting_for_its_branchs_lock_says_whom_it_waits_for_and_waits_as_the_ledger_does() {
    // Given: another command about this branch holds its lock, as a `start`
    // or `finish` of it holds it while it waits for the ledger's locks
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let _held = knives::store::BranchLock::acquire_beside(
        &home.path().join("state.json"),
        &knives::ids::UpstreamName::new("demo"),
        &knives::ids::BranchName::new("feat/gamma"),
    )
    .expect("hold the branch's lock");

    // When: a finish runs, with the ledger's wait bounded at two seconds
    let began = std::time::Instant::now();
    let refused = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    )
    .env("KNIVES_OWNER", OWNER)
    .env("KNIVES_LEDGER_LOCK_WAIT", "2")
    .output()
    .expect("run finish");
    let took = began.elapsed();

    // Then: it said whom it waited for, waited the ledger's wait, not a
    // claim lock's minute, and gave up naming the wait; it took nothing
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    assert!(
        took >= std::time::Duration::from_secs(2) && took < std::time::Duration::from_secs(40),
        "{took:?}\n{stderr}"
    );
    let lock = home.path().join("branch-locks/demo/feat-gamma.lock");
    let prefix = format!(
        "knives: another knives command (pid {}, `",
        std::process::id()
    );
    let suffix = format!("is holding {}; waiting up to 2s for it", lock.display());
    assert_eq!(
        stderr
            .lines()
            .filter(|line| line.starts_with(&prefix) && line.ends_with(&suffix))
            .count(),
        1,
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "is holding {}; waited 2s for it; try again in a moment",
            lock.display()
        )),
        "{stderr}"
    );
    assert!(workspace.is_dir(), "the workspace went without the lock");
    assert!(claim_held(&home), "the claim went without the lock");
}

#[test]
fn finish_reads_the_ledger_under_the_forks_lock() {
    // Given: a writer of the whole fork, as `knives ledger migrate` is while
    // it moves the fork's ledger, holds the fork's lock
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let held = knives::store::ForkLock::acquire_beside(
        &home.path().join("state.json"),
        &knives::ids::UpstreamName::new("demo"),
    )
    .expect("hold the fork's lock");

    // When: a finish runs while that writer holds it
    let mut finishing = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    )
    .env("KNIVES_OWNER", OWNER)
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .spawn()
    .expect("spawn finish");
    let waiting = lab::waits_for_a_lock(&mut finishing, &home.path().join("fork-locks/demo.lock"));

    // Then: it waits for the fork's lock to read the state file and the
    // ledger, and has touched nothing
    assert!(
        waiting,
        "the finish read the ledger without the fork's lock"
    );
    assert!(workspace.is_dir(), "the workspace went before the read");
    assert!(claim_held(&home), "the claim went before the read");

    // When: the lock is free
    drop(held);
    let finished = finishing.wait_with_output().expect("wait for finish");

    // Then: the finish goes through
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(!workspace.exists());
}

#[test]
fn finish_releases_the_claim_and_keeps_the_workspace_when_a_file_name_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt as _;
    // Given: a file whose name jj cannot snapshot
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let name = std::ffi::OsStr::from_bytes(b"draft-\xff.txt");
    std::fs::write(workspace.join(name), "draft\n").expect("write");

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);

    // Then: it exits incomplete and the claim comes back; the file and the
    // workspace are left exactly as they were
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("claim released"),
        "{}",
        shown(&refused)
    );
    assert!(!claim_recorded(&home), "{}", shown(&refused));
    let entries = ledger_entries(&home);
    assert_eq!(
        entries
            .last()
            .and_then(|entry| entry.claim_change.as_deref()),
        Some("released"),
        "was: {entries:?}"
    );
    assert!(workspace.join(name).is_file());
    let names = jj(&lab.work, &["workspace", "list", "-T", r#"name ++ "\n""#]);
    assert!(names.contains("feat-gamma"), "{names}");
}

#[test]
fn finish_does_not_forget_a_workspace_whose_state_cannot_be_read() {
    // Given: the workspace's working-copy state is corrupt
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    std::fs::write(
        workspace.join(".jj/working_copy/checkout"),
        b"\xff\xfe garbage",
    )
    .expect("corrupt the working-copy state");

    // When: the branch is finished
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses; the workspace stays registered and the claim held
    assert_eq!(refused.status.code(), Some(3), "{}", shown(&refused));
    let names = jj(&lab.work, &["workspace", "list", "-T", r#"name ++ "\n""#]);
    assert!(names.contains("feat-gamma"), "{names}");
    assert!(claim_held(&home));
}

#[test]
fn a_stranger_gets_the_claim_refusal_when_the_workspace_state_cannot_be_read() {
    // Given: a claim held by one session, and a workspace whose working-copy
    // state is corrupt. The workspace refusal used to come first, which hid the
    // claim question: a stranger learnt the directory was unreadable and never
    // that the branch was not theirs to hand back.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    std::fs::write(
        workspace.join(".jj/working_copy/checkout"),
        b"\xff\xfe garbage",
    )
    .expect("corrupt the working-copy state");

    // When: another session finishes the branch
    let refused = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    )
    .env("KNIVES_OWNER", "someone-else")
    .output()
    .expect("finish as another session");

    // Then: the refusal is the claim's, not the workspace's
    assert_eq!(refused.status.code(), Some(2), "{}", shown(&refused));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!("is claimed by {OWNER}")),
        "{}",
        shown(&refused)
    );
    assert!(
        !stderr.contains("working-copy state could not be read"),
        "{}",
        shown(&refused)
    );
    assert!(claim_held(&home), "{}", shown(&refused));
    assert!(workspace.is_dir());
}

#[test]
fn the_kept_commit_is_named_even_when_removal_fails() {
    use std::os::unix::fs::PermissionsExt as _;
    // Given: an edit, and a directory removal cannot get through
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    std::fs::write(workspace.join("notes.txt"), "draft\n").expect("write the edit");
    let stuck = workspace.join("stuck");
    std::fs::create_dir(&stuck).expect("create");
    std::fs::write(stuck.join("inside.txt"), "x\n").expect("write");
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o555)).expect("chmod");

    // When: the branch is finished
    let finished = finish(&lab, &home, &[]);
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    // Then: whatever the removal did, the output names the commit that keeps
    // the edit; the directory is still there, so the finish is not done and
    // keeps the claim and the registration
    assert!(
        String::from_utf8_lossy(&finished.stdout).contains("its working copy is kept as change "),
        "{}",
        shown(&finished)
    );
    assert_eq!(finished.status.code(), Some(3), "{}", shown(&finished));
    assert!(
        String::from_utf8_lossy(&finished.stdout).contains("claim kept;"),
        "{}",
        shown(&finished)
    );
    assert!(
        claim_held(&home),
        "the claim was released: {}",
        shown(&finished)
    );
    assert!(workspace_names(&lab.work).contains("feat-gamma"));
}

#[test]
fn finish_refuses_a_claim_taken_in_another_place() {
    // Given: the claim was taken in another agent box (its place recorded).
    // The place is the text of whatever session took the claim, so the
    // refusal must print it escaped.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let path = home.path().join("state.json");
    let mut state: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read state"))
            .expect("parse state");
    assert!(
        state["claims"]["demo/feat/gamma"]["place"].is_string(),
        "start recorded no place: {state}"
    );
    state["claims"]["demo/feat/gamma"]["place"] =
        Value::String("other-box \u{1b}]0;held\u{7} pid:[1]".to_owned());
    std::fs::write(&path, state.to_string()).expect("write state");

    // When: the same session finishes from here
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses, names the other place with every control character
    // of it as U+FFFD, and keeps the claim and the workspace
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(2), "{}", shown(&refused));
    assert!(
        stderr.contains("other-box \u{fffd}]0;held\u{fffd} pid:[1]"),
        "{}",
        shown(&refused)
    );
    assert!(
        !stderr.contains('\u{1b}'),
        "an escape character reached the terminal: {stderr:?}"
    );
    assert!(claim_held(&home));
    assert!(workspace.is_dir());

    // When: it forces, then the finish goes through
    let forced = finish(&lab, &home, &["--force", "--why", "the box is gone"]);
    assert!(forced.status.success(), "{}", shown(&forced));
    assert!(!workspace.exists());
}

#[test]
fn finish_releases_its_own_claim_taken_on_this_host_in_a_boot_that_has_ended() {
    // Given: the claim was taken on this host, in a PID namespace this finish
    // does not run in, during a boot of this host that has ended: a pod made
    // again after a restart, or a box after its host booted again. Every
    // process of that boot, and every namespace it held, ended with it.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let place = another_place_on_this_host();
    let ended = ended_boot();
    claim_taken_in(&home, &place, Some(&ended));

    // When: the same session finishes from here, with no `--force`
    let finished = finish(&lab, &home, &[]);

    // Then: it releases the claim and removes the workspace, and the entry it
    // writes says why no force was needed
    assert!(finished.status.success(), "{}", shown(&finished));
    assert!(!claim_recorded(&home), "{}", shown(&finished));
    assert!(!workspace.exists(), "{}", shown(&finished));
    let entries = ledger_entries(&home);
    let released = entries.last().expect("the finish wrote an entry");
    assert_eq!(
        released.claim_change(),
        Some(knives::ledger::ClaimChange::Released),
        "{released:?}"
    );
    assert_eq!(
        released.text,
        format!(
            "claim released; it was taken in {place} during boot {ended}, which has ended: \
             this host now runs boot {}",
            this_boot()
        )
    );
}

#[test]
fn a_resume_after_the_boot_its_claim_was_taken_in_ended_moves_the_claim_here() {
    // Given: the claim was taken on this host in a boot that has ended, and
    // its workspace is still there
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    start(&lab, &home);
    let place = another_place_on_this_host();
    claim_taken_in(&home, &place, Some(&ended_boot()));

    // When: the same session starts the branch again, resuming the workspace
    start(&lab, &home);

    // Then: the claim records this boot and a place other than the one that
    // ended, so a finish of the same holder from another place of this boot
    // is refused rather than released for the boot that ended
    let claim = claim_state(&home);
    assert_eq!(claim["boot"], Value::String(this_boot()), "{claim:?}");
    assert_eq!(
        claim["place"],
        Value::String(knives::liveness::this_place()),
        "{claim:?}"
    );
    assert!(claim_held(&home));
}

#[test]
fn a_resume_from_inside_the_workspace_after_the_boot_its_claim_was_taken_in_ended_moves_the_claim_here()
 {
    // Given: the claim was taken on this host in a boot that has ended, and
    // another session stands in its workspace
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    claim_taken_in(&home, &another_place_on_this_host(), Some(&ended_boot()));

    // When: that session starts the branch, resuming it by possession
    let resumed = lab::knives_command(
        &workspace,
        home.path(),
        lab.temp_path(),
        &["--text", "start", "feat/gamma", "--repo", "demo"],
    )
    .env("KNIVES_OWNER", "ses_other")
    .output()
    .expect("start");
    assert!(
        String::from_utf8_lossy(&resumed.stdout).contains("resumed via workspace possession"),
        "{}",
        shown(&resumed)
    );

    // Then: the claim, still its holder's, records this place and boot, so
    // its holder's finish from another place of this boot is refused while
    // this session works in the workspace
    let claim = claim_state(&home);
    assert_eq!(claim["boot"], Value::String(this_boot()), "{claim:?}");
    assert_eq!(
        claim["place"],
        Value::String(knives::liveness::this_place()),
        "{claim:?}"
    );
    assert!(claim_held(&home));
}

#[test]
fn a_resume_that_finds_no_workspace_leaves_the_claim_in_the_boot_that_ended() {
    // Given: the claim was taken on this host in a boot that has ended, and
    // its workspace is gone
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let place = another_place_on_this_host();
    claim_taken_in(&home, &place, Some(&ended_boot()));
    std::fs::remove_dir_all(&workspace).expect("remove the workspace");

    // When: its holder starts the branch again, without `--force`
    let resumed = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "start", "feat/gamma", "--repo", "demo"],
    )
    .env("KNIVES_OWNER", OWNER)
    .output()
    .expect("start");
    assert!(
        String::from_utf8_lossy(&resumed.stdout).contains("workspace missing at"),
        "{}",
        shown(&resumed)
    );

    // Then: no work was resumed here, so the claim stays in the place and
    // boot it was taken in
    let claim = claim_state(&home);
    assert_eq!(claim["boot"], Value::String(ended_boot()), "{claim:?}");
    assert_eq!(claim["place"], Value::String(place), "{claim:?}");
}

#[test]
fn a_resume_that_finds_a_file_where_the_workspace_was_leaves_the_claim_in_the_boot_that_ended() {
    // Given: the claim was taken on this host in a boot that has ended, and
    // a regular file stands where its workspace was
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let place = another_place_on_this_host();
    claim_taken_in(&home, &place, Some(&ended_boot()));
    std::fs::remove_dir_all(&workspace).expect("remove the workspace");
    std::fs::write(&workspace, "not a workspace\n").expect("write a file in its place");

    // When: its holder starts the branch again, without `--force`
    let resumed = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "start", "feat/gamma", "--repo", "demo"],
    )
    .env("KNIVES_OWNER", OWNER)
    .output()
    .expect("start");

    // Then: no workspace directory was resumed here, so the claim stays in
    // the place and boot it was taken in
    let claim = claim_state(&home);
    assert_eq!(
        claim["boot"],
        Value::String(ended_boot()),
        "{claim:?} {}",
        shown(&resumed)
    );
    assert_eq!(claim["place"], Value::String(place), "{claim:?}");
}

#[test]
fn finish_refuses_its_own_claim_taken_in_another_namespace_of_this_boot() {
    // Given: the claim was taken on this host, during this boot, in a PID
    // namespace this finish does not run in: an agent box, whose processes
    // this one cannot see, and which may still work in the workspace.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let place = another_place_on_this_host();
    claim_taken_in(&home, &place, Some(&this_boot()));

    // When: the same session finishes from here
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses, names the place, and keeps the claim and the workspace
    assert_eq!(refused.status.code(), Some(2), "{}", shown(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains(&format!("in {place}; this finish runs in ")),
        "{}",
        shown(&refused)
    );
    assert!(claim_held(&home));
    assert!(workspace.is_dir());
}

#[test]
fn finish_refuses_its_own_claim_taken_elsewhere_on_this_host_that_records_no_boot() {
    // Given: the claim was taken on this host in another PID namespace by a
    // knives that recorded no boot, so nothing says that its boot has ended
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    let place = another_place_on_this_host();
    claim_taken_in(&home, &place, None);

    // When: the same session finishes from here
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses as for any other place, and keeps the claim and the
    // workspace
    assert_eq!(refused.status.code(), Some(2), "{}", shown(&refused));
    assert!(claim_held(&home));
    assert!(workspace.is_dir());
}

#[test]
fn finish_refuses_its_own_claim_taken_on_another_host_whatever_its_boot() {
    // Given: the claim was taken on another host, during a boot this kernel
    // does not run. Another host runs boots of its own, so a boot other than
    // this one's says nothing about whether its processes still run.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start(&lab, &home);
    claim_taken_in(&home, "other-host pid:[4026532999]", Some(&ended_boot()));

    // When: the same session finishes from here
    let refused = finish(&lab, &home, &[]);

    // Then: it refuses, and keeps the claim and the workspace
    assert_eq!(refused.status.code(), Some(2), "{}", shown(&refused));
    assert!(claim_held(&home));
    assert!(workspace.is_dir());
}
