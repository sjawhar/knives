//! `knives finish`, `track` and `depends`: the claim comes back and the ledger remembers why.
//!
//! Finish never consults the forge, refuses the primary workspace and another's
//! claim without `--force --why`, releases by possession or by owner when
//! checkout activity is unavailable, and records only what happened. Track and
//! depends leave both statements in the ledger; a fork-only statement is the
//! decision it is.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/forge_shim.rs"]
mod forge_shim;
#[path = "common/lab.rs"]
mod lab;

use forge_shim::{
    Repository, install_failing_gh, install_repository_gh, path_with_gh_shim, pull_record,
};
use knives::ids::BranchName;
use knives::jj::Repo;
use knives::statement::{Statement, StatementKind};
use knives::store::{OwnerKind, Store};
use lab::{Lab, knives_start, release_test_home};
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

/// The statement an entry is expected to carry.
fn stating(kind: StatementKind, value: Option<&str>) -> Statement {
    Statement {
        kind,
        value: value.map(str::to_owned),
    }
}

#[test]
fn starting_and_finishing_a_branch_leaves_its_reason_in_the_ledger() {
    // Given: a managed fork and a config home
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);

    // When: a branch is started through the binary with a reason
    let started = Command::new(env!("CARGO_BIN_EXE_knives"))
        .args([
            "--text",
            "start",
            "feat/alpha",
            "--repo",
            "demo",
            "--why",
            "carrying the queue fix",
        ])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .env("KNIVES_OWNER", "ses_fff688")
        .output()
        .expect("run start");
    assert!(
        started.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&started.stderr)
    );

    // Then: the ledger holds the claim event. `start` opens a workspace at the
    // base revision and does not create a bookmark, so only the Scribe may decide
    // whether a ref anchor exists; here it correctly records none.
    let ledger = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"));
    let entries = ledger.read().expect("read ledger").entries;
    assert_eq!(entries.len(), 1, "was: {entries:?}");
    assert_eq!(entries[0].kind, knives::ledger::Kind::Event);
    assert_eq!(entries[0].owner, "ses_fff688");
    assert_eq!(entries[0].subject.as_deref(), Some("feat/alpha"));
    assert_eq!(entries[0].text, "claimed: carrying the queue fix");
    assert_eq!(entries[0].anchor, None);

    // When: it is handed back naming its successor
    let finished = Command::new(env!("CARGO_BIN_EXE_knives"))
        .args([
            "--text",
            "finish",
            "feat/alpha",
            "--repo",
            "demo",
            "--superseded-by",
            "feat/replacement",
        ])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .env("KNIVES_OWNER", "ses_fff688")
        .output()
        .expect("run finish");
    assert!(
        finished.status.success(),
        "finish failed: {}",
        String::from_utf8_lossy(&finished.stderr)
    );

    // Then: the supersession is recorded as an event rather than only as state
    let entries = ledger.read().expect("read ledger").entries;
    assert_eq!(entries.len(), 2, "was: {entries:?}");
    assert_eq!(
        entries[1].text,
        "claim released; superseded by feat/replacement"
    );
}

/// A claim written straight into the store, so a `finish` test starts from a held
/// branch without `start` putting its own event in the ledger first.
fn hold_claim(home: &tempfile::TempDir, branch: &str, owner: &str) {
    let mut store = Store::open_for_update(
        home.path().join("state.json"),
        &knives::config::FormerNames::new(),
        &[],
    )
    .expect("open store");
    let _ = store.claim(
        &knives::ids::BranchTarget::new(
            knives::ids::UpstreamName::new("demo"),
            BranchName::new(branch),
        ),
        &knives::commands::claim::Identity {
            owner: owner.to_owned(),
            kind: OwnerKind::HarnessSession,
        },
        "carrying the queue fix",
    );
    store.save().expect("save store");
}

fn start_claim_for_finish(
    lab: &lab::Lab,
    home: &tempfile::TempDir,
    owner: &str,
    branch: &str,
) -> std::path::PathBuf {
    let started = Command::new(env!("CARGO_BIN_EXE_knives"))
        .args([
            "--text",
            "start",
            branch,
            "--repo",
            "demo",
            "--why",
            "carry the queue fix",
        ])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .env("KNIVES_OWNER", owner)
        .output()
        .expect("start held branch");
    assert!(
        started.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&started.stderr)
    );
    lab.work
        .parent()
        .expect("workspace parent")
        .join(knives::commands::wip::workspace_for(branch))
}

fn knives_finish(lab: &lab::Lab, home: &tempfile::TempDir, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_knives"));
    command.args(["--text", "finish"]);
    command.args(args);
    command
        .args(["--repo", "demo"])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .env("KNIVES_OWNER", "ses_fff688")
        .output()
        .expect("run finish")
}

fn knives_finish_with_failing_forge(
    lab: &Lab,
    home: &tempfile::TempDir,
    args: &[&str],
    log: &std::path::Path,
) -> std::process::Output {
    let shim = tempfile::tempdir().expect("create failing forge shim directory");
    install_failing_gh(shim.path(), log);
    let mut command = Command::new(env!("CARGO_BIN_EXE_knives"));
    command.args(["--text", "finish"]);
    command.args(args);
    command
        .args(["--repo", "demo"])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .env("KNIVES_OWNER", "ses_fff688")
        .env("XDG_CACHE_HOME", shim.path().join("cache"))
        .env("PATH", path_with_gh_shim(shim.path()))
        .output()
        .expect("run finish with a failing forge shim")
}

#[test]
fn finish_releases_without_consulting_the_forge() {
    // Releasing a claim is a local act: the branch, its bookmark, and any open
    // pull request survive it, so finish has no question to ask the forge.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    hold_claim(&home, "feat/alpha", "ses_fff688");
    lab::state_on_ledger(
        home.path(),
        "demo",
        "feat/alpha",
        StatementKind::Pull,
        Some("7"),
    );
    let tip_before = lab.revision(&lab.work, "feat/alpha", "commit_id");
    let state = tempfile::tempdir().expect("test state");
    let log = state.path().join("gh.log");

    let finished = knives_finish_with_failing_forge(&lab, &home, &["feat/alpha"], &log);

    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert!(
        finished.status.success(),
        "finish did not release the claim: {stdout}\n{}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(stdout.contains("claim released"), "was: {stdout}");
    assert!(
        !log.exists(),
        "finish consulted the forge: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("state.json")).expect("read state"),
    )
    .expect("parse state");
    assert!(
        state["claims"].get("demo/feat/alpha").is_none(),
        "claim remained: {}",
        state["claims"]
    );
    let target = knives::ids::BranchTarget::new(
        knives::ids::UpstreamName::new("demo"),
        BranchName::new("feat/alpha"),
    );
    assert_eq!(
        Store::open(
            home.path().join("state.json"),
            &knives::config::FormerNames::new(),
            &[&target.repo]
        )
        .expect("reopen store")
        .tracked_pull(&target),
        Some(7),
        "the stated pull request did not survive the release"
    );
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    assert_eq!(
        entries.last().map(|entry| (entry.text.as_str(), entry.pr)),
        Some(("claim released", Some(7))),
        "the release is filed under the pull request stated on the ledger: {entries:?}"
    );
    assert_eq!(
        lab.revision(&lab.work, "feat/alpha", "commit_id"),
        tip_before,
        "the branch did not survive the release untouched"
    );
}

#[test]
fn finish_refuses_a_branch_that_maps_to_the_primary_workspace() {
    // `start` can never have created a workspace named "default" — jj owns that
    // name — so a branch whose flattened name lands on it is a collision with
    // the checkout itself, not a workspace to forget and remove.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);

    let refused = knives_finish(&lab, &home, &["default"]);

    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(
        refused.status.code(),
        Some(2),
        "stdout: {}\nstderr: {stderr}",
        String::from_utf8_lossy(&refused.stdout)
    );
    assert!(
        stderr.contains("registered checkout itself"),
        "stderr: {stderr}"
    );
    assert!(lab.work.is_dir(), "the checkout was removed");
    assert!(
        !lab.revision(&lab.work, "@", "commit_id").is_empty(),
        "the primary workspace was forgotten"
    );
}

#[test]
fn finish_refuses_to_release_anothers_claim_without_force() {
    // A different harness session does not own the held workspace, so finishing
    // must leave both the claim and its workspace intact until force is explicit.
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start_claim_for_finish(&lab, &home, "agent-one", "feat/gamma");

    let refused = Command::new(env!("CARGO_BIN_EXE_knives"))
        .args(["--text", "finish", "feat/gamma", "--repo", "demo"])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .env("KNIVES_OWNER", "agent-two")
        .output()
        .expect("finish another agent's claim");

    assert_eq!(
        refused.status.code(),
        Some(2),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("agent-one"), "stderr: {stderr}");
    assert!(
        stderr.contains("knives finish feat/gamma --force --why"),
        "stderr: {stderr}"
    );
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("state.json")).expect("read state"),
    )
    .expect("parse state");
    assert_eq!(
        state["claims"]["demo/feat/gamma"]["owner"],
        Value::String("agent-one".to_owned())
    );
    assert!(workspace.is_dir(), "foreign workspace was removed");
}

#[test]
fn finish_force_releases_and_records_provenance() {
    // A forced release needs an enduring, independently inspectable record of
    // whose claim it released, how it was identified, and why it was forced.
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let _workspace = start_claim_for_finish(&lab, &home, "agent-one", "feat/gamma");

    let finished = Command::new(env!("CARGO_BIN_EXE_knives"))
        .args([
            "--text",
            "finish",
            "feat/gamma",
            "--force",
            "--why",
            "owner session died",
            "--repo",
            "demo",
        ])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .env("KNIVES_OWNER", "agent-two")
        .output()
        .expect("force finish another agent's claim");

    assert!(
        finished.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&finished.stdout),
        String::from_utf8_lossy(&finished.stderr)
    );
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("state.json")).expect("read state"),
    )
    .expect("parse state");
    assert!(
        state["claims"].get("demo/feat/gamma").is_none(),
        "claim remained: {}",
        state["claims"]
    );
    let events = Command::new(env!("CARGO_BIN_EXE_knives"))
        .args([
            "--text",
            "notch",
            "feat/gamma",
            "--events",
            "--repo",
            "demo",
        ])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .env("KNIVES_OWNER", "agent-two")
        .output()
        .expect("read forced-release events");
    assert!(
        events.status.success(),
        "read events failed: {}",
        String::from_utf8_lossy(&events.stderr)
    );
    let events = String::from_utf8_lossy(&events.stdout);
    assert!(
        events.contains("released agent-one's claim by force"),
        "events: {events}"
    );
    assert!(
        events.contains("(harness-session, claimed ") && events.contains(", last seen "),
        "events: {events}"
    );
    assert!(events.contains("owner session died"), "events: {events}");
}

#[test]
fn finish_force_requires_why() {
    // Clap must reject an unexplained forced release before it can mutate a claim.
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);

    let output = Command::new(env!("CARGO_BIN_EXE_knives"))
        .args([
            "--text",
            "finish",
            "feat/gamma",
            "--force",
            "--repo",
            "demo",
        ])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .output()
        .expect("parse forced finish");

    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--why"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn finish_by_possession_still_releases() {
    // Physical presence in the claim's workspace releases it when the caller
    // resolves to the name the claim carries: with one claimant on the fork
    // and no harness variable in the environment, the derived owner is that
    // claimant.
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start_claim_for_finish(&lab, &home, "agent-one", "feat/gamma");

    let finished = lab::knives_command(
        &workspace,
        home.path(),
        lab.temp_path(),
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    )
    .env("USER", "terminal-user")
    .output()
    .expect("finish held workspace by possession");

    assert!(
        finished.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&finished.stdout),
        String::from_utf8_lossy(&finished.stderr)
    );
}

#[test]
fn finish_by_possession_is_refused_when_the_fork_has_a_second_claimant() {
    // Two claimants and no harness variable: no owner can be derived from
    // state, so the caller is the OS user, a name the claim does not carry.
    // Standing in the directory is then no permission to hand the claim back —
    // after a takeover the directory belongs to whoever took it.
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start_claim_for_finish(&lab, &home, "agent-one", "feat/gamma");
    hold_claim(&home, "feat/delta", "ses_fff688");

    let refused = lab::knives_command(
        &workspace,
        home.path(),
        lab.temp_path(),
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    )
    .env("USER", "terminal-user")
    .output()
    .expect("finish held workspace from inside");

    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(
        refused.status.code(),
        Some(2),
        "stdout: {}\nstderr: {stderr}",
        String::from_utf8_lossy(&refused.stdout)
    );
    assert!(
        stderr.contains("is claimed by agent-one"),
        "stderr: {stderr}"
    );
    assert!(
        stderr.contains("knives finish feat/gamma --force --why"),
        "stderr: {stderr}"
    );
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("state.json")).expect("read state"),
    )
    .expect("parse state");
    assert_eq!(
        state["claims"]["demo/feat/gamma"]["owner"],
        Value::String("agent-one".to_owned())
    );
    assert!(workspace.is_dir(), "the claimed workspace was removed");
}

#[test]
fn finishing_a_held_branch_without_a_successor_records_only_the_release() {
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    hold_claim(&home, "feat/alpha", "ses_fff688");

    let finished = knives_finish(&lab, &home, &["feat/alpha"]);
    assert!(finished.status.success());

    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    assert_eq!(entries.len(), 1, "was: {entries:?}");
    assert_eq!(entries[0].text, "claim released");
    assert_eq!(entries[0].statement, None, "a plain release states nothing");
}

#[test]
fn finishing_a_branch_nobody_held_records_no_release_that_never_happened() {
    // The ledger is the one record meant to be trusted months later, and an event
    // is a past-tense fact this tool observed. `finish` on an unheld branch
    // releases nothing — the command's own prose already says "was not held" —
    // so an entry claiming a release is a fabrication in the audit trail.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);

    let finished = knives_finish(&lab, &home, &["feat/alpha"]);
    assert!(finished.status.success());
    assert!(
        String::from_utf8_lossy(&finished.stdout).contains("was not held"),
        "was: {}",
        String::from_utf8_lossy(&finished.stdout)
    );

    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    assert!(
        entries.is_empty(),
        "a release that never happened: {entries:?}"
    );
}

#[test]
fn finishing_an_unheld_branch_still_records_the_supersession_it_did_record() {
    // Two acts, and either can happen alone: `--superseded-by` writes a
    // supersession into the store whether or not a claim was held, so the entry
    // says that and not the release that did not happen.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);

    let finished = knives_finish(
        &lab,
        &home,
        &["feat/alpha", "--superseded-by", "feat/replacement"],
    );
    assert!(finished.status.success());

    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    assert_eq!(entries.len(), 1, "was: {entries:?}");
    assert_eq!(entries[0].text, "superseded by feat/replacement");
    assert_eq!(
        entries[0].statement,
        Some(stating(StatementKind::Superseded, Some("feat/replacement"))),
        "the supersession rides on the entry that names it"
    );
}

#[test]
fn finishing_a_held_branch_with_a_reason_and_no_force_records_the_reason_of_the_release() {
    // Given: a branch its holder holds, on a fork that shares no ledger
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    hold_claim(&home, "feat/alpha", "ses_fff688");

    // When: the holder finishes it with a reason and without `--force`
    let finished = knives_finish(&lab, &home, &["feat/alpha", "--why", "the port landed"]);

    // Then: the release's entry records the reason as the reason the claim
    // changed, and its text is a plain release's
    assert!(
        finished.status.success(),
        "{}",
        String::from_utf8_lossy(&finished.stderr)
    );
    let entries = ledger_entries(&home);
    assert_eq!(entries.len(), 1, "was: {entries:?}");
    assert_eq!(entries[0].text, "claim released");
    assert_eq!(entries[0].claim_change.as_deref(), Some("released"));
    assert_eq!(
        entries[0].claim_change_why.as_deref(),
        Some("the port landed"),
        "was: {entries:?}"
    );
}

#[test]
fn finishing_an_unheld_branch_as_superseded_with_a_reason_ends_its_entry_with_the_reason() {
    // Given: a branch nobody holds, on a fork that shares no ledger
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);

    // When: it is finished as superseded, with a reason
    let finished = knives_finish(
        &lab,
        &home,
        &[
            "feat/alpha",
            "--superseded-by",
            "feat/replacement",
            "--why",
            "upstream took another approach",
        ],
    );

    // Then: the one entry is the supersession, its text ending with the
    // reason, and it changes no claim
    assert!(
        finished.status.success(),
        "{}",
        String::from_utf8_lossy(&finished.stderr)
    );
    let entries = ledger_entries(&home);
    assert_eq!(entries.len(), 1, "was: {entries:?}");
    assert_eq!(
        entries[0].text,
        "superseded by feat/replacement: upstream took another approach"
    );
    assert_eq!(
        entries[0].statement,
        Some(stating(StatementKind::Superseded, Some("feat/replacement")))
    );
    assert_eq!(entries[0].claim_change, None, "was: {entries:?}");
}

#[test]
fn finishing_an_unheld_branch_with_a_reason_records_it_on_an_entry_that_changes_no_claim() {
    // Given: a branch nobody holds, on a fork that shares no ledger
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);

    // When: it is finished with a reason and nothing else
    let finished = knives_finish(&lab, &home, &["feat/alpha", "--why", "nothing left to do"]);

    // Then: one entry records the reason, and it states nothing and changes
    // no claim
    assert!(
        finished.status.success(),
        "{}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(
        String::from_utf8_lossy(&finished.stdout).contains("was not held"),
        "was: {}",
        String::from_utf8_lossy(&finished.stdout)
    );
    let entries = ledger_entries(&home);
    assert_eq!(entries.len(), 1, "was: {entries:?}");
    assert_eq!(
        entries[0].text,
        "finished with no claim held: nothing left to do"
    );
    assert_eq!(entries[0].statement, None);
    assert_eq!(entries[0].claim_change, None, "was: {entries:?}");
    assert_eq!(entries[0].claim_change_why, None, "was: {entries:?}");
}

/// A fake gh in a new directory on which the sibling's upstream,
/// `maintainer/other`, has pull requests #49 and #12, and its own repository,
/// `acme/other`, has none. It also knows this fork's own repository,
/// `acme/work`: `depends --on sibling#<n>` asks whether the sibling's upstream
/// is this fork's repository under another name.
fn sibling_forge() -> tempfile::TempDir {
    let shim = tempfile::tempdir().expect("gh shim directory");
    let sibling_pulls = format!(
        "[{},{}]",
        pull_record(49, "OPEN", "their-49", None),
        pull_record(12, "OPEN", "their-12", None)
    );
    install_repository_gh(
        shim.path(),
        &[
            Repository {
                named: "maintainer/other",
                canonical: "maintainer/other",
                pulls: &sibling_pulls,
            },
            Repository {
                named: "acme/other",
                canonical: "acme/other",
                pulls: "[]",
            },
            Repository {
                named: "acme/work",
                canonical: "acme/work",
                pulls: "[]",
            },
        ],
        &shim.path().join("calls.log"),
    );
    shim
}

#[test]
fn stating_a_pull_request_and_a_dependency_leaves_both_statements_in_the_ledger() {
    // Given: a managed fork with a branch, and a sibling repo to depend on,
    // whose upstream has pull requests #49 and #12 and whose own repository
    // has neither
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\n\
             [repos.sibling]\nupstream = \"https://forge.invalid/maintainer/other.git\"\n\
             origin = \"https://forge.invalid/acme/other.git\"\n",
            lab.upstream.display(),
        ),
    )
    .expect("write registry");
    let shim = sibling_forge();
    let knives = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_knives"))
            .args(args)
            .current_dir(&lab.work)
            .env("KNIVES_CONFIG_HOME", home.path())
            .env("HOME", lab.temp_path())
            .env("KNIVES_OWNER", "ses_fff688")
            .env("PATH", path_with_gh_shim(shim.path()))
            .output()
            .expect("run knives")
    };

    // When: the branch's pull request is stated, then two dependencies, then the
    // statement is withdrawn
    assert!(
        knives(&["--text", "track", "feat/alpha", "--pr", "4545"])
            .status
            .success()
    );
    assert!(
        knives(&["--text", "depends", "feat/alpha", "--on", "sibling#49"])
            .status
            .success()
    );
    assert!(
        knives(&["--text", "depends", "feat/alpha", "--on", "sibling#12"])
            .status
            .success()
    );
    assert!(
        knives(&["--text", "track", "feat/alpha", "--forget"])
            .status
            .success()
    );

    // Then: every statement is in order, anchored, and the stated pull request
    // is stamped on the entries written while it was stated. A requirement
    // typed by the sibling's registry key is recorded under its repository's
    // `<owner>/<name>`, so it names the same fork on every machine.
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    let texts: Vec<&str> = entries.iter().map(|entry| entry.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "stated as #4545",
            "requires maintainer/other#49",
            "requires maintainer/other#12",
            "pull request statement forgotten"
        ],
        "was: {entries:?}"
    );
    // And: each entry carries its statement beside the prose. A second
    // `depends` adds to the list, so its statement is the whole list.
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.statement.clone())
            .collect::<Vec<_>>(),
        [
            Some(stating(StatementKind::Pull, Some("4545"))),
            Some(stating(StatementKind::Depends, Some("maintainer/other#49"))),
            Some(stating(
                StatementKind::Depends,
                Some("maintainer/other#12,maintainer/other#49")
            )),
            Some(stating(StatementKind::Pull, None)),
        ],
        "was: {entries:?}"
    );
    assert!(
        entries
            .iter()
            .all(|entry| entry.subject.as_deref() == Some("feat/alpha"))
    );
    // Each entry is stamped with the number it is about: the one that created the
    // association, the ones recorded while it stood, and the one it withdrew.
    assert_eq!(
        entries.iter().map(|entry| entry.pr).collect::<Vec<_>>(),
        [Some(4545), Some(4545), Some(4545), Some(4545)],
        "was: {entries:?}"
    );
    let tip = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit("feat/alpha")
        .expect("tip");
    assert!(
        entries
            .iter()
            .all(|entry| entry.anchor.as_deref() == Some(tip.as_str()))
    );

    // And: the whole chronology of that number is findable BY that number, which
    // is the only thing the stamped field is for. Stamping the pre-change value
    // on the statement event would have returned two of the three.
    let filtered = knives(&["--json", "notch", "--pr", "4545"]);
    let parsed: serde_json::Value =
        serde_json::from_slice(&filtered.stdout).expect("notch --json emits JSON");
    assert_eq!(parsed["matched"], 4, "was: {parsed}");
}

#[test]
fn a_fork_only_statement_is_recorded_as_the_decision_it_is() {
    let lab = lab::Lab::new();
    lab.branch("feat/ci-only", "ci.yml", "on: push\n");
    let (home, _consumer) = release_test_home(&lab);

    let output = Command::new(env!("CARGO_BIN_EXE_knives"))
        .args([
            "--text",
            "track",
            "feat/ci-only",
            "--fork-only",
            "--repo",
            "demo",
        ])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .env("KNIVES_OWNER", "ses_fff688")
        .output()
        .expect("run track");
    assert!(output.status.success());

    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, "stated as having no upstream pull request");
    assert_eq!(
        entries[0].statement,
        Some(stating(
            StatementKind::ForkOnly,
            Some("stated with `knives track --fork-only`")
        ))
    );
}

#[test]
fn a_stated_pull_request_lives_on_the_ledger_and_status_shows_it() {
    // Given: a managed fork with a branch and no stated pull request, and a state
    // file that already exists because the branch is claimed
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    hold_claim(&home, "feat/alpha", "ses_fff688");
    let state_path = home.path().join("state.json");
    let state_before = std::fs::read(&state_path).expect("read state");
    let knives = |args: &[&str]| {
        lab::knives_command(&lab.work, home.path(), lab.temp_path(), args)
            .env("KNIVES_OWNER", "ses_fff688")
            .output()
            .expect("run knives")
    };

    // When: its pull request is stated
    let tracked = knives(&["--text", "track", "feat/alpha", "--pr", "1234"]);
    assert!(
        tracked.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&tracked.stderr)
    );

    // Then: one ledger entry says so in prose and states it as data
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    assert_eq!(entries.len(), 1, "was: {entries:?}");
    assert_eq!(entries[0].text, "stated as #1234");
    assert_eq!(
        entries[0].statement,
        Some(stating(StatementKind::Pull, Some("1234")))
    );

    // And: the state file is untouched and carries no statement map
    assert_eq!(
        std::fs::read(&state_path).expect("read state"),
        state_before,
        "track rewrote the state file"
    );
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).expect("read state"))
            .expect("parse state");
    assert!(state.get("tracked_pulls").is_none(), "state was: {state}");

    // And: status, which never reads the forge here, shows the stated pull
    // request on the branch's row in both output modes
    let status = knives(&["--json", "status", "demo", "--no-github", "--no-landed"]);
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(
        status.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let report: Value = serde_json::from_str(&stdout).expect("status emits JSON");
    let row = report["branches"]
        .as_array()
        .expect("branch rows")
        .iter()
        .find(|row| row["name"] == "feat/alpha")
        .unwrap_or_else(|| panic!("no feat/alpha row: {report}"));
    assert_eq!(row["pr"]["number"], 1234, "row was: {row}");
    assert_eq!(row["pr"]["stated"], true, "row was: {row}");

    let text = knives(&["--text", "status", "demo", "--no-github", "--no-landed"]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.lines()
            .any(|line| line.contains("feat/alpha") && line.contains("#1234 (stated)")),
        "status did not show the stated pull request: {text}"
    );
}

/// Git's registrations of a checkout's worktrees, one `worktree <path>` block
/// per entry, `prunable` or `locked` marked where git says so.
fn git_worktrees(checkout: &std::path::Path) -> String {
    let output = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(checkout)
        .output()
        .expect("git worktree list");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Runs `git worktree <verb> <workspace>` in the checkout.
fn git_worktree(
    checkout: &std::path::Path,
    verb: &str,
    extra: &[&str],
    workspace: &Path,
) -> Output {
    Command::new("git")
        .args(["worktree", verb])
        .args(extra)
        .arg(workspace)
        .current_dir(checkout)
        .output()
        .expect("git worktree")
}

/// Finishes `branch` after its workspace directory was removed by hand, then
/// asserts git no longer registers anything at that path and `start` succeeds
/// there again. `lock` locks the registration first, as a tool guarding live
/// workspaces from prunes does, and git never calls a locked one prunable;
/// without it the registration is unlocked, whatever a wrapper on PATH did on
/// add, so each case holds with or without such a wrapper.
fn assert_finish_clears_a_vanished_registration(branch: &str, lock: bool) {
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start_claim_for_finish(&lab, &home, "ses_fff688", branch);
    let _ = git_worktree(&lab.work, "unlock", &[], &workspace);
    if lock {
        let locked = git_worktree(&lab.work, "lock", &["--reason", "test lock"], &workspace);
        assert!(
            locked.status.success(),
            "{}",
            String::from_utf8_lossy(&locked.stderr)
        );
    }
    let registered = format!(
        "worktree {}",
        workspace.canonicalize().expect("workspace path").display()
    );
    std::fs::remove_dir_all(&workspace).expect("remove the workspace directory by hand");
    let before = git_worktrees(&lab.work);
    let stale = if lock { "locked test lock" } else { "prunable" };
    assert!(
        before.contains(&registered) && before.contains(stale),
        "fixture is not a {stale} registration:\n{before}"
    );

    let finished = knives_finish(&lab, &home, &[branch]);

    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert!(
        finished.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(
        stdout.contains("stale Git worktree registration removed"),
        "{stdout}"
    );
    let registrations = git_worktrees(&lab.work);
    assert!(
        !registrations.contains(&registered),
        "a registration at the workspace path survived finish:\n{registrations}"
    );
    // And: the branch can be started again at the same path.
    let restarted = knives_start(&lab, &home, branch);
    assert!(
        restarted.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&restarted.stdout),
        String::from_utf8_lossy(&restarted.stderr)
    );
    assert!(
        workspace.join(".jj").is_dir(),
        "the workspace was not recreated"
    );
}

#[test]
fn finishing_a_workspace_whose_directory_vanished_clears_its_git_registration() {
    // `jj workspace forget` unlinks a worktree that is still on disk; with the
    // directory already gone, git keeps the registration, and the next `start`
    // at that path fails on it.
    assert_finish_clears_a_vanished_registration("feat/gamma", false);
}

#[test]
fn finishing_a_workspace_whose_directory_vanished_clears_its_locked_git_registration() {
    // A locked registration is never prunable; git refuses the next `add` at
    // its path as "a missing but locked worktree".
    assert_finish_clears_a_vanished_registration("feat/gamma", true);
}

#[test]
fn finishing_a_workspace_replaced_by_a_dangling_symlink_says_its_registration_stays() {
    // Given: the workspace directory was replaced by a symbolic link to nowhere.
    // git will not remove a registration whose path it cannot validate, so the
    // registration stays, locked or not, and the next `start` there fails.
    for lock in [false, true] {
        let lab = lab::Lab::new();
        let (home, _consumer) = release_test_home(&lab);
        let workspace = start_claim_for_finish(&lab, &home, "ses_fff688", "feat/gamma");
        let _ = git_worktree(&lab.work, "unlock", &[], &workspace);
        if lock {
            let locked = git_worktree(&lab.work, "lock", &["--reason", "test lock"], &workspace);
            assert!(locked.status.success());
        }
        let registered = format!(
            "worktree {}",
            workspace.canonicalize().expect("workspace path").display()
        );
        std::fs::remove_dir_all(&workspace).expect("remove the workspace directory");
        let nowhere = lab.temp_path().join("nowhere");
        std::os::unix::fs::symlink(&nowhere, &workspace).expect("link the path to nowhere");

        let finished = knives_finish(&lab, &home, &["feat/gamma"]);

        // Then: finish names what is there and that the registration stayed
        let stdout = String::from_utf8_lossy(&finished.stdout);
        assert!(finished.status.success(), "lock={lock}: {stdout}");
        let expected = format!(
            "{} is a dangling symbolic link to {}, so its stale Git worktree registration was \
             not cleared",
            workspace.display(),
            nowhere.display()
        );
        assert!(
            stdout.contains(&expected),
            "lock={lock}: {stdout}\n{}",
            git_worktrees(&lab.work)
        );
        // Newer git lists the registration under the link's target.
        let after = git_worktrees(&lab.work);
        assert!(
            after.contains(&registered)
                || after.contains(&format!("worktree {}", nowhere.display())),
            "lock={lock}: the registration was removed:\n{after}"
        );
        assert!(
            std::fs::symlink_metadata(&workspace).is_ok(),
            "lock={lock}: finish removed the link"
        );
    }
}

#[test]
fn finishing_removes_the_workspace_where_jj_recorded_it() {
    // Given: nothing at the branch's derived path, and its workspace registered
    // at another path Q (made under an earlier `workspaces` root) for a claim
    // an older knives took
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start_claim_for_finish(&lab, &home, "ses_fff688", "feat/gamma");
    knives::jj::forget_workspace(&lab.work, "feat-gamma").expect("forget the workspace");
    std::fs::remove_dir_all(&workspace).expect("remove the workspace directory");
    let elsewhere = lab.temp_path().join("other-root").join("feat-gamma");
    knives::jj::add_workspace(&lab.work, "feat-gamma", &elsewhere, "main@upstream")
        .expect("add the same name elsewhere");
    as_claimed_by_an_older_knives(&home);

    let finished = knives_finish(&lab, &home, &["feat/gamma"]);

    // Then: the workspace at Q is the branch's: forgotten and removed
    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert!(finished.status.success(), "{stdout}");
    assert!(
        stdout.contains("workspace feat-gamma forgotten")
            && stdout.contains(&format!("{} removed", elsewhere.display())),
        "{stdout}"
    );
    assert!(!elsewhere.exists(), "the workspace at Q survived");
    assert!(!workspace.exists());
}

/// Finishes `feat/gamma` whose workspace sits at its path P, and asserts the
/// name is forgotten and P removed, whatever jj recorded about where it lives.
fn assert_finish_forgets_the_workspace_at_its_path(lab: &lab::Lab, home: &tempfile::TempDir) {
    let workspace = lab.work.parent().expect("parent").join("feat-gamma");
    assert!(
        workspace.join(".jj").is_dir(),
        "fixture has no workspace at P"
    );

    let finished = knives_finish(lab, home, &["feat/gamma"]);

    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert!(finished.status.success(), "{stdout}");
    assert!(
        stdout.contains("workspace feat-gamma forgotten")
            && stdout.contains(&format!("{} removed", workspace.display())),
        "{stdout}"
    );
    assert!(!workspace.exists(), "the workspace directory survived");
    let names = Command::new("jj")
        .args(["--ignore-working-copy", "workspace", "list"])
        .current_dir(&lab.work)
        .output()
        .expect("jj workspace list");
    let names = String::from_utf8_lossy(&names.stdout);
    assert!(!names.contains("feat-gamma"), "{names}");
}

#[test]
fn finishing_forgets_a_workspace_at_its_path_that_jj_recorded_no_path_for() {
    // Given: a workspace made before jj recorded workspace paths, so
    // `jj workspace root --name` has no answer, sitting at the branch's path
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    start_claim_for_finish(&lab, &home, "ses_fff688", "feat/gamma");
    let store = lab.work.join(".jj/repo/workspace_store");
    assert!(store.exists(), "no workspace store at {}", store.display());
    if store.is_dir() {
        std::fs::remove_dir_all(&store).expect("remove the workspace store");
    } else {
        std::fs::remove_file(&store).expect("remove the workspace store");
    }

    assert_finish_forgets_the_workspace_at_its_path(&lab, &home);
}

#[test]
fn finishing_forgets_a_workspace_moved_by_hand_to_its_path() {
    // Given: jj recorded the workspace at Q, and it was then moved by hand to
    // the branch's path P
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start_claim_for_finish(&lab, &home, "ses_fff688", "feat/gamma");
    knives::jj::forget_workspace(&lab.work, "feat-gamma").expect("forget the workspace");
    let _ = std::fs::remove_dir_all(&workspace);
    // A sibling of P: jj points a workspace at its repository by relative path,
    // which a move to another depth would break.
    let elsewhere = lab.work.parent().expect("parent").join("feat-gamma-old");
    knives::jj::add_workspace(&lab.work, "feat-gamma", &elsewhere, "main@upstream")
        .expect("add the workspace at Q");
    std::fs::rename(&elsewhere, &workspace).expect("move the workspace to P");
    as_claimed_by_an_older_knives(&home);

    assert_finish_forgets_the_workspace_at_its_path(&lab, &home);
}

/// Drops what `start` recorded of the directory it opened, as a claim an
/// older knives took records none. The directories these tests make by hand
/// after `start` would otherwise be refused as made since
/// (`finish_refuses_a_copy_put_in_place_of_the_workspace_start_opened`,
/// `tests/workspace_placement.rs`); under such a claim, the directory jj's
/// record or the branch's path leads to is the workspace.
fn as_claimed_by_an_older_knives(home: &tempfile::TempDir) {
    let state_path = home.path().join("state.json");
    let mut state: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).expect("read state"))
            .expect("parse state");
    assert!(
        state
            .as_object_mut()
            .expect("state object")
            .remove("workspaces")
            .is_some(),
        "fixture: start recorded no workspace"
    );
    std::fs::write(&state_path, state.to_string()).expect("write state");
}

#[test]
fn finishing_keeps_a_vanished_workspace_jj_recorded_no_path_for() {
    // Given: nothing at the branch's path, and jj cannot say where the name
    // lives, so it may be a live same-named workspace elsewhere
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start_claim_for_finish(&lab, &home, "ses_fff688", "feat/gamma");
    let store = lab.work.join(".jj/repo/workspace_store");
    if store.is_dir() {
        std::fs::remove_dir_all(&store).expect("remove the workspace store");
    } else {
        std::fs::remove_file(&store).expect("remove the workspace store");
    }
    std::fs::remove_dir_all(&workspace).expect("remove the workspace directory");

    let finished = knives_finish(&lab, &home, &["feat/gamma"]);

    let stdout = String::from_utf8_lossy(&finished.stdout);
    assert!(finished.status.success(), "{stdout}");
    assert!(
        stdout.contains("workspace feat-gamma not forgotten (")
            && stdout.contains("Workspace has no recorded path"),
        "{stdout}"
    );
}

/// `knives start feat/gamma --force --why <why>` in the lab's checkout as
/// the harness session `owner`.
fn force_start_gamma(lab: &Lab, home: &tempfile::TempDir, owner: &str, why: &str) -> Output {
    lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "start",
            "feat/gamma",
            "--repo",
            "demo",
            "--force",
            "--why",
            why,
        ],
    )
    .env("KNIVES_OWNER", owner)
    .output()
    .expect("force start")
}

/// `knives finish feat/gamma` in the lab's checkout as the harness session
/// `owner`, whatever it exits.
fn finish_gamma_as(lab: &Lab, home: &tempfile::TempDir, owner: &str) -> Output {
    lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--text", "finish", "feat/gamma", "--repo", "demo"],
    )
    .env("KNIVES_OWNER", owner)
    .output()
    .expect("run finish")
}

/// `knives finish feat/gamma --force --why <why>` in the lab's checkout as
/// the harness session `owner`, whatever it exits.
fn force_finish_gamma_as(lab: &Lab, home: &tempfile::TempDir, owner: &str, why: &str) -> Output {
    lab::knives_command(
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
            why,
        ],
    )
    .env("KNIVES_OWNER", owner)
    .output()
    .expect("force finish")
}

/// The demo fork's ledger entries in `home`, oldest first.
fn ledger_entries(home: &tempfile::TempDir) -> Vec<knives::ledger::Entry> {
    knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries
}

#[test]
fn a_forced_release_refuses_a_workspace_whose_state_cannot_be_read() {
    // `knives start` refuses to adopt a workspace whose working-copy state jj
    // cannot read, so a release over one would leave the branch closed to
    // everybody: nobody holds it, and no `--force` can help, because there is
    // nothing to force. The release over another owner's claim reads that
    // directory for this refusal, and writes nothing in it.
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start_claim_for_finish(&lab, &home, "agent-one", "feat/gamma");
    std::fs::write(
        workspace.join(".jj/working_copy/checkout"),
        b"\xff\xfe garbage",
    )
    .expect("corrupt the working-copy state");
    let before = ledger_entries(&home).len();

    let refused = force_finish_gamma_as(&lab, &home, "agent-two", "owner session died");

    // Then: the refusal, the claim where it was, and nothing on the ledger
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(3), "stderr: {stderr}");
    assert!(
        stderr.contains("whose working-copy state could not be read"),
        "stderr: {stderr}"
    );
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("state.json")).expect("read state"),
    )
    .expect("parse state");
    assert_eq!(
        state["claims"]["demo/feat/gamma"]["owner"],
        Value::String("agent-one".to_owned()),
        "claim: {}",
        state["claims"]
    );
    assert_eq!(
        ledger_entries(&home).len(),
        before,
        "a finish that changed nothing wrote to the ledger"
    );
}

#[test]
fn a_forced_release_leaves_the_displaced_owners_workspace_as_it_is() {
    // What jj never tracked in that directory is the displaced owner's work,
    // and the session that forces the release is not the one to delete it.
    // The owner's own `finish` disposes of the directory and the
    // registration, which is why both have to survive this.
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = start_claim_for_finish(&lab, &home, "agent-one", "feat/gamma");
    let untracked = workspace.join("scratch.txt");
    std::fs::write(&untracked, "jj never saw this\n").expect("write untracked work");
    let operations_before = lab::operation_ids(&lab.work);

    let forced = force_finish_gamma_as(&lab, &home, "agent-two", "owner session died");

    // Then: the claim came back with its provenance, and nothing in the
    // directory or in jj's record of it moved.
    let stdout = String::from_utf8_lossy(&forced.stdout);
    let stderr = String::from_utf8_lossy(&forced.stderr);
    assert!(
        forced.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("claim released"), "stdout: {stdout}");
    assert!(
        stdout.contains("are left as they are") && stdout.contains("the directory is agent-one's"),
        "stdout: {stdout}"
    );
    // The working copy is the displaced owner's to snapshot: a snapshot of it
    // writes an operation into the repository the two workspaces share, and
    // it would commit the untracked file this release must leave alone.
    assert!(
        !stdout.contains("its working copy is kept as"),
        "the displaced owner's working copy was snapshotted: {stdout}"
    );
    assert_eq!(
        lab::operation_ids(&lab.work),
        operations_before,
        "the release wrote an operation into the displaced owner's repository"
    );
    assert_eq!(
        std::fs::read_to_string(&untracked).expect("read the untracked work"),
        "jj never saw this\n"
    );
    let names = Command::new("jj")
        .args(["--ignore-working-copy", "workspace", "list"])
        .current_dir(&lab.work)
        .output()
        .expect("jj workspace list");
    let names = String::from_utf8_lossy(&names.stdout);
    assert!(
        names.contains("feat-gamma"),
        "the registration went: {names}"
    );
    let state: Value = serde_json::from_str(
        &std::fs::read_to_string(home.path().join("state.json")).expect("read state"),
    )
    .expect("parse state");
    assert!(
        state["claims"].get("demo/feat/gamma").is_none(),
        "claim remained: {}",
        state["claims"]
    );
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    let released = entries.last().expect("an entry for the release");
    assert_eq!(released.claim_change.as_deref(), Some("released"));
    assert_eq!(released.previous_owner.as_deref(), Some("agent-one"));
}

#[test]
fn a_claim_the_caller_made_after_the_takeover_ends_the_search() {
    // Given: a takeover, then the owner's own fresh claim on the branch,
    // which closes that chapter, and a holder today that no entry records
    let lab = lab::Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let _workspace = start_claim_for_finish(&lab, &home, "agent-one", "feat/gamma");
    let taken = force_start_gamma(&lab, &home, "agent-two", "rescue stalled work");
    assert!(
        taken.status.success(),
        "force start failed: {}",
        String::from_utf8_lossy(&taken.stderr)
    );
    let handed_back = finish_gamma_as(&lab, &home, "agent-two");
    assert!(
        handed_back.status.success(),
        "finish failed: {}",
        String::from_utf8_lossy(&handed_back.stderr)
    );
    let _again = start_claim_for_finish(&lab, &home, "agent-one", "feat/gamma");
    hold_claim(&home, "feat/gamma", "agent-three");

    // When: the owner finishes the branch a third session now holds
    let refused = finish_gamma_as(&lab, &home, "agent-one");

    // Then: the refusal of a claim that is simply not this caller's, because
    // the search stopped at the caller's own claim and never reached the
    // takeover before it
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(2), "stderr: {stderr}");
    assert!(
        stderr.contains("is claimed by agent-three"),
        "stderr: {stderr}"
    );
    assert!(
        stderr.contains("use `knives finish feat/gamma --force --why"),
        "stderr: {stderr}"
    );
    assert!(
        !stderr.contains("agent-one's claim"),
        "a takeover the caller's own later claim closed was reported: {stderr}"
    );
}
