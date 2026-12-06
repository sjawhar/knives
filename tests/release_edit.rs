//! `knives release include` and `drop`: one parent joins or leaves, and nothing else changes.
//!
//! Each edit is one operation with its ledger event and carries the repository
//! identity. A carried branch is a reported no-op, the trunk is never a member,
//! a drop needs its why, a drop resolves an advanced branch's parent by
//! ancestry, and content that survives through another member stays quiet.
//! Refused before any cut, when the upstream trunk cannot resolve, when the
//! release is held only as a remote ref, or when every pin of this release is
//! frozen — a pin frozen on an older release does not count. A dropped
//! release audits as knives' own edit, not drift, and the cut it replaced is
//! abandoned unless a bookmark or remote ref still names it.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::jj::Repo;
use lab::{
    Lab, commit_at, extend_branch, file_at_revision, home_after_first_cut, knives_release,
    newest_operation_description, operation_ids, release_parents, release_test_home,
    release_test_home_pinned,
};

#[test]
fn a_branch_the_trunk_already_has_is_said_so_and_left_to_rebase() {
    // Given: a release cut from alpha and beta, then gamma — forked from the same
    // trunk after the cut — merged upstream by merge commit. Nothing in the
    // release reaches gamma, yet the trunk does.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.publish_pull("feat/gamma", 7);
    lab.merge_pull_with_merge_commit(7);

    // When: the plan describes the branches the release does not carry.
    let plan = knives_release(&lab, &home, &[]);
    let planned = String::from_utf8_lossy(&plan.stdout);

    // Then: the note says where gamma went and names the one verb that brings it
    // in; a moved trunk is a finding of its own, so the plan exits with findings.
    assert_eq!(plan.status.code(), Some(1), "{planned}");
    assert!(
        planned.contains(
            "feat/gamma is not in release/2026-08-04: the trunk already has it, merged after \
             the release's base; `knives release rebase` onto a trunk that has it brings it in"
        ),
        "a branch the trunk has was described as merely absent: {planned}"
    );
}

#[test]
fn a_member_whose_grown_branch_landed_whole_is_left_to_rebase_not_advance() {
    // Given: alpha released, then grown, then the grown branch merged upstream by
    // merge commit: the trunk has both the released parent and the tip.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let released = commit_at(&lab, "feat/alpha");
    extend_branch(&lab, "feat/alpha", "alpha-more.txt", "more\n");
    lab.publish_pull("feat/alpha", 8);
    lab.merge_pull_with_merge_commit(8);
    let before = release_parents(&lab, "release/2026-08-04");

    // When: the plan describes alpha, and alpha is named for an advance.
    let plan = knives_release(&lab, &home, &[]);
    let planned = String::from_utf8_lossy(&plan.stdout);
    let advance = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    let advanced = String::from_utf8_lossy(&advance.stdout);

    // Then: neither sends the member onto a tip the trunk reaches — that would
    // make it a base parent — and both name the rebase that retires it.
    assert!(
        planned.contains(&format!(
            "feat/alpha was released as {} in release/2026-08-04 and the trunk now has the \
             whole branch, tip included; `knives release rebase` retires the landed parent \
             and brings the rest in",
            released.short()
        )),
        "the plan sent a landed member to advance: {planned}"
    );
    assert_eq!(advance.status.code(), Some(3), "{advanced}");
    assert!(
        advanced.contains("the trunk already has the whole of feat/alpha")
            && advanced.contains("`knives release rebase` retires the landed parent"),
        "{advanced}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "advance moved a member onto a tip the trunk reaches"
    );
}

#[test]
fn include_refuses_a_tip_the_trunk_already_reaches() {
    // Given: gamma merged upstream by merge commit after the cut, so its tip is
    // on the trunk and not in the release.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.publish_pull("feat/gamma", 7);
    lab.merge_pull_with_merge_commit(7);
    let before = release_parents(&lab, "release/2026-08-04");

    // When: gamma is included.
    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);
    let stdout = String::from_utf8_lossy(&output.stdout);

    // Then: refused, because a parent the trunk reaches is a base, not a member,
    // and would move the release's shared base; the rebase is named instead.
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("the trunk already has feat/gamma, tip included")
            && stdout.contains("`knives release rebase` onto a trunk that has it brings it in"),
        "{stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "include added a parent the trunk already reaches"
    );
}

#[test]
fn include_adds_one_parent_and_changes_nothing_else() {
    // Given: a cut made before feat/gamma existed. Including gamma is one new
    // parent; every other parent stays at the commit the release already has.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let before = release_parents(&lab, "release/2026-08-04");

    // When: the branch is included.
    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(
        output.status.success(),
        "include failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Then: exactly one parent was added and none moved.
    let after = release_parents(&lab, "release/2026-08-04");
    assert_eq!(after.len(), before.len() + 1, "{before:?} -> {after:?}");
    for parent in &before {
        assert!(
            after.contains(parent),
            "an existing parent moved: {before:?} -> {after:?}"
        );
    }
    let gamma = commit_at(&lab, "feat/gamma");
    assert!(after.contains(&gamma), "gamma tip missing: {after:?}");
    assert_eq!(
        file_at_revision(&lab, "release/2026-08-04", "gamma.txt"),
        "gamma\n"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!(
            "now has {} parent(s): included feat/gamma",
            after.len()
        )),
        "the reported parent count and delta must match the release: {stdout}"
    );
}

#[test]
fn an_include_whose_record_fails_after_its_write_names_a_heading_held_twice_once() {
    // Given: a cut of alpha and beta; gamma, whose changelog's one
    // `[Unreleased]` section holds `### Added` twice; and then a state file
    // nobody can read, which the include reads to name who records its
    // event, after it wrote the release.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch(
        "feat/gamma",
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- Gamma's addition.\n\n### Added\n\n\
         - An earlier addition.\n",
    );
    std::fs::write(home.path().join("state.json"), "{not json").expect("corrupt state");

    // When: an anonymous terminal user includes gamma.
    let output = lab::release_command(
        &lab,
        &home,
        lab::ReleaseOutput::Text,
        &["include", "feat/gamma"],
    )
    .output()
    .expect("run knives release include");

    // Then: the command exits with the record's failure, the release is the
    // include's write, and one line names the file and the heading, for it.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stderr.contains("state.json"), "{stderr}");
    assert!(
        release_parents(&lab, "release/2026-08-04").contains(&commit_at(&lab, "feat/gamma")),
        "{stdout}"
    );
    assert_eq!(
        stdout.matches("[Unreleased] holds").count(),
        1,
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains(
            "  CHANGELOG.md: [Unreleased] holds `### Added` twice; knives changed no line for \
             it; join them by hand before you push\n"
        ),
        "{stdout}"
    );
}

#[test]
fn a_release_edit_is_one_operation_described_for_the_op_log() {
    // Given: a cut release and a new branch to include. An include used to be
    // three operations (duplicate, describe, bookmark set), each described as
    // raw `args: jj ...` — hard to audit, and three reconciliation points with
    // concurrent agents (#18).
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let operations_before = operation_ids(&lab.work);

    // When: the branch is included.
    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(
        output.status.success(),
        "include failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Then: the edit is ONE operation, described as knives' own act.
    let operations_after = operation_ids(&lab.work);
    assert_eq!(
        operations_after.len(),
        operations_before.len() + 1,
        "an edit must be one operation"
    );
    let description = newest_operation_description(&lab.work);
    assert_eq!(
        description, "knives: release/2026-08-04: included feat/gamma",
        "the operation must describe the verb, not the plumbing"
    );
}

#[test]
fn an_edited_release_carries_the_repository_identity() {
    // Given: identity configured only in the repository's own jj config, the
    // way every lab and managed checkout carries it. A release merge written
    // with an empty author cannot be pushed by jj later, so the library-side
    // writer must resolve identity the way the jj CLI does.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");

    // When: the release is edited.
    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(output.status.success(), "{output:?}");

    // Then: the new release commit is authored, not anonymous.
    assert_eq!(
        lab.revision(&lab.work, "release/2026-08-04", "author.email()"),
        "knives-lab@example.test"
    );
    assert_eq!(
        lab.revision(&lab.work, "release/2026-08-04", "committer.name()"),
        "Knives Lab"
    );
}

#[test]
fn including_a_carried_branch_is_a_reported_noop() {
    // Including a parent the release already has changes nothing at all — not
    // the parent set, and not the release commit either. A no-op that still
    // duplicated the release would churn its identity under every consumer.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let before = release_parents(&lab, "release/2026-08-04");
    let before_commit = commit_at(&lab, "release/2026-08-04");

    let output = knives_release(&lab, &home, &["include", "feat/alpha"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("already carries feat/alpha"), "{stdout}");
    assert_eq!(release_parents(&lab, "release/2026-08-04"), before);
    assert_eq!(
        commit_at(&lab, "release/2026-08-04"),
        before_commit,
        "a reported no-op rewrote the release"
    );
}

#[test]
fn include_refuses_to_advance_an_advanced_branch() {
    // Given: a released branch that has advanced. Moving a member to its tip is
    // a content change beyond "include this", so it only happens when asked
    // for by name: `advance`.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha\nmore\n");
    let before = release_parents(&lab, "release/2026-08-04");

    let output = knives_release(&lab, &home, &["include", "feat/alpha"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("the branch has moved on")
            && stdout.contains("knives release advance feat/alpha"),
        "the refusal must name the verb that does move a member: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "include must not move a member"
    );
}

#[test]
fn drop_removes_one_parent_and_records_why() {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let repo = Repo::open(&lab.work).expect("open");
    let alpha = repo.resolve_commit("feat/alpha").expect("alpha tip");
    let beta = repo.resolve_commit("feat/beta").expect("beta tip");
    let before = release_parents(&lab, "release/2026-08-04");

    let output = knives_release(
        &lab,
        &home,
        &["drop", "feat/beta", "--why", "beta is not ready"],
    );
    assert!(
        output.status.success(),
        "drop failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("dropped feat/beta: beta is not ready"),
        "the reported delta must carry the stated reason: {stdout}"
    );

    // Then: only beta's parent left; the reason is on the release itself; the
    // branch bookmark still holds the dropped work.
    let after = release_parents(&lab, "release/2026-08-04");
    assert_eq!(after.len(), before.len() - 1, "{before:?} -> {after:?}");
    assert!(!after.contains(&beta), "beta parent survived: {after:?}");
    assert!(after.contains(&alpha), "alpha parent vanished: {after:?}");
    let description = Repo::open(&lab.work)
        .expect("reopen")
        .description_of("release/2026-08-04")
        .expect("release description");
    assert!(description.contains("beta is not ready"), "{description}");
    let tips = Repo::open(&lab.work)
        .expect("reopen for tips")
        .bookmark_tips()
        .expect("tips");
    assert!(
        tips.keys()
            .any(|reference| reference.branch().as_str() == "feat/beta"),
        "dropping a member must not touch its bookmark"
    );
}

#[test]
fn drop_resolves_an_advanced_branchs_parent_by_ancestry() {
    // Given: the release carries an old tip of feat/beta and the bookmark has
    // moved on. The name still resolves: the member parent is the one the
    // branch tip descends from.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    let released_beta = commit_at(&lab, "feat/beta");
    extend_branch(&lab, "feat/beta", "beta.txt", "beta\nmore\n");
    let repo = Repo::open(&lab.work).expect("reopen after beta advanced");
    let alpha = repo.resolve_commit("feat/alpha").expect("alpha tip");
    let before = release_parents(&lab, "release/2026-08-04");

    let output = knives_release(&lab, &home, &["drop", "feat/beta", "--why", "superseded"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    let after = release_parents(&lab, "release/2026-08-04");
    assert!(
        !after.contains(&released_beta),
        "the ancestor parent survived: {after:?}"
    );
    assert_eq!(after.len(), before.len() - 1, "{before:?} -> {after:?}");
    assert!(
        after.contains(&alpha),
        "the drop removed more than the named member: {after:?}"
    );
}

#[test]
fn an_edit_refuses_when_the_upstream_trunk_cannot_resolve() {
    // Given: a registry whose base names a branch upstream does not have.
    // Edits classify parents against the trunk; guessing with no trunk would
    // let a drop or advance touch the base, which is rebase's domain.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\nbase = \"missing\"\n",
            lab.upstream.display(),
        ),
    )
    .expect("write broken-trunk registry");
    let consumer = tempfile::tempdir().expect("create local consumer");
    std::fs::write(
        home.path().join("local-consumer"),
        consumer.path().display().to_string(),
    )
    .expect("write local consumer fixture path");
    let before = release_parents(&lab, "release/2026-08-04");

    let output = knives_release(&lab, &home, &["include", "feat/alpha"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("cannot resolve")
            && stdout.contains("release edits classify parents against the upstream trunk"),
        "the refusal must name the missing trunk as its reason: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "an edit ran without a resolvable trunk"
    );
}

#[test]
fn a_drop_without_a_why_is_a_usage_error() {
    // Dropping shipped content without a reason is how a release becomes
    // unexplainable later; the parser refuses rather than defaulting one in.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);

    let output = knives_release(&lab, &home, &["drop", "feat/alpha"]);

    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--why"),
        "{output:?}"
    );
}

#[test]
fn a_drop_whose_why_holds_no_reason_is_a_usage_error_and_writes_nothing() {
    // Given: a release cut from alpha and beta.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, "release/2026-08-04");
    let parents = release_parents(&lab, "release/2026-08-04");
    let ledger = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"));
    let entries = ledger.read().expect("read ledger").entries;
    let operations = operation_ids(&lab.work);

    for blank in ["", "   "] {
        // When: beta is dropped with a why that is empty or only whitespace.
        let output = knives_release(&lab, &home, &["drop", "feat/beta", "--why", blank]);

        // Then: a usage error that names --why, and nothing is written: the
        // ledger, the release and the operation log are as they were.
        assert_eq!(output.status.code(), Some(2), "{blank:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--why")
                && stderr.contains("a why must hold a reason, not be empty or only whitespace"),
            "{blank:?}: {stderr}"
        );
        assert_eq!(
            ledger.read().expect("reread ledger").entries,
            entries,
            "{blank:?}"
        );
        assert_eq!(commit_at(&lab, "release/2026-08-04"), cut, "{blank:?}");
        assert_eq!(
            release_parents(&lab, "release/2026-08-04"),
            parents,
            "{blank:?}"
        );
        assert_eq!(operation_ids(&lab.work), operations, "{blank:?}");
    }

    // When (control): the same drop with a reason.
    let stdout = drop_beta(&lab, &home);

    // Then: beta's parent leaves, and the reason is recorded with the drop.
    assert!(stdout.contains("dropped feat/beta: not ready"), "{stdout}");
    assert_eq!(
        release_parents(&lab, "release/2026-08-04").len(),
        parents.len() - 1
    );
    let recorded = ledger.read().expect("read ledger after the drop").entries;
    assert!(
        recorded
            .iter()
            .any(|entry| entry.text.contains("dropped feat/beta: not ready")),
        "{recorded:?}"
    );
}

#[test]
fn include_by_commit_id_adds_that_exact_parent() {
    // A commit that no bookmark names is still includable by id.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    lab.branch("feat/loose", "loose.txt", "loose\n");
    let loose = commit_at(&lab, "feat/loose");
    lab.jj_work(["bookmark", "forget", "feat/loose"]);
    let before = release_parents(&lab, "release/2026-08-04");

    let output = knives_release(&lab, &home, &["include", loose.as_str()]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    let after = release_parents(&lab, "release/2026-08-04");
    assert!(
        after.contains(&loose),
        "the raw commit id was not added as a parent: {after:?}"
    );
    assert_eq!(after.len(), before.len() + 1, "{before:?} -> {after:?}");
    assert_eq!(
        file_at_revision(&lab, "release/2026-08-04", "loose.txt"),
        "loose\n"
    );
}

#[test]
fn include_of_content_reachable_through_another_parent_reports_the_carrier() {
    // Given: beta stacked on alpha, alpha's own parent dropped. Alpha's content
    // still ships through beta's history, but membership is the parent set, so
    // include says which situation holds instead of pretending it happened.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["new", "feat/alpha", "-m", "stacked work"]);
    std::fs::write(lab.work.join("beta.txt"), "beta\n").expect("write beta");
    lab.jj_work(["bookmark", "create", "feat/beta", "-r", "@"]);
    lab.jj_work(["new"]);
    let (home, _consumer) = home_after_first_cut(&lab);
    let dropped = knives_release(
        &lab,
        &home,
        &["drop", "feat/alpha", "--why", "beta carries it"],
    );
    assert!(dropped.status.success(), "{dropped:?}");
    let before = release_parents(&lab, "release/2026-08-04");
    let before_commit = commit_at(&lab, "release/2026-08-04");

    let output = knives_release(&lab, &home, &["include", "feat/alpha"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(
        stdout.contains("through another parent's history"),
        "{stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "include mutated the release for content it does not carry"
    );
    assert_eq!(
        commit_at(&lab, "release/2026-08-04"),
        before_commit,
        "a reported non-include rewrote the release"
    );
}

#[test]
fn a_member_landed_upstream_by_merge_commit_can_still_be_dropped() {
    // Given: a released member whose pull merged upstream WITH A MERGE COMMIT,
    // so its tip is now reachable from the trunk. Every parent is a member —
    // the base is never one — so landing must not dead-end the post-merge
    // `drop`, and the drop must say the release itself no longer carries it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let alpha = commit_at(&lab, "feat/alpha");
    let beta = commit_at(&lab, "feat/beta");
    lab.publish_pull("feat/alpha", 7);
    lab.merge_pull_with_merge_commit(7);
    assert!(
        Repo::open(&lab.work)
            .expect("open after merge")
            .is_ancestor(&alpha, &commit_at(&lab, "main@upstream"))
            .expect("ancestry answerable"),
        "fixture must land alpha in the trunk by merge commit"
    );

    // When: the landed member is dropped.
    let output = knives_release(
        &lab,
        &home,
        &["drop", "feat/alpha", "--why", "merged upstream"],
    );

    // Then: it leaves; the other member stays; and because no remaining member
    // reaches alpha's content, the loss is stated.
    assert!(
        output.status.success(),
        "dropping a landed member dead-ended: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("no remaining member carries feat/alpha's content"),
        "{stdout}"
    );
    let parents = release_parents(&lab, "release/2026-08-04");
    assert!(
        !parents.contains(&alpha),
        "landed alpha survived: {parents:?}"
    );
    assert_eq!(parents, vec![beta], "only beta expected: {parents:?}");
}

#[test]
fn a_drop_whose_content_survives_through_another_member_stays_quiet() {
    // Given: beta stacked on alpha, both members. Dropping alpha loses nothing:
    // beta's ancestry still carries it, and saying otherwise would train people
    // to ignore the loss warning.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["new", "feat/alpha", "-m", "stacked work"]);
    std::fs::write(lab.work.join("beta.txt"), "beta\n").expect("write beta");
    lab.jj_work(["bookmark", "create", "feat/beta", "-r", "@"]);
    lab.jj_work(["new"]);
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");

    let output = knives_release(
        &lab,
        &home,
        &["drop", "feat/alpha", "--why", "beta carries it"],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(
        !stdout.contains("loses it"),
        "content survives through beta; no loss to report: {stdout}"
    );
    let parents = release_parents(&lab, "release/2026-08-04");
    assert_eq!(parents, vec![commit_at(&lab, "feat/beta")], "{parents:?}");
}

#[test]
fn an_edit_before_any_cut_says_to_cut_one_first() {
    // Given: branches and no release at all. Membership is a release's parent
    // set, so there is nothing to edit yet, and an include that invented a
    // release would ship a composition that never passed the cut's gates.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);

    let output = knives_release(&lab, &home, &["include", "feat/alpha"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("no release to edit; cut one first"),
        "{stdout}"
    );
    let tips = Repo::open(&lab.work)
        .expect("open after the refusal")
        .bookmark_tips()
        .expect("read bookmark tips");
    assert!(
        !tips
            .keys()
            .any(|reference| reference.branch().as_str().starts_with("release/")),
        "an edit invented a release: {tips:?}"
    );
}

#[test]
fn an_edit_refuses_when_every_pin_of_the_release_is_frozen() {
    // Given: a dated release whose only consumer pins it by revision. Editing
    // it in place reaches nobody, exactly as a rebase would not, so the edit is
    // refused in favour of the one remedy that reaches consumers: a new dated
    // cut. Editing anyway would report a change nothing consumes.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let (home, _consumer) = release_test_home_pinned(
        &lab,
        "rev = \"release/2026-08-03\"",
        "rev = \"release/2026-08-04\"",
    );
    let before = release_parents(&lab, release);

    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("frozen") && stdout.contains("cut a new dated release"),
        "frozen-pin guidance missing: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, release),
        before,
        "a release no pin follows was edited in place"
    );
}

#[test]
fn a_pin_frozen_on_an_older_release_does_not_refuse_editing_the_release_in_hand() {
    // Given: the consumer sits frozen on release/2026-08-03 - the pin is the
    // older cut's, not the release in hand's. Editing release/2026-08-04 reaches
    // that consumer neither way, so it must not block the edit: judged over every
    // pin, one frozen consumer made every include, drop and advance refuse - on
    // the pushed release and on a brand-new unpinned cut alike.
    let lab = Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(release, "feat/alpha", "feat/beta");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let (home, _consumer) = release_test_home_pinned(
        &lab,
        "rev = \"release/2026-08-02\"",
        "rev = \"release/2026-08-03\"",
    );
    let before = release_parents(&lab, release).len();

    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "an edit was refused for a pin of another release: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("included feat/gamma"), "{stdout}");
    assert_eq!(release_parents(&lab, release).len(), before + 1);
}

#[test]
fn include_refuses_the_trunk_because_it_is_never_a_member() {
    // Given: a cut, and an upstream trunk that has moved past it. A release is
    // a flat merge of feature and fix branches; upstream enters through the
    // members' bases, never as a parent.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.advance_upstream("upstream advance\n");
    let before = release_parents(&lab, "release/2026-08-04");

    let output = knives_release(&lab, &home, &["include", "main@upstream"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("not a feature or fix branch"),
        "the refusal must state the model: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04"),
        before,
        "including the trunk made it a parent"
    );
}

#[test]
fn an_edit_refuses_a_release_held_only_as_a_remote_ref() {
    // Given: a cut pushed to origin whose local bookmark is gone — the state a
    // fetch of somebody else's cut leaves, because jj creates no local bookmark
    // for an untracked remote one. An edit moves a local bookmark, and jj
    // rejects `name@remote` as a bookmark name, so without a gate the duplicate
    // is made and described before the move fails.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.push_branch("release/2026-08-04");
    lab.jj_work(["bookmark", "forget", "release/2026-08-04"]);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let before = release_parents(&lab, "release/2026-08-04@origin");

    let output = knives_release(&lab, &home, &["include", "feat/beta"]);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains("jj bookmark track release/2026-08-04@origin"),
        "the refusal must say how to get a local bookmark to edit: {stdout}"
    );
    assert_eq!(
        release_parents(&lab, "release/2026-08-04@origin"),
        before,
        "the remote-only release was edited anyway"
    );
}

/// `knives --json audit demo --no-github`, parsed. The release homes name an
/// unreachable origin so consumer pins match it; the audit reads live remote
/// refs first and reports nothing else when they fail, so it runs against the
/// lab's own origin, with the same ledger.
fn audit_report(lab: &Lab, home: &tempfile::TempDir) -> serde_json::Value {
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"{}\"\n",
            lab.upstream.display(),
            lab.temp_origin().display(),
        ),
    )
    .expect("point the registry at the lab's origin");
    let output = lab::knives(lab, home, &["--json", "audit", "demo", "--no-github"]);
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "audit emits JSON ({error}): {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
    assert_eq!(
        report["problems"],
        serde_json::json!(["open pull-head reconciliation was skipped (--no-github)"]),
        "the audit must have read everything but pull heads: {report}"
    );
    report
}

/// The audit findings of `kind`.
fn findings<'a>(report: &'a serde_json::Value, kind: &str) -> Vec<&'a serde_json::Value> {
    report["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter(|finding| finding["kind"] == kind)
        .collect()
}

/// Whether `commit` is still a visible commit of the work checkout.
fn is_visible(lab: &Lab, commit: &knives::ids::CommitId) -> bool {
    knives::jj::commits_matching(&lab.work, "all()")
        .expect("list visible commits")
        .contains(commit)
}

/// Drop beta from a release cut from alpha and beta, asserting the drop
/// worked; its stdout.
fn drop_beta(lab: &Lab, home: &tempfile::TempDir) -> String {
    let output = knives_release(lab, home, &["drop", "feat/beta", "--why", "not ready"]);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "drop failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

/// A lab with alpha and beta, cut as release/2026-08-04.
fn two_branch_cut() -> (Lab, tempfile::TempDir, std::path::PathBuf) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, consumer) = home_after_first_cut(&lab);
    (lab, home, consumer)
}

#[test]
fn a_dropped_release_audits_clean_and_leaves_no_anonymous_head() {
    // Given: a release cut from alpha and beta, then beta dropped. The drop
    // writes a new commit under the name, so the cut event no longer names
    // the release, and the cut commit it replaced has nothing left on it.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, "release/2026-08-04");
    let dropped = drop_beta(&lab, &home);
    let edited = commit_at(&lab, "release/2026-08-04");

    // When: the fork is audited.
    let report = audit_report(&lab, &home);

    // Then: the release is exactly what knives wrote, so it is not drift; the
    // replaced cut is abandoned, so it is no anonymous head; and the edit event
    // names the new commit's change id beside its commit id, as a cut does.
    assert!(findings(&report, "release-drift").is_empty(), "{report}");
    assert!(findings(&report, "orphan-commit").is_empty(), "{report}");
    assert!(!is_visible(&lab, &cut), "the replaced cut is still visible");
    assert!(
        dropped.contains(&format!(
            "demo: abandoned {}, the release/2026-08-04 commit this write replaced",
            cut.short()
        )),
        "{dropped}"
    );
    let change = Repo::open(&lab.work)
        .expect("open")
        .change_id_of(edited.as_str())
        .expect("change id of the edited release");
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    let event = entries
        .iter()
        .rev()
        .find(|entry| entry.text.starts_with("edited release/2026-08-04"))
        .unwrap_or_else(|| panic!("no edit event: {entries:?}"));
    assert!(
        event.text.starts_with(&format!(
            "edited release/2026-08-04 as {} (change {}) with 1 parent(s): dropped feat/beta",
            edited.short(),
            change.short()
        )),
        "{}",
        event.text
    );
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(edited.as_str())
    );
}

#[test]
fn a_release_moved_by_hand_after_a_drop_is_still_drift() {
    // Given: a cut, a drop, then the release bookmark moved sideways by hand.
    let (lab, home, _consumer) = two_branch_cut();
    drop_beta(&lab, &home);
    let edited = commit_at(&lab, "release/2026-08-04");
    knives::jj::set_bookmark_anywhere(
        knives::jj::Writing::Now(&lab.work),
        "release/2026-08-04",
        "feat/alpha",
    )
    .expect("move the release sideways");
    lab.jj_work(["workspace", "update-stale"]);

    // When: the fork is audited.
    let report = audit_report(&lab, &home);

    // Then: the release is neither the cut nor the edit knives wrote: drift,
    // held against the edit.
    let drift = findings(&report, "release-drift");
    assert_eq!(drift.len(), 1, "{report}");
    assert_eq!(
        drift[0]["detail"],
        format!(
            "local release/2026-08-04 is at {} but its newest recorded edit names {}",
            commit_at(&lab, "feat/alpha").short(),
            edited.short()
        ),
        "{report}"
    );
}

#[test]
fn a_local_release_moved_back_to_the_cut_after_a_drop_is_drift() {
    // Given: a cut, a drop, then the drop undone: the local name is back at
    // the cut while the ledger's newest record is the edit.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, "release/2026-08-04");
    drop_beta(&lab, &home);
    let edited = commit_at(&lab, "release/2026-08-04");
    lab.jj_work(["undo"]);
    assert_eq!(commit_at(&lab, "release/2026-08-04"), cut);

    // When: the fork is audited.
    let report = audit_report(&lab, &home);

    // Then: drift, held against the edit.
    let drift = findings(&report, "release-drift");
    assert_eq!(drift.len(), 1, "{report}");
    assert_eq!(
        drift[0]["detail"],
        format!(
            "local release/2026-08-04 is at {} but its newest recorded edit names {}",
            cut.short(),
            edited.short()
        ),
        "{report}"
    );
}

#[test]
fn a_re_signed_edit_is_a_note_and_a_changed_tree_is_drift() {
    // Given: a cut and a drop, then the release rewritten the way `jj sign`
    // rewrites it: a new commit id, the same change, parents and tree.
    let (lab, home, _consumer) = two_branch_cut();
    drop_beta(&lab, &home);
    let edited = commit_at(&lab, "release/2026-08-04");
    lab.jj_work([
        "metaedit",
        "--force-rewrite",
        "--ignore-immutable",
        "-r",
        "release/2026-08-04",
    ]);
    let rewritten = commit_at(&lab, "release/2026-08-04");
    assert_ne!(rewritten, edited, "the metaedit made no new commit");

    // When: the fork is audited.
    let report = audit_report(&lab, &home);

    // Then: it is the same release as knives wrote it, said in a note.
    assert!(findings(&report, "release-drift").is_empty(), "{report}");
    assert!(
        report["notes"]
            .as_array()
            .expect("notes")
            .iter()
            .any(|note| note
                == &format!(
                    "local release/2026-08-04 is at {}, the recorded edit {} re-signed or \
                     metaedited (same change, parents and tree)",
                    rewritten.short(),
                    edited.short()
                )),
        "{report}"
    );

    // And when: the release's content then changes in place, same change id.
    lab.jj_work(["edit", "release/2026-08-04"]);
    std::fs::write(lab.work.join("alpha.txt"), "changed by hand\n").expect("edit the release");
    lab.jj_work(["new"]);
    let report = audit_report(&lab, &home);

    // Then: that is drift.
    assert_eq!(findings(&report, "release-drift").len(), 1, "{report}");
}

#[test]
fn a_drop_keeps_the_replaced_cut_while_another_bookmark_names_it() {
    // Given: a cut with a second bookmark on it, then a drop.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.jj_work(["bookmark", "create", "keep/cut", "-r", cut.as_str()]);

    // When: beta is dropped.
    let dropped = drop_beta(&lab, &home);

    // Then: the replaced cut stays, still named by the other bookmark, and
    // the drop says why.
    assert!(is_visible(&lab, &cut), "a bookmarked cut was abandoned");
    assert_eq!(commit_at(&lab, "keep/cut"), cut);
    assert!(
        dropped.contains(&format!(
            "demo: note: kept {}, the release/2026-08-04 commit this write replaced: \
             bookmark keep/cut points at it",
            cut.short()
        )),
        "{dropped}"
    );
}

#[test]
fn a_published_cut_edited_then_pushed_leaves_no_anonymous_head() {
    // Given: a cut pushed to origin, then a drop. The cut's tracked ref on the
    // publish remote is the position the next push replaces.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.push_branch("release/2026-08-04");

    // When: beta is dropped, then the edit is pushed.
    drop_beta(&lab, &home);
    assert!(!is_visible(&lab, &cut), "the published cut stayed visible");
    assert_eq!(
        commit_at(&lab, "release/2026-08-04@origin"),
        cut,
        "the remote ref moved before any push"
    );
    // The publish remote still at the cut is knives' own write, not drift.
    let unpushed = audit_report(&lab, &home);
    assert!(
        findings(&unpushed, "release-drift").is_empty(),
        "{unpushed}"
    );
    assert!(
        findings(&unpushed, "orphan-commit").is_empty(),
        "{unpushed}"
    );
    assert!(
        unpushed["notes"]
            .as_array()
            .expect("notes")
            .iter()
            .any(|note| note
                == &format!(
                    "publish remote release/2026-08-04 is at {}, the earlier recorded cut {}; \
                     the newest recorded edit names {}",
                    cut.short(),
                    cut.short(),
                    commit_at(&lab, "release/2026-08-04").short()
                )),
        "{unpushed}"
    );
    lab.push_branch("release/2026-08-04");

    // Then: the audit finds the pushed edit is knives' own and the old cut is
    // no anonymous head.
    let report = audit_report(&lab, &home);
    assert!(findings(&report, "release-drift").is_empty(), "{report}");
    assert!(findings(&report, "orphan-commit").is_empty(), "{report}");
}

/// `jj <args>` in the work checkout with the lab's identity, run to completion
/// whatever its exit.
fn jj_in_work(lab: &Lab, args: &[&str]) -> std::process::Output {
    std::process::Command::new("jj")
        .args(args)
        .current_dir(&lab.work)
        .env("JJ_USER", "Knives Lab")
        .env("JJ_EMAIL", "knives-lab@example.test")
        .output()
        .expect("run jj")
}

#[test]
fn a_working_copy_that_sits_on_the_release_keeps_the_replaced_cut_and_stays_fresh() {
    // Given: the work checkout's working copy sitting, empty, on the cut, with
    // a file jj has not snapshotted yet.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.jj_work(["new", "release/2026-08-04"]);
    std::fs::write(lab.work.join("unsnapshotted.txt"), "mine\n").expect("write a file");

    // When: beta is dropped.
    let dropped = drop_beta(&lab, &home);

    // Then: the cut stays under the working copy, the drop says why, and the
    // workspace is not stale: the next jj command snapshots the file in place.
    assert!(
        is_visible(&lab, &cut),
        "the cut the working copy sits on was abandoned"
    );
    assert!(
        dropped.contains(&format!(
            "demo: note: kept {}, the release/2026-08-04",
            cut.short()
        )) && dropped.contains("the working copy of default"),
        "{dropped}"
    );
    let status = jj_in_work(&lab, &["status"]);
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(
        String::from_utf8_lossy(&status.stdout).contains("unsnapshotted.txt"),
        "{}",
        String::from_utf8_lossy(&status.stdout)
    );
    assert!(lab.work.join("unsnapshotted.txt").exists());
    assert!(
        lab.work.join("beta.txt").exists(),
        "the cut's content left disk"
    );
    assert_eq!(
        knives::jj::commits_matching(&lab.work, "@-").expect("parent of @"),
        [cut]
    );
    let report = audit_report(&lab, &home);
    assert!(findings(&report, "orphan-commit").is_empty(), "{report}");
}

/// A cut kept by a working copy that sits on it at the drop, then left behind when the
/// working copy moves onto the new release: an anonymous head until the next
/// release write. Returns the lab, its home and the kept cut.
fn cut_left_behind_by_a_working_copy_that_moved_on()
-> (Lab, tempfile::TempDir, knives::ids::CommitId) {
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.jj_work(["new", "release/2026-08-04"]);
    drop_beta(&lab, &home);
    lab.jj_work(["new", "release/2026-08-04"]);
    assert!(
        is_visible(&lab, &cut),
        "the cut the working copy sat on was not kept"
    );
    let report = audit_report(&lab, &home);
    assert_eq!(
        findings(&report, "orphan-commit").len(),
        1,
        "the left-behind cut is no anonymous head: {report}"
    );
    (lab, home, cut)
}

#[test]
fn the_sweep_keeps_a_left_behind_cut_a_bookmark_or_another_remote_ref_names() {
    for named_by in ["bookmark", "remote ref"] {
        // Given: a left-behind cut named by another bookmark, or by a remote
        // ref of another name.
        let (lab, home, cut) = cut_left_behind_by_a_working_copy_that_moved_on();
        lab.jj_work(["bookmark", "create", "keep/cut", "-r", cut.as_str()]);
        if named_by == "remote ref" {
            lab.push_branch("keep/cut");
            lab.jj_work(["bookmark", "forget", "keep/cut"]);
        }
        lab.branch("feat/gamma", "gamma.txt", "gamma\n");

        // When: the release is edited again.
        let output = knives_release(&lab, &home, &["include", "feat/gamma"]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{named_by}: {stdout}");

        // Then: the cut stays.
        assert!(is_visible(&lab, &cut), "{named_by}: a named cut was swept");
        assert!(
            !stdout.contains("an earlier release/2026-08-04 commit"),
            "{named_by}: {stdout}"
        );
    }
}

#[test]
fn the_next_edit_abandons_a_cut_a_working_copy_left_behind() {
    // Given: a cut kept for a working copy that sat on it and has since moved on.
    let (lab, home, cut) = cut_left_behind_by_a_working_copy_that_moved_on();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");

    // When: the release is edited again.
    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");

    // Then: the left-behind cut is abandoned, said so, and no orphan remains.
    assert!(
        !is_visible(&lab, &cut),
        "the left-behind cut is still visible"
    );
    assert!(
        stdout.contains(&format!(
            "demo: abandoned {}, an earlier release/2026-08-04 commit nothing rests on any more",
            cut.short()
        )),
        "{stdout}"
    );
    let report = audit_report(&lab, &home);
    assert!(findings(&report, "orphan-commit").is_empty(), "{report}");
}

#[test]
fn the_next_cut_abandons_a_cut_a_working_copy_left_behind() {
    // Given: a cut kept for a working copy that sat on it and has since moved on.
    let (lab, home, cut) = cut_left_behind_by_a_working_copy_that_moved_on();
    lab.jj_work(["new", "main"]);

    // When: the next cut reaps the old name.
    let (output, _) =
        lab::knives_release_naming_each_drop(&lab, &home, &["cut", "release/2026-08-05"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");

    // Then: the reap also abandons the left-behind cut of the reaped name.
    assert!(
        !is_visible(&lab, &cut),
        "the left-behind cut is still visible"
    );
    assert!(
        stdout.contains(&format!(
            "demo: abandoned {}, an earlier release/2026-08-04 commit nothing rests on any more",
            cut.short()
        )),
        "{stdout}"
    );
    let report = audit_report(&lab, &home);
    assert!(findings(&report, "orphan-commit").is_empty(), "{report}");
}

#[test]
fn a_drop_keeps_the_replaced_cut_while_work_rests_on_it() {
    // Given: a commit with work on top of the cut.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.jj_work(["new", "release/2026-08-04", "-m", "work on the release"]);
    std::fs::write(lab.work.join("work.txt"), "work\n").expect("write work");
    lab.jj_work(["new"]);

    // When: beta is dropped.
    let dropped = drop_beta(&lab, &home);

    // Then: the cut and the work on it stay.
    assert!(
        is_visible(&lab, &cut),
        "a cut with work on it was abandoned"
    );
    assert!(
        dropped.contains(&format!(
            "demo: note: kept {}, the release/2026-08-04",
            cut.short()
        )) && dropped.contains("it has descendants"),
        "{dropped}"
    );
}

#[test]
fn a_drop_keeps_the_replaced_cut_while_an_untracked_publish_ref_names_it() {
    // Given: a published cut whose remote ref is not tracked: someone else's
    // position, not the one this checkout's next push replaces.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.push_branch("release/2026-08-04");
    lab.jj_work(["bookmark", "untrack", "release/2026-08-04@origin"]);

    // When: beta is dropped.
    let dropped = drop_beta(&lab, &home);

    // Then: the cut stays, named by that ref.
    assert!(
        is_visible(&lab, &cut),
        "a cut an untracked ref names was abandoned"
    );
    assert!(
        dropped.contains(&format!(
            "demo: note: kept {}, the release/2026-08-04",
            cut.short()
        )) && dropped.contains("release/2026-08-04@origin names it"),
        "{dropped}"
    );
}

/// How a release is marked published in the tests below.
#[derive(Clone, Copy, Debug)]
enum Published {
    /// A tag names the release commit, as a forge release leaves one.
    Tag,
    /// A `record:` note on the release names its commit.
    RecordNote,
}

/// A pushed cut of alpha and beta, marked published, and `feat/gamma` ready to
/// include. Returns the lab, its home and the published commit.
fn published_cut(published: Published) -> (Lab, tempfile::TempDir, knives::ids::CommitId) {
    let (lab, home, _consumer) = two_branch_cut();
    lab.push_branch("release/2026-08-04");
    let cut = commit_at(&lab, "release/2026-08-04");
    match published {
        Published::Tag => lab.jj_work(["tag", "set", "v1.0.0", "-r", "release/2026-08-04"]),
        Published::RecordNote => {
            let noted = lab::knives(
                &lab,
                &home,
                &[
                    "notch",
                    "release/2026-08-04",
                    "-m",
                    "record: published as v1.0.0",
                    "--evidence",
                    cut.as_str(),
                    "--repo",
                    "demo",
                ],
            );
            assert!(noted.status.success(), "{noted:?}");
        }
    }
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    (lab, home, cut)
}

/// What the published-release refusal and the identical-cut note say marks it.
fn published_evidence(published: Published, cut: &knives::ids::CommitId) -> String {
    match published {
        Published::Tag => format!("tag v1.0.0 names {}", cut.short()),
        Published::RecordNote => format!("a record: published note names {}", cut.short()),
    }
}

#[test]
fn an_edit_refuses_to_move_a_published_release() {
    for published in [Published::Tag, Published::RecordNote] {
        // Given: a published release in hand.
        let (lab, home, cut) = published_cut(published);

        // When: it is edited.
        let output = knives_release(&lab, &home, &["include", "feat/gamma"]);

        // Then: refused, saying what marks it published and the way forward;
        // its bookmark stays where it was published.
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(3), "{published:?}: {stdout}");
        assert!(
            stdout.contains(&format!(
                "demo: release/2026-08-04 is published ({}); editing it would move a published \
                 release: cut a new dated release first, then edit that\n",
                published_evidence(published, &cut)
            )),
            "{published:?}: {stdout}"
        );
        assert_eq!(commit_at(&lab, "release/2026-08-04"), cut, "{published:?}");
    }
}

#[test]
fn a_published_release_is_cut_identical_under_a_new_name_which_the_edit_then_moves() {
    for published in [Published::Tag, Published::RecordNote] {
        // Given: a published release in hand.
        let (lab, home, cut) = published_cut(published);

        // When: a new dated name is cut from it unchanged, then edited.
        let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
        let included = knives_release(&lab, &home, &["include", "feat/gamma"]);

        // Then: the identical cut is allowed and says why; its reap retires the
        // published name locally (the tag keeps a tagged commit); and the edit
        // moves the new name only.
        let next_stdout = String::from_utf8_lossy(&next.stdout);
        assert!(
            next.status.success()
                && next_stdout.contains(&format!(
                    "demo: release/2026-08-05 starts identical to release/2026-08-04@origin ({}); \
                     release/2026-08-04 is published ({}), so this new name is the composition \
                     to edit",
                    cut.short(),
                    published_evidence(published, &cut)
                ))
                && next_stdout.contains("demo: reaped release/2026-08-04 ("),
            "{published:?}: {next_stdout}"
        );
        let included_stdout = String::from_utf8_lossy(&included.stdout);
        assert!(
            included.status.success()
                && included_stdout.contains("demo: release/2026-08-05 now has 3 parent(s)"),
            "{published:?}: {included_stdout}"
        );
        if matches!(published, Published::Tag) {
            assert_eq!(commit_at(&lab, "v1.0.0"), cut, "{published:?}");
        }
    }
}

#[test]
fn a_release_published_only_at_its_pushed_position_is_refused() {
    // Given: a pushed cut, tagged only as pushed, then the local name moved by
    // an edit before the tag appeared.
    let (lab, home, _consumer) = two_branch_cut();
    lab.push_branch("release/2026-08-04");
    let pushed = commit_at(&lab, "release/2026-08-04");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(included.status.success(), "{included:?}");
    lab.jj_work(["tag", "set", "v1.0.0", "-r", pushed.as_str()]);
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let local = commit_at(&lab, "release/2026-08-04");

    // When: edited again.
    let output = knives_release(&lab, &home, &["include", "feat/delta"]);

    // Then: refused for the published position, and nothing moves.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "release/2026-08-04 is published (tag v1.0.0 names {})",
            pushed.short()
        )),
        "{stdout}"
    );
    assert_eq!(commit_at(&lab, "release/2026-08-04"), local);
}

#[test]
fn a_record_note_that_does_not_mark_this_commit_published_does_not_block_an_edit() {
    // Given: a `record: published` note naming an older commit, and a
    // `record:` row of another kind naming the release in hand.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, "release/2026-08-04");
    for (text, evidence) in [
        (
            "record: published as v0.9.0",
            "0123456789abcdef0123456789abcdef01234567",
        ),
        ("record: drop sweep verdict, carried", cut.as_str()),
    ] {
        let noted = lab::knives(
            &lab,
            &home,
            &[
                "notch",
                "release/2026-08-04",
                "-m",
                text,
                "--evidence",
                evidence,
                "--repo",
                "demo",
            ],
        );
        assert!(noted.status.success(), "{noted:?}");
    }
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");

    // When: edited.
    let output = knives_release(&lab, &home, &["include", "feat/gamma"]);

    // Then: the edit goes ahead.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("release/2026-08-04 now has 3 parent(s)"),
        "{stdout}"
    );
}
