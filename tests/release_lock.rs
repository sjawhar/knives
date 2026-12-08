//! Release writes and the fork's lock: a release write asks the network
//! first (the pull of the ledger and the consumers' pins, the forge a bare
//! `rebase` asks, the fetch an `adopt` makes) and takes its fork's lock only
//! then, reading what it decides from again under it; so another writer of
//! the fork does not wait on that network. A reap keeps a release whose
//! `start` or `finish` runs now, as it keeps one a claim holds. A write that
//! cannot take the fork's lock again after its push fails with that error.
//!
//! The held command is held at one network call, by a program first on its
//! `PATH` or by the publish remote's pre-receive hook, until a gate file
//! exists ([`lab::Holding`]); each test reads that the other writer ended
//! while the held one was still held, not how long either took. Had the
//! other writer waited for the held one's lock, it would have given up after
//! a minute and exited 3, while the gate still held.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

#[path = "common/forge_shim.rs"]
mod forge_shim;

use std::path::PathBuf;
use std::process::Output;

use knives::jj::Repo;
use lab::{
    ConsumerForge, Holding, Lab, ReleaseOutput, commit_at, home_after_first_cut, release_command,
    release_parents, release_test_home, text,
};

/// The release the lab's first cut names.
const RELEASE: &str = "release/2026-08-04";

/// The fork's lock in the config home `home`.
fn fork_lock(home: &tempfile::TempDir) -> PathBuf {
    home.path().join("fork-locks/demo.lock")
}

/// Every local bookmark of the work checkout, with its commit.
fn local_bookmarks(lab: &Lab) -> Vec<(knives::ids::BookmarkRef, knives::ids::CommitId)> {
    Repo::open(lab.work_path())
        .expect("open the work checkout")
        .bookmark_tips()
        .expect("read the bookmarks")
        .into_iter()
        .filter(|(reference, _)| matches!(reference, knives::ids::BookmarkRef::Local(_)))
        .collect()
}

/// `knives track <branch> --pr 5` on the lab fork, to its end: a writer that
/// holds the fork's lock while it reads and writes.
fn track(lab: &Lab, home: &tempfile::TempDir, branch: &str) -> Output {
    lab::knives(
        lab,
        home,
        &["--text", "track", branch, "--pr", "5", "--repo", "demo"],
    )
}

/// What a writer of the fork did while the held command waited at its gate,
/// and what the held command then did once the gate opened.
struct Witnessed {
    other: Output,
    still_held: bool,
    fork_lock_free: bool,
    held: Output,
}

/// Hold `command` at `holding`'s gate, run `other` to its end, then open it.
fn witness(
    holding: &Holding,
    command: &mut std::process::Command,
    home: &tempfile::TempDir,
    other: impl FnOnce() -> Output,
) -> Witnessed {
    let mut held = holding
        .hold(command)
        .unwrap_or_else(|output| panic!("the command never reached its gate: {}", text(&output)));
    let other = other();
    let still_held = held.try_wait().expect("poll the held command").is_none();
    let fork_lock_free = lab::lock_is_free(&fork_lock(home));
    let held = holding.release(held);
    Witnessed {
        other,
        still_held,
        fork_lock_free,
        held,
    }
}

impl Witnessed {
    /// The other writer ended while the held command was held, which held
    /// no lock of the fork's.
    fn assert_no_wait(&self) {
        assert!(
            self.other.status.success(),
            "the other writer: {}",
            text(&self.other)
        );
        assert!(
            self.still_held,
            "the held command was not held: {}",
            text(&self.held)
        );
        assert!(
            self.fork_lock_free,
            "the held command held the fork's lock while it asked the network"
        );
    }
}

#[test]
fn an_include_held_on_the_forge_keeps_no_release_write_waiting_and_keeps_what_it_wrote() {
    // Given: a cut of alpha and beta, two branches to include, a consumer
    // the registry names, and an include of gamma held at its question to
    // the forge about that consumer.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.branch("feat/delta", "delta.txt", "delta\n");
    lab::register_consumer(home.path());
    let forge = ConsumerForge::answering();
    let holding = Holding::new(&forge.gh(), "*\" graphql \"*");
    let release = |args: &[&str]| {
        let mut command = release_command(&lab, &home, ReleaseOutput::Text, args);
        command
            .env("PATH", holding.path())
            .env("XDG_CACHE_HOME", forge.cache());
        command
    };

    // When: delta is included, to its end, while gamma's include is held.
    let seen = witness(
        &holding,
        &mut release(&["include", "feat/gamma"]),
        &home,
        || {
            release(&["include", "feat/delta"])
                .output()
                .expect("run the other include")
        },
    );

    // Then: delta went in while gamma's include was held; gamma's include,
    // which read the release under the fork's lock once the forge answered,
    // kept delta.
    seen.assert_no_wait();
    assert!(seen.held.status.success(), "{}", text(&seen.held));
    let parents = release_parents(&lab, RELEASE);
    for branch in ["feat/gamma", "feat/delta"] {
        assert!(
            parents.contains(&commit_at(&lab, branch)),
            "{branch} is not a parent of the release: {parents:?}"
        );
    }
}

#[test]
fn a_bare_rebase_held_on_the_forge_keeps_no_writer_of_its_fork_waiting() {
    // Given: a cut, and a bare rebase held at its first question to the
    // forge, which pull requests merged.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let shim = tempfile::tempdir().expect("forge directory");
    forge_shim::install_snapshot_gh(shim.path(), "[]", &[]);
    let holding = Holding::new(&shim.path().join("gh"), "*");
    let mut rebase = release_command(&lab, &home, ReleaseOutput::Text, &["rebase"]);
    rebase.env("XDG_CACHE_HOME", shim.path().join("cache"));

    // When: a statement about a branch of the fork is written, to its end.
    let seen = witness(&holding, &mut rebase, &home, || {
        track(&lab, &home, "feat/alpha")
    });

    // Then: it was written while the rebase was held; the rebase then found
    // nothing merged, as the forge said.
    seen.assert_no_wait();
    assert_eq!(seen.held.status.code(), Some(3), "{}", text(&seen.held));
    assert!(
        text(&seen.held).contains("no pull request has merged"),
        "{}",
        text(&seen.held)
    );
}

#[test]
fn an_adopt_held_at_its_fetch_keeps_no_writer_of_its_fork_waiting() {
    // Given: a cut held here only on the publish remote, and its adopt held
    // at the fetch that brings the remote's ref.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let cut = commit_at(&lab, RELEASE);
    lab.push_branch(RELEASE);
    lab.jj_work(["bookmark", "forget", RELEASE]);
    let holding = Holding::git("*\" fetch \"*");
    let mut adopt = release_command(&lab, &home, ReleaseOutput::Text, &["adopt", RELEASE]);

    // When: a statement about a branch of the fork is written, to its end.
    let seen = witness(&holding, &mut adopt, &home, || {
        track(&lab, &home, "feat/alpha")
    });

    // Then: it was written while the adopt was held; the adopt then read the
    // publish remote's commit, which is the cut's own write.
    seen.assert_no_wait();
    assert!(seen.held.status.success(), "{}", text(&seen.held));
    assert_eq!(commit_at(&lab, &format!("{RELEASE}@origin")), cut);
}

#[test]
fn an_adopt_whose_release_lost_its_bookmark_while_it_asked_the_network_adopts_nothing() {
    // Given: a cut pushed to the publish remote, a consumer the registry
    // names, and an adopt of the cut held at its question to the forge about
    // that consumer: it read a local bookmark, so it fetched nothing.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.push_branch(RELEASE);
    lab::register_consumer(home.path());
    let forge = ConsumerForge::answering();
    let holding = Holding::new(&forge.gh(), "*\" graphql \"*");
    let mut adopt = release_command(&lab, &home, ReleaseOutput::Text, &["adopt", RELEASE]);
    adopt.env("XDG_CACHE_HOME", forge.cache());
    let mut held = holding
        .hold(&mut adopt)
        .unwrap_or_else(|output| panic!("the adopt never reached its gate: {}", text(&output)));

    // When: the cut's local bookmark goes meanwhile, leaving the publish
    // remote's, and the adopt goes on.
    lab.jj_work(["bookmark", "forget", RELEASE]);
    lab.fetch_work();
    let still_held = held.try_wait().expect("poll the adopt").is_none();
    let output = holding.release(held);

    // Then: it adopts nothing from a ref no fetch of its own brought, and
    // says to run it again.
    assert!(still_held, "the adopt was not held: {}", text(&output));
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        text(&output).contains("this adopt fetched nothing before it took the fork's lock"),
        "{}",
        text(&output)
    );
}

#[test]
fn a_reap_keeps_a_release_whose_start_runs_and_its_cut_waits_for_none() {
    // Given: a cut, and a start of it held at its fetch: it holds the
    // release's lock, and has taken no claim yet.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = lab::knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(first.status.success(), "{}", text(&first));
    let holding = Holding::git("*\" fetch \"*");
    let mut start = lab::start_command(&lab, &home, RELEASE);
    let mut held = holding
        .hold(&mut start)
        .unwrap_or_else(|output| panic!("the start never reached its gate: {}", text(&output)));

    // When: the next release is cut, whose reap retires the first, and then
    // a reap runs by hand, both while the start is held.
    let next = lab::knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    let reap = lab::knives_release(&lab, &home, &["reap"]);
    let kept = Repo::open(&lab.work)
        .expect("open the work checkout")
        .local_bookmark_tip(RELEASE)
        .is_some();
    let still_held = held.try_wait().expect("poll the start").is_none();
    let started = holding.release(held);

    // Then: the cut went ahead, and neither reap retired the release whose
    // start was running; the start then took its claim.
    assert!(
        text(&next).contains("cut release/2026-08-05 as "),
        "{}",
        text(&next)
    );
    for output in [&next, &reap] {
        assert!(
            text(output).contains(&format!(
                "kept {RELEASE}: a `knives start` or `finish` of it runs now"
            )),
            "{}",
            text(output)
        );
    }
    assert!(kept, "a reap forgot {RELEASE} while its start ran");
    assert!(still_held, "the start was not held: {}", text(&started));
    assert!(started.status.success(), "{}", text(&started));
}

#[test]
fn an_include_whose_push_is_held_keeps_no_writer_of_its_fork_waiting_and_records_after_it() {
    // Given: a release, gamma to include, and a publication held at origin.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let holding = Holding::push(&lab.temp_origin());
    let mut command = release_command(&lab, &home, ReleaseOutput::Text, &["include", "feat/gamma"]);

    // When: another writer finishes while the publication is held.
    let seen = witness(&holding, &mut command, &home, || {
        track(&lab, &home, "feat/alpha")
    });

    // Then: no writer waited for the push, and the edit follows its statement.
    seen.assert_no_wait();
    assert!(seen.held.status.success(), "{}", text(&seen.held));
    assert!(release_parents(&lab, RELEASE).contains(&commit_at(&lab, "feat/gamma")));
    let entries = lab::ledger_entries(&home);
    let statement = entries
        .iter()
        .rposition(|entry| entry.statement.is_some())
        .expect("track stated the pull");
    let edit = entries
        .iter()
        .rposition(|entry| entry.text.starts_with(&format!("edited {RELEASE} as ")))
        .expect("include recorded the edit");
    assert!(edit > statement, "{entries:?}");
    let written = commit_at(&lab, RELEASE);
    let reference = format!("refs/knives/edits/{written}");
    assert_eq!(
        lab::git_output(&lab.temp_origin(), ["rev-parse", "--verify", &reference]),
        written.as_str()
    );
    assert!(!text(&seen.held).contains("the fork changed"));
}

#[test]
fn an_include_that_cannot_take_the_forks_lock_again_after_its_push_fails_with_that_error() {
    // Given: a release, gamma to include, and a publish remote whose hook,
    // as it takes the include's write, takes every permission away from the
    // fork's lock file, which the include's first pass took and let go: the
    // include's next open of it then fails at once, an error that no change
    // of the fork explains.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let lock = fork_lock(&home);
    let permissions = std::fs::metadata(&lock)
        .expect("the first cut made the fork's lock file")
        .permissions();
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &format!("  chmod 000 '{}'", lock.display()),
    );
    let bookmarks = local_bookmarks(&lab);
    let events = lab::ledger_entries(&home);

    // When: gamma is included; then the lock file's permissions are put back.
    let output = release_command(&lab, &home, ReleaseOutput::Text, &["include", "feat/gamma"])
        .output()
        .expect("run knives release include");
    let closed = std::fs::File::open(&lock).is_err();
    std::fs::set_permissions(&lock, permissions).expect("restore the lock file's permissions");

    // Then: it fails with that error, told on stderr with its chain as knives
    // tells every error and exits with it (3), never as a changed fork that
    // the same command can run again. First it names the write it pushed,
    // whose recorded status no locked read checked, and says it moved no
    // bookmark and appended no event: every bookmark and event is as it was,
    // and the pushed write is no visible commit.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        closed,
        "fixture: this user opens the lock file the hook closed: {stdout}\n{stderr}"
    );
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    let failure = stderr
        .lines()
        .find(|line| line.starts_with("knives: "))
        .unwrap_or_else(|| panic!("no error line: {stdout}\n{stderr}"));
    assert!(
        failure.contains("demo: include could not take the fork's lock again after the push: ")
            && failure.contains("fork-locks/demo.lock"),
        "{stderr}"
    );
    let reference = lab::git_output(
        &lab.temp_origin(),
        ["for-each-ref", "--format=%(refname)", "refs/knives/edits/"],
    );
    let written = knives::ids::CommitId::new(
        reference
            .strip_prefix("refs/knives/edits/")
            .unwrap_or_else(|| panic!("origin holds no pushed edit: {stdout}\n{stderr}")),
    );
    assert!(
        stdout.contains(&format!(
            "demo: include wrote nothing: it stopped on an error after {} was pushed to origin \
             as {reference}; this command moved no bookmark and appended no event, and origin \
             keeps {reference}; whether an event records this write could not be checked under \
             the fork's lock",
            written.short()
        )),
        "{stdout}"
    );
    for refusal in ["the fork changed", "the same command can run again"] {
        assert!(
            !stdout.contains(refusal) && !stderr.contains(refusal),
            "{refusal}\n{stdout}\n{stderr}"
        );
    }
    assert_eq!(local_bookmarks(&lab), bookmarks, "{stdout}");
    assert_eq!(lab::ledger_entries(&home), events, "{stdout}");
    assert!(!lab::is_visible(&lab, &written), "{stdout}");
}

#[test]
fn a_cut_whose_fork_lock_cannot_be_opened_names_the_lock_file_and_its_cause_once() {
    use std::os::unix::fs::PermissionsExt as _;
    // Given: the fork's lock file, which this user may neither read nor
    // write, so the cut cannot open it when it takes the fork's lock.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let lock = fork_lock(&home);
    std::fs::create_dir_all(lock.parent().expect("a lock file has a directory"))
        .expect("create the directory of the fork locks");
    std::fs::write(&lock, "").expect("create the fork's lock file");
    std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o000))
        .expect("take away the lock file's permissions");
    if std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
        .is_ok()
    {
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o644))
            .expect("restore the lock file's permissions");
        panic!(
            "{} still opens with no permission, as it does for root, so the cut cannot fail \
             to open it",
            lock.display()
        );
    }

    // When: the release is cut.
    let output = lab::knives_release(&lab, &home, &["cut", RELEASE]);
    std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o644))
        .expect("restore the lock file's permissions");

    // Then: its error line names the lock file and says why once.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr
        .lines()
        .find(|line| line.starts_with("knives: "))
        .unwrap_or_else(|| panic!("no `knives: ` error line: {}", text(&output)));
    assert!(
        line.contains(&lock.display().to_string()),
        "the error line does not name the lock file {}: {line}",
        lock.display()
    );
    assert_eq!(
        line.matches("Permission denied").count(),
        1,
        "the error line does not say its cause exactly once: {line}"
    );
}
