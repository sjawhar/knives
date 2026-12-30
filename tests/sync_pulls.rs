//! `knives sync`: what the forge says about pull requests, recorded once per move.
//!
//! Fails closed when the facts batch fails; a listed state wins and a vanished
//! number is answered by the batch; each advance and the eventual merge is one
//! ledger event, never repeated across runs.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;
#[path = "common/pulls.rs"]
mod pulls;

use knives::commands::sync;
use knives::config::RepoEntry;
use knives::forge::PullRequest;
use knives::ids::BranchName;
use knives::store::Store;
use lab::lab_entry;
use pulls::pull_request_with_head;
use std::collections::BTreeMap;

// Git fetches into Jujutsu's bookmark namespace. The colocated Git
// tracking ref is exported only after Jujutsu imports the fetched ref.
const UPSTREAM_FETCH_REF: &str = "refs/jj/remote-bookmarks/upstream/main";

#[test]
fn sync_reports_the_local_lock_on_a_fetch_ref_that_cannot_advance() {
    let lab = lab::Lab::new();
    let (home, _consumer) = lab::release_test_home(&lab);
    let reference = UPSTREAM_FETCH_REF;
    let before = lab::git_output(&lab.work, ["rev-parse", "--verify", reference]);
    lab.advance_upstream_unfetched("new upstream commit\n");
    let upstream = lab::git_output(&lab.upstream, ["rev-parse", "--verify", "refs/heads/main"]);
    assert_ne!(before, upstream, "the upstream ref did not advance");
    let lock = lab.work.join(".git").join(format!("{reference}.lock"));
    std::fs::create_dir_all(lock.parent().expect("ref directory")).expect("create ref directory");
    let held = b"held by the test\n".as_slice();
    std::fs::write(&lock, held).expect("plant the remote-tracking ref lock");
    let sync = || lab::knives(&lab, &home, &["--text", "sync", "--no-github", "demo"]);

    let failed = sync();
    let diagnostic = format!(
        "{}\n{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert_eq!(failed.status.code(), Some(3), "{diagnostic}");
    assert!(
        diagnostic.contains("Failed to update refs:"),
        "{diagnostic}"
    );
    assert!(diagnostic.contains(reference), "{diagnostic}");
    assert!(diagnostic.contains("fetch was retried"), "{diagnostic}");
    assert_eq!(std::fs::read(&lock).expect("local lock untouched"), held);
    assert_eq!(
        lab::git_output(&lab.work, ["rev-parse", "--verify", reference]),
        before
    );

    std::fs::remove_file(&lock).expect("remove the test's lock");
    let recovered = sync();
    assert!(
        recovered.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&recovered.stdout),
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_eq!(
        lab::git_output(&lab.work, ["rev-parse", "--verify", reference]),
        upstream
    );
    let lock = lock.to_str().expect("UTF-8 lock path");
    assert!(
        diagnostic.lines().any(|line| {
            line.contains(lock) && line.contains("only if no Git or Jujutsu process uses")
        }),
        "{diagnostic}"
    );
}

#[test]
fn sync_reports_the_packed_lock_that_blocks_native_import_after_git_fetch_succeeds() {
    let lab = lab::Lab::new();
    let (home, _consumer) = lab::release_test_home(&lab);
    let reference = UPSTREAM_FETCH_REF;
    let before = lab::git_output(&lab.work, ["rev-parse", "--verify", reference]);
    lab.advance_upstream_unfetched("new upstream commit to import\n");
    let upstream = lab::git_output(&lab.upstream, ["rev-parse", "--verify", "refs/heads/main"]);
    assert_ne!(before, upstream, "the upstream ref did not advance");
    let keep = format!("refs/jj/keep/{upstream}");
    let kept = || lab::git_output(&lab.work, ["for-each-ref", "--format=%(objectname)", &keep]);
    assert_eq!(kept(), "", "the new commit was already imported");
    lab::git_output(&lab.work, ["pack-refs", "--all"]);
    let lock = lab.work.join(".git/packed-refs.lock");
    let held = b"held by the test\n".as_slice();
    std::fs::write(&lock, held).expect("plant the packed-refs lock");
    let sync = || lab::knives(&lab, &home, &["--text", "sync", "--no-github", "demo"]);

    let failed = sync();
    let diagnostic = format!(
        "{}\n{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert_eq!(
        lab::git_output(&lab.work, ["rev-parse", "--verify", reference]),
        upstream,
        "Git must have advanced its fetch destination before Jujutsu tried to import: {diagnostic}"
    );
    assert_eq!(failed.status.code(), Some(3), "{diagnostic}");
    assert!(
        diagnostic.contains("Could not lock packed refs"),
        "{diagnostic}"
    );
    assert_eq!(kept(), "", "Jujutsu did not write the keep ref");
    assert_eq!(std::fs::read(&lock).expect("packed lock untouched"), held);

    std::fs::remove_file(&lock).expect("remove the test's lock");
    let recovered = sync();
    assert!(
        recovered.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&recovered.stdout),
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_eq!(kept(), upstream);
    let lock = lock.to_str().expect("UTF-8 lock path");
    assert!(
        diagnostic.lines().any(|line| {
            line.contains(lock) && line.contains("only if no Git or Jujutsu process uses")
        }),
        "{diagnostic}"
    );
}

#[test]
fn sync_fails_closed_when_the_facts_batch_fails() {
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let name = knives::ids::UpstreamName::new("demo");
    let entry = lab_entry(&lab);
    let fork = lab::lab_fork(&lab, "demo", &entry);
    let forge = knives::forge::fake::FakeForge {
        pull_requests: BTreeMap::from([(
            BranchName::new("feat/alpha"),
            pull_request_with_head(42, "OPEN", "feat/alpha", "head-42"),
        )]),
        fail_facts: true,
        ..knives::forge::fake::FakeForge::default()
    };
    let state = tempfile::tempdir().expect("state directory");
    let mut store = Store::open(
        state.path().join("state.json"),
        &knives::config::FormerNames::new(),
        &[&name],
    )
    .expect("store");
    let scribe = knives::ledger::Scribe::new(
        knives::ledger::Ledger::at(state.path().join("ledger")),
        name,
        lab.work,
        "a-test".to_owned(),
    );

    let report = sync::sync_repo(sync::SyncInput {
        fork: &fork,
        store: &mut store,
        forge: Some(&forge),
        scribe: &scribe,
        cache: None,
    })
    .expect("sync report");

    assert!(report.rows.is_empty(), "was: {report:?}");
    assert!(
        report
            .problems
            .iter()
            .any(|problem| problem.contains("pull request state unavailable")),
        "was: {report:?}"
    );
    assert_eq!(sync::exit_for(&report), knives::cli::Exit::Incomplete);
}

#[test]
fn a_listed_state_wins_and_a_vanished_number_is_answered_by_the_batch() {
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.publish_pull("feat/alpha", 42);
    lab.publish_pull("feat/alpha", 43);
    let name = knives::ids::UpstreamName::new("demo");
    let entry = lab_entry(&lab);
    let fork = lab::lab_fork(&lab, "demo", &entry);
    let forge = knives::forge::fake::FakeForge {
        pull_requests: BTreeMap::from([(
            BranchName::new("feat/alpha"),
            pull_request_with_head(42, "OPEN", "feat/alpha", "head-42"),
        )]),
        vanished_states: BTreeMap::from([(42, "MERGED".to_owned()), (43, "MERGED".to_owned())]),
        ..knives::forge::fake::FakeForge::default()
    };
    let state = tempfile::tempdir().expect("state directory");
    let mut store = Store::open(
        state.path().join("state.json"),
        &knives::config::FormerNames::new(),
        &[&name],
    )
    .expect("store");
    store.record_pull_head(&name, 43, "previous");
    let scribe = knives::ledger::Scribe::new(
        knives::ledger::Ledger::at(state.path().join("ledger")),
        name,
        lab.work,
        "a-test".to_owned(),
    );

    let report = sync::sync_repo(sync::SyncInput {
        fork: &fork,
        store: &mut store,
        forge: Some(&forge),
        scribe: &scribe,
        cache: None,
    })
    .expect("sync report");

    assert_eq!(
        report
            .rows
            .iter()
            .find(|row| row.number == 42)
            .map(|row| row.state),
        Some(sync::PullState::New),
        "the listed OPEN state was overwritten: {report:?}"
    );
    assert_eq!(
        report
            .rows
            .iter()
            .find(|row| row.number == 43)
            .map(|row| row.state),
        Some(sync::PullState::Merged),
        "the vanished pull did not arrive in the one batch: {report:?}"
    );
    assert!(report.problems.is_empty(), "was: {report:?}");
}

#[test]
fn sync_records_one_event_for_each_pull_request_that_moved() {
    // Given: three tracked pull requests that moved and one that did not.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let name = knives::ids::UpstreamName::new("demo");
    let entry = RepoEntry::new(
        lab.upstream.display().to_string(),
        lab.work.display().to_string(),
    );
    let fork = lab::lab_fork(&lab, "demo", &entry);
    let mut pull_requests = BTreeMap::new();
    for (number, branch, state) in [
        (10, "feat/merged", "MERGED"),
        (11, "feat/closed", "CLOSED"),
        (12, "feat/moved", "OPEN"),
        (13, "feat/still", "OPEN"),
    ] {
        let _ = pull_requests.insert(
            BranchName::new(branch),
            PullRequest {
                head_ref_oid: format!("head-{number}"),
                updated_at: "2026-08-15T00:00:00Z".to_owned(),
                ..pulls::pull_request(number, state, branch)
            },
        );
    }
    let forge = knives::forge::fake::FakeForge {
        pull_requests,
        ..knives::forge::fake::FakeForge::default()
    };
    let state = tempfile::tempdir().expect("state directory");
    let mut store = Store::open(
        state.path().join("state.json"),
        &knives::config::FormerNames::new(),
        &[&name],
    )
    .expect("open store");
    // Every one of them was seen before: a first sighting is recorded silently,
    // whatever the forge already did to it, so only prior sightings can move.
    store.record_pull_head(&name, 10, "head-10");
    store.record_pull_head(&name, 11, "head-11");
    store.record_pull_head(&name, 12, "older");
    store.record_pull_head(&name, 13, "head-13");
    let ledger = knives::ledger::Ledger::at(state.path().join("demo"));
    let scribe = knives::ledger::Scribe::new(
        ledger.clone(),
        name.clone(),
        lab.work,
        "ses_fff688".to_owned(),
    );

    // When: sync classifies them.
    let report = sync::sync_repo(sync::SyncInput {
        fork: &fork,
        store: &mut store,
        forge: Some(&forge),
        scribe: &scribe,
        cache: None,
    })
    .expect("sync report");
    assert_eq!(report.rows.len(), 4, "was: {report:?}");

    // Then: exactly the moved pulls are events, each under the tracked branch.
    let entries = ledger.read().expect("read ledger").entries;
    let recorded: Vec<(Option<&str>, &str)> = entries
        .iter()
        .map(|entry| (entry.subject.as_deref(), entry.text.as_str()))
        .collect();
    assert_eq!(
        recorded,
        [
            (Some("feat/merged"), "#10 merged"),
            (Some("feat/closed"), "#11 closed"),
            (Some("feat/moved"), "#12 advanced to head-12"),
        ],
        "was: {entries:?}"
    );
    assert!(entries.iter().all(|entry| entry.owner == "ses_fff688"));
    assert!(
        entries
            .iter()
            .all(|entry| entry.kind == knives::ledger::Kind::Event),
        "sync observed these; it did not assert them"
    );
}

#[test]
fn sync_records_a_settled_pull_request_once_across_repeated_runs() {
    // Given: a merged pull request that remains listed by the forge.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let name = knives::ids::UpstreamName::new("demo");
    let entry = lab_entry(&lab);
    let fork = lab::lab_fork(&lab, "demo", &entry);
    let forge = knives::forge::fake::FakeForge {
        pull_requests: BTreeMap::from([(
            BranchName::new("feat/alpha"),
            pull_request_with_head(10, "MERGED", "feat/alpha", "head-10"),
        )]),
        ..knives::forge::fake::FakeForge::default()
    };
    let state = tempfile::tempdir().expect("state directory");
    let mut store = Store::open(
        state.path().join("state.json"),
        &knives::config::FormerNames::new(),
        &[&name],
    )
    .expect("open store");
    // Seen while open, so the merge is a transition rather than a first sighting.
    store.record_pull_head(&name, 10, "head-10");
    let ledger = knives::ledger::Ledger::at(state.path().join("demo"));
    let scribe =
        knives::ledger::Scribe::new(ledger.clone(), name, lab.work, "ses_fff688".to_owned());

    // When: the same settled pull request is seen twice.
    sync::sync_repo(sync::SyncInput {
        fork: &fork,
        store: &mut store,
        forge: Some(&forge),
        scribe: &scribe,
        cache: None,
    })
    .expect("first sync");
    sync::sync_repo(sync::SyncInput {
        fork: &fork,
        store: &mut store,
        forge: Some(&forge),
        scribe: &scribe,
        cache: None,
    })
    .expect("second sync");

    // Then: its settled transition remains one fact, not one fact per sync run.
    let entries = ledger.read().expect("read ledger").entries;
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.text == "#10 merged")
            .count(),
        1,
        "was: {entries:?}"
    );
}

#[test]
fn sync_records_an_advanced_pull_request_then_its_merge() {
    // Given: a tracked pull request whose head advanced before the forge reports it merged.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let name = knives::ids::UpstreamName::new("demo");
    let entry = lab_entry(&lab);
    let fork = lab::lab_fork(&lab, "demo", &entry);
    let advanced = knives::forge::fake::FakeForge {
        pull_requests: BTreeMap::from([(
            BranchName::new("feat/alpha"),
            pull_request_with_head(12, "OPEN", "feat/alpha", "head-12"),
        )]),
        ..knives::forge::fake::FakeForge::default()
    };
    let merged = knives::forge::fake::FakeForge {
        pull_requests: BTreeMap::from([(
            BranchName::new("feat/alpha"),
            pull_request_with_head(12, "MERGED", "feat/alpha", "head-12"),
        )]),
        ..knives::forge::fake::FakeForge::default()
    };
    let state = tempfile::tempdir().expect("state directory");
    let mut store = Store::open(
        state.path().join("state.json"),
        &knives::config::FormerNames::new(),
        &[&name],
    )
    .expect("open store");
    store.record_pull_head(&name, 12, "older");
    let ledger = knives::ledger::Ledger::at(state.path().join("demo"));
    let scribe =
        knives::ledger::Scribe::new(ledger.clone(), name, lab.work, "ses_fff688".to_owned());

    // When: the head advances, then the forge marks that same pull request merged.
    sync::sync_repo(sync::SyncInput {
        fork: &fork,
        store: &mut store,
        forge: Some(&advanced),
        scribe: &scribe,
        cache: None,
    })
    .expect("advanced sync");
    sync::sync_repo(sync::SyncInput {
        fork: &fork,
        store: &mut store,
        forge: Some(&merged),
        scribe: &scribe,
        cache: None,
    })
    .expect("merged sync");

    // Then: both distinct transitions remain in the ledger in observation order.
    let entries = ledger.read().expect("read ledger").entries;
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["#12 advanced to head-12", "#12 merged"],
        "was: {entries:?}"
    );
}

#[test]
fn sync_records_each_consecutive_advance() {
    // Given: an open pull request whose head changes twice between sync runs.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let name = knives::ids::UpstreamName::new("demo");
    let entry = lab_entry(&lab);
    let fork = lab::lab_fork(&lab, "demo", &entry);
    let first_advance = knives::forge::fake::FakeForge {
        pull_requests: BTreeMap::from([(
            BranchName::new("feat/alpha"),
            pull_request_with_head(12, "OPEN", "feat/alpha", "head-b"),
        )]),
        ..knives::forge::fake::FakeForge::default()
    };
    let second_advance = knives::forge::fake::FakeForge {
        pull_requests: BTreeMap::from([(
            BranchName::new("feat/alpha"),
            pull_request_with_head(12, "OPEN", "feat/alpha", "head-c"),
        )]),
        ..knives::forge::fake::FakeForge::default()
    };
    let state = tempfile::tempdir().expect("state directory");
    let mut store = Store::open(
        state.path().join("state.json"),
        &knives::config::FormerNames::new(),
        &[&name],
    )
    .expect("open store");
    store.record_pull_head(&name, 12, "head-a");
    let ledger = knives::ledger::Ledger::at(state.path().join("demo"));
    let scribe =
        knives::ledger::Scribe::new(ledger.clone(), name, lab.work, "ses_fff688".to_owned());

    // When: the pull request advances from A to B, then from B to C.
    sync::sync_repo(sync::SyncInput {
        fork: &fork,
        store: &mut store,
        forge: Some(&first_advance),
        scribe: &scribe,
        cache: None,
    })
    .expect("first advance");
    sync::sync_repo(sync::SyncInput {
        fork: &fork,
        store: &mut store,
        forge: Some(&second_advance),
        scribe: &scribe,
        cache: None,
    })
    .expect("second advance");

    // Then: both changed heads are recorded as distinct advances.
    let entries = ledger.read().expect("read ledger").entries;
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["#12 advanced to head-b", "#12 advanced to head-c"],
        "was: {entries:?}"
    );
}

#[test]
fn sync_keeps_work_whose_only_remote_branch_the_remote_deleted() {
    // jj's fetch, with its default `git.abandon-unreachable-commits`,
    // abandons a commit that only a remote branch named once the remote
    // deletes that branch, before any knives gate can judge the work
    // (INFRA-10245). Given: C, a commit another clone pushed as
    // `scratch-gone`, which this checkout fetched and holds only as
    // `scratch-gone@origin`; then the remote deletes the branch.
    let lab = lab::Lab::new();
    let (home, _consumer) = lab::release_test_home(&lab);
    lab.foreign_origin_branch("main@origin", "scratch-gone", "gone\n");
    lab.jj_work(["git", "fetch", "--remote", "origin"]);
    let c = lab::commit_at(&lab, "scratch-gone@origin");
    lab::git_output(
        &lab.temp_origin(),
        ["update-ref", "-d", "refs/heads/scratch-gone"],
    );

    // When: sync fetches every remote.
    let output = lab::knives(&lab, &home, &["--text", "sync", "--no-github", "demo"]);
    let said = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Then: the fetch took the deletion, and C is still visible.
    assert!(output.status.success(), "{said}");
    let repo = knives::jj::Repo::open(&lab.work).expect("open the work checkout");
    assert!(
        repo.resolve_commit("scratch-gone@origin").is_err(),
        "fixture: the fetch takes the remote's deletion: {said}"
    );
    assert!(
        repo.is_visible(&c).expect("visibility answerable"),
        "the fetch of a sync hid {}, work whose only remote branch the remote deleted: {said}",
        c.short()
    );
}
