//! Effective push destinations are checked before release writes, and a
//! refused retained push leaves a first cut or a membership edit retryable.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use std::os::unix::fs::PermissionsExt as _;

use knives::ledger::Ledger;
use lab::{
    Lab, commit_at, git_output, knives_release, operation_ids, release_ran, release_test_home, text,
};

const RELEASE: &str = "release/2026-08-04";
const FORK: &str = "https://forge.invalid/acme/work.git";
const OTHER: &str = "https://127.0.0.1:1/stranger/work.git";

/// [`OTHER`] with userinfo made at run time from this test process's id.
/// Both parts are synthetic markers, not credentials: they only show that a
/// refusal names the push URL without its userinfo.
struct SyntheticUserinfoUrl {
    url: String,
    username: String,
    password: String,
}

impl SyntheticUserinfoUrl {
    fn new() -> Self {
        let nonce = std::process::id();
        let username = format!("synthetic-user-{nonce}");
        let password = format!("synthetic-password-{nonce}");
        let (scheme, authority_and_path) = OTHER
            .split_once("://")
            .expect("local fixture URL has a scheme");
        let url = format!("{scheme}://{username}:{password}@{authority_and_path}");
        Self {
            url,
            username,
            password,
        }
    }
}

/// A release fixture whose fetch URL names the registry's forge repository,
/// reached on disk through Git's URL rewrite, as the other labs do.
fn release_lab() -> (Lab, tempfile::TempDir) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    lab.origin_at_forge_url(FORK);
    (lab, home)
}

/// No jj operation, release bookmark, retained remote ref or event changed.
fn assert_unwritten(lab: &Lab, home: &tempfile::TempDir, operations: &[String]) {
    assert_eq!(operation_ids(&lab.work), operations);
    assert!(
        knives::jj::Repo::open(&lab.work)
            .expect("open checkout")
            .resolve_commit(RELEASE)
            .is_err()
    );
    assert_eq!(
        git_output(&lab.temp_origin(), ["for-each-ref", "refs/knives-kept/"]),
        ""
    );
    assert_eq!(
        Ledger::at(home.path().join("ledger/demo"))
            .read()
            .expect("read ledger")
            .entries,
        []
    );
}

/// A mismatched effective push URL refuses locally, without exposing its
/// userinfo, before Git attempts any push or jj writes an operation.
fn assert_destination_refused(lab: &Lab, home: &tempfile::TempDir, other: &SyntheticUserinfoUrl) {
    let operations = operation_ids(&lab.work);
    let cut = knives_release(lab, home, &["cut", RELEASE]);
    let out = text(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("push destination"), "{out}");
    assert!(out.contains("127.0.0.1:1/stranger/work.git"), "{out}");
    assert!(!out.contains(&other.username), "{out}");
    assert!(!out.contains(&other.password), "{out}");
    assert_unwritten(lab, home, &operations);
}

#[test]
fn a_different_pushurl_is_refused_even_when_the_fetch_url_matches() {
    let (lab, home) = release_lab();
    let other = SyntheticUserinfoUrl::new();
    git_output(&lab.work, ["config", "remote.origin.pushurl", &other.url]);
    assert_destination_refused(&lab, &home, &other);
}

#[test]
fn every_push_destination_is_checked_before_any_destination_is_pushed() {
    let (lab, home) = release_lab();
    let other = SyntheticUserinfoUrl::new();
    git_output(
        &lab.work,
        ["config", "--add", "remote.origin.pushurl", FORK],
    );
    git_output(
        &lab.work,
        ["config", "--add", "remote.origin.pushurl", &other.url],
    );
    assert_destination_refused(&lab, &home, &other);
}

#[test]
fn an_instead_of_rewrite_to_another_push_repository_is_refused() {
    const PUSH_ALIAS: &str = "ssh://git@forge.invalid/acme/work.git";
    let (lab, home) = release_lab();
    let other = SyntheticUserinfoUrl::new();
    git_output(&lab.work, ["config", "remote.origin.pushurl", PUSH_ALIAS]);
    git_output(
        &lab.work,
        [
            "config",
            &format!("url.{}.insteadOf", other.url),
            PUSH_ALIAS,
        ],
    );
    assert_destination_refused(&lab, &home, &other);
}

#[test]
fn an_equivalent_ssh_pushurl_and_its_local_rewrite_are_accepted() {
    const SSH: &str = "git@forge.invalid:acme/work.git";
    let (lab, home) = release_lab();
    git_output(&lab.work, ["config", "remote.origin.pushurl", SSH]);
    git_output(
        &lab.work,
        [
            "config",
            &format!("url.{}.insteadOf", lab.temp_origin().display()),
            SSH,
        ],
    );
    release_ran(&lab, &home, &["cut", RELEASE]);
    let commit = commit_at(&lab, RELEASE);
    assert_eq!(
        git_output(
            &lab.temp_origin(),
            [
                "rev-parse",
                &format!("refs/knives-kept/cuts/{}", commit.as_str())
            ]
        ),
        commit.as_str()
    );
}

/// The bare remote can be read, but refuses writes until the caller removes
/// this hook. The retained push skips local hooks, not the receiver's.
fn reject_pushes(lab: &Lab) -> std::path::PathBuf {
    let hook = lab.temp_origin().join("hooks/pre-receive");
    std::fs::write(
        &hook,
        "#!/bin/sh\necho 'retention temporarily refused' >&2\nexit 1\n",
    )
    .expect("write rejecting remote hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
        .expect("make remote hook executable");
    hook
}

#[test]
fn a_first_cut_recovers_by_retrying_the_advertised_command_after_a_failed_push() {
    let (lab, home) = release_lab();
    let hook = reject_pushes(&lab);
    let operations = operation_ids(&lab.work);
    let command = ["cut", RELEASE];
    let cut = knives_release(&lab, &home, &command);
    let out = text(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("rerun the same release command"), "{out}");
    assert_unwritten(&lab, &home, &operations);

    std::fs::remove_file(hook).expect("restore retained pushes");
    release_ran(&lab, &home, &command);
    let commit = commit_at(&lab, RELEASE);
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    let entries = ledger.read().expect("read recovered record").entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].evidence[0], commit.as_str());
    assert_eq!(
        git_output(
            &lab.temp_origin(),
            [
                "rev-parse",
                &format!("refs/knives-kept/cuts/{}", commit.as_str())
            ]
        ),
        commit.as_str()
    );
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    release_ran(&lab, &home, &["include", "feat/gamma"]);
    assert_eq!(ledger.read().expect("read next write").entries.len(), 2);
}

#[test]
fn a_membership_edit_recovers_by_retrying_the_advertised_command_after_a_failed_push() {
    let (lab, home) = release_lab();
    release_ran(&lab, &home, &["cut", RELEASE]);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let before = commit_at(&lab, RELEASE);
    let operations = operation_ids(&lab.work);
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    let entries = ledger.read().expect("read original cut").entries;
    let hook = reject_pushes(&lab);
    let command = ["include", "feat/gamma"];
    let edit = knives_release(&lab, &home, &command);
    let out = text(&edit);
    assert_eq!(edit.status.code(), Some(3), "{out}");
    assert!(out.contains("rerun the same release command"), "{out}");
    assert_eq!(commit_at(&lab, RELEASE), before, "{out}");
    assert_eq!(operation_ids(&lab.work), operations, "{out}");
    assert_eq!(ledger.read().expect("read refused edit").entries, entries);

    std::fs::remove_file(hook).expect("restore retained pushes");
    release_ran(&lab, &home, &command);
    let commit = commit_at(&lab, RELEASE);
    assert_ne!(commit, before);
    let entries = ledger.read().expect("read recovered edit").entries;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].evidence[0], commit.as_str());
    assert_eq!(
        git_output(
            &lab.temp_origin(),
            [
                "rev-parse",
                &format!("refs/knives-kept/edits/{}", commit.as_str())
            ]
        ),
        commit.as_str()
    );
    lab.branch("feat/delta", "delta.txt", "delta\n");
    release_ran(&lab, &home, &["include", "feat/delta"]);
    assert_eq!(ledger.read().expect("read next write").entries.len(), 3);
}
