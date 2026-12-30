//! The jj layer's answers, read from a real repository.
//!
//! Workspaces resolve to their repo and attribute their moves; a local branch is
//! ahead of, behind or diverged from origin; ancestry answers both ways; a trunk
//! a branch merged into itself is not a merge the branch carries; carriers
//! exclude release cuts, git-tracking refs and fetched pull heads; bookmark tips
//! keep local and remote distinct; divergence is reported once per rewrite and
//! only where a live head vouches for it; refs and changed files read without
//! snapshotting; a release write moves no other agent's working copy and is
//! refused with no parents; a commit's message is rewritten with its tree,
//! conflicts included, its parents and its change kept, and refused where a
//! tag pins it.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::commands::status::{self, OriginRelation};
use knives::config::Registry;
use knives::ids::{BookmarkRef, BranchName, CommitId, ReleaseScheme, RemoteName, WorkspaceName};
use knives::jj::{
    Repo, changed_files, changed_files_between, diff_git, file_text, pull_heads, remote_refs,
};
use lab::{Lab, lab_entry, operation_ids};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

fn relation_to_origin(lab: &lab::Lab) -> Result<Option<OriginRelation>, knives::jj::JjError> {
    let repo = Repo::open(&lab.work).expect("open");
    let branch = BranchName::new("feat/alpha");
    let tip = repo.resolve_commit(branch.as_str()).expect("local tip");
    let origin_tip = repo
        .resolve_commit("feat/alpha@origin")
        .expect("origin tip");

    status::phases::relation_to_origin(&repo, &tip, Some(&origin_tip))
}

#[test]
fn a_jj_workspace_beside_a_registered_repo_resolves_that_repo() {
    let lab = Lab::new();
    let workspace = lab
        .work
        .parent()
        .expect("workspace parent")
        .join("feature-alpha");
    knives::jj::add_workspace(&lab.work, "feature-alpha", &workspace, "main@upstream")
        .expect("add workspace");
    let registry = Registry {
        repos: BTreeMap::from([("demo".to_owned(), lab_entry(&lab))]),
        ..Registry::default()
    };

    let bound = knives::bind::here(&registry, &workspace)
        .expect("the workspace binds to its checkout's entry");
    assert_eq!(bound.name, knives::ids::RepoName::new("demo"));
    assert_eq!(
        bound.checkout.path,
        lab.work.canonicalize().expect("canonical work")
    );
    let unrelated = tempfile::tempdir().expect("unrelated directory");
    assert_eq!(
        knives::bind::here(&registry, unrelated.path()),
        Err(knives::bind::Unbound::NotInsideARepository)
    );
}

#[test]
fn workspace_activity_attributes_working_copy_moves_to_their_workspace() {
    let lab = Lab::new();
    lab.jj_work(["workspace", "add", "--name", "feat-x", "../feat-x-ws"]);
    let workspace_dir = lab
        .work
        .parent()
        .expect("workspace parent")
        .join("feat-x-ws");
    std::fs::write(workspace_dir.join("w.txt"), "work\n").expect("write workspace content");
    lab.jj_at(&workspace_dir, ["new", "-m", "wip"]);

    let repo = Repo::open(&lab.work).expect("open");
    let wanted = BTreeSet::from([WorkspaceName::new("feat-x")]);
    let activity = repo.workspace_activity(&wanted, 200).expect("walk");

    assert!(
        activity.moves.contains_key(&WorkspaceName::new("feat-x")),
        "was: {activity:?}"
    );
}

#[test]
fn workspace_activity_reports_nothing_for_a_workspace_that_never_moved() {
    let lab = Lab::new();
    let repo = Repo::open(&lab.work).expect("open");
    let wanted = BTreeSet::from([WorkspaceName::new("never-created")]);
    let activity = repo
        .workspace_activity(&wanted, operation_ids(&lab.work).len())
        .expect("walk");

    assert!(activity.moves.is_empty(), "was: {activity:?}");
    assert!(activity.horizon.is_none(), "was: {activity:?}");
}

/// The workspace names the merged view records a Git HEAD for, read through
/// the installed `jj`.
fn git_head_workspaces(lab: &Lab) -> Vec<String> {
    let view = lab.jj_work_output(["debug", "object", "view", "--op", "@"]);
    let start = view
        .find("git_heads:")
        .expect("view dump has a git_heads field");
    let block = &view[start..];
    let block = &block[..block.find("wc_commit_ids").unwrap_or(block.len())];
    block
        .lines()
        .filter_map(|line| line.trim().strip_prefix('"')?.split('"').next())
        .map(ToOwned::to_owned)
        .collect()
}

#[test]
fn reattaching_a_forgotten_workspace_restores_its_recorded_git_head() {
    // Given: a colocated workspace with a recorded Git HEAD, then forgotten.
    // `jj workspace forget` removes the working-copy commit AND the Git HEAD
    // from the view; the directory stays.
    let lab = Lab::new();
    let workspace = lab.work.parent().expect("parent").join("feat-x-ws");
    knives::jj::add_workspace(&lab.work, "feat-x", &workspace, "main@upstream")
        .expect("add workspace");
    let change = lab.revision(&workspace, "@", "change_id");
    assert!(
        git_head_workspaces(&lab).contains(&"feat-x".to_owned()),
        "fixture: the workspace has no recorded Git HEAD to lose"
    );
    lab.jj_work(["workspace", "forget", "feat-x"]);
    assert!(!git_head_workspaces(&lab).contains(&"feat-x".to_owned()));

    // When: knives re-registers it.
    Repo::open(&lab.work)
        .expect("open")
        .reattach_workspace(&workspace, &WorkspaceName::new("feat-x"))
        .expect("reattach");

    // Then: the view has back everything forget removed — the working-copy
    // commit and the Git HEAD. Without the HEAD, jj's next command in a
    // colocated workspace would read HEAD from disk as a move and replace the
    // working-copy commit.
    assert!(
        git_head_workspaces(&lab).contains(&"feat-x".to_owned()),
        "reattach restored the working-copy commit but not the Git HEAD"
    );
    assert_eq!(lab.revision(&workspace, "@", "change_id"), change);
}

#[test]
fn local_commit_after_push_is_ahead_of_origin() {
    // Given: a branch already pushed to origin and one additional local commit.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.push_branch("feat/alpha");
    lab.jj_work(["new", "-r", "feat/alpha", "-m", "local advance"]);
    std::fs::write(lab.work.join("local.txt"), "local\n").expect("write local commit");
    lab.jj_work(["bookmark", "set", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new"]);

    // When: the origin relation is resolved from both tips.
    let relation = relation_to_origin(&lab);

    // Then: origin is the ancestor, so local is ahead.
    assert!(relation.is_ok());
    assert_eq!(
        relation.expect("resolved relation"),
        Some(OriginRelation::Ahead)
    );
}

#[test]
fn origin_commit_after_push_leaves_local_branch_behind() {
    // Given: a branch pushed to origin, then advanced from another clone.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.push_branch("feat/alpha");
    lab.jj_work(["bookmark", "untrack", "feat/alpha", "--remote", "origin"]);
    lab.advance_origin_branch("feat/alpha", "origin advance\n");
    lab.fetch_work();

    // When: the local and fetched origin tips are compared.
    let relation = relation_to_origin(&lab);

    // Then: origin is the descendant, so local is behind.
    assert_eq!(
        relation.expect("resolved relation"),
        Some(OriginRelation::Behind)
    );
}

#[test]
fn rewritten_local_branch_is_diverged_from_origin() {
    // Given: a pushed branch whose local tip was rewritten without updating origin.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "feature.txt", "alpha\n");
    lab.push_branch("feat/alpha");
    lab.rewrite_local_branch("feat/alpha", "rewritten\n");

    // When: the origin relation is resolved from mutually unreachable tips.
    let relation = relation_to_origin(&lab);

    // Then: neither side is announced as behind the other.
    assert!(relation.is_ok());
    assert_eq!(
        relation.expect("resolved relation"),
        Some(OriginRelation::Diverged)
    );
}

#[test]
fn an_unresolvable_origin_tip_returns_an_error() {
    // Given: a real local branch and an origin id the repository cannot resolve.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let repo = Repo::open(&lab.work).expect("open");
    let branch = BranchName::new("feat/alpha");
    let tip = repo.resolve_commit(branch.as_str()).expect("local tip");
    let unresolved = CommitId::new("1111111111111111111111111111111111111111");

    // When: the resolver compares local history to that absent origin tip.
    let error = status::phases::relation_to_origin(&repo, &tip, Some(&unresolved))
        .expect_err("an unresolved origin tip must not become a relation");

    // Then: the caller receives an error to report rather than a history verdict.
    assert!(error.to_string().contains(unresolved.as_str()));
}

#[test]
fn ancestry_is_answered_in_both_directions() {
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let repo = knives::jj::Repo::open(&lab.work).expect("open");
    let tip = repo.resolve_commit("feat/alpha").expect("tip");
    let base = repo.resolve_commit("main").expect("main");

    assert!(repo.is_ancestor(&base, &tip).expect("base is behind tip"));
    assert!(
        !repo
            .is_ancestor(&tip, &base)
            .expect("tip is not behind base")
    );
}

#[test]
fn a_branch_that_merged_the_trunk_into_itself_carries_no_merge() {
    // Given: a branch forked from the trunk that later pulled a newer trunk
    // into itself — the one shape whose merge has a parent the trunk reaches
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.advance_upstream("upstream advance\n");
    lab.jj_work([
        "new",
        "feat/alpha",
        "main@upstream",
        "-m",
        "pull the trunk in",
    ]);
    lab.jj_work(["bookmark", "set", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new"]);
    let repo = Repo::open(&lab.work).expect("open");
    let trunk = repo.resolve_commit("main@upstream").expect("trunk tip");
    let tip = repo.resolve_commit("feat/alpha").expect("branch tip");

    // When: the merges its history carries past the trunk are counted
    let merges = repo
        .merges_between(std::slice::from_ref(&trunk), &tip)
        .expect("merges between the trunk and the branch");

    // Then: none. Only one of that merge's parents is work the trunk lacks,
    // so the branch carries nothing but its own line.
    assert!(
        merges.is_empty(),
        "a branch that merged the trunk into itself was read as carrying a merge: {merges:?}"
    );
}

#[test]
fn a_tip_carried_into_another_branch_is_found() {
    // Given: a maintainer branch built on our branch's tip
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let repo = Repo::open(&lab.work).expect("open");
    let tip = repo.resolve_commit("feat/alpha").expect("tip");
    lab.jj_work(["bookmark", "create", "theirs/rework", "-r", "feat/alpha"]);
    lab.jj_work(["new", "theirs/rework", "-m", "extra work on top"]);
    lab.jj_work(["bookmark", "set", "theirs/rework", "-r", "@"]);

    // When: bookmarks carrying the original tip are listed
    let repo = Repo::open(&lab.work).expect("reopen");
    let carriers = repo
        .branches_containing(&tip, &ReleaseScheme::Dated, "origin")
        .expect("carriers");
    let named: Vec<String> = carriers.iter().map(ToString::to_string).collect();

    // Then: the other branch is included and the branch itself is not
    assert!(
        named.iter().any(|name| name.contains("theirs/rework")),
        "was: {named:?}"
    );
    assert!(
        !named.iter().any(|name| name == "feat/alpha"),
        "a branch does not carry itself: {named:?}"
    );
}

#[test]
fn a_release_cut_is_not_a_carrier_locally_or_at_origin() {
    // Given: a flat release cut that carries our feature branch, then is pushed.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let repo = Repo::open(&lab.work).expect("open");
    let tip = repo.resolve_commit("feat/alpha").expect("tip");
    lab.octopus("release/2026-07-30", "feat/alpha", "feat/beta");
    lab.push_branch("release/2026-07-30");

    // When: carriers of the feature tip are listed.
    let carriers = Repo::open(&lab.work)
        .expect("reopen")
        .branches_containing(&tip, &ReleaseScheme::Dated, "origin")
        .expect("carriers");

    // Then: the release is not reported through either representation we own.
    assert!(
        !carriers.contains(&BookmarkRef::Local(BranchName::new("release/2026-07-30"))),
        "local release was reported: {carriers:?}"
    );
    assert!(
        !carriers.contains(&BookmarkRef::Remote {
            branch: BranchName::new("release/2026-07-30"),
            remote: RemoteName::new("origin"),
        }),
        "origin release was reported: {carriers:?}"
    );
}

#[test]
fn git_tracking_refs_are_not_carriers_but_other_branches_are() {
    // Given: a maintainer branch carrying our tip and jj's matching git-tracking ref.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let repo = Repo::open(&lab.work).expect("open");
    let tip = repo.resolve_commit("feat/alpha").expect("tip");
    lab.jj_work(["bookmark", "create", "theirs/rework", "-r", "feat/alpha"]);
    lab.jj_work(["new", "theirs/rework", "-m", "extra work on top"]);
    lab.jj_work(["bookmark", "set", "theirs/rework", "-r", "@"]);

    // When: carriers of our tip are listed.
    let carriers = Repo::open(&lab.work)
        .expect("reopen")
        .branches_containing(&tip, &ReleaseScheme::Dated, "origin")
        .expect("carriers");

    // Then: the real branch remains useful evidence, but jj's duplicate does not.
    assert!(
        carriers.contains(&BookmarkRef::Local(BranchName::new("theirs/rework"))),
        "the ordinary carrier was lost: {carriers:?}"
    );
    assert!(
        !carriers.iter().any(|reference| {
            matches!(reference, BookmarkRef::Remote { remote, .. } if remote.as_str() == "git")
        }),
        "git-tracking refs were reported: {carriers:?}"
    );
}

#[test]
fn fetched_pull_request_heads_are_not_carriers() {
    // Given: a fetched pull-request head that descends from our branch tip.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let tip = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit("feat/alpha")
        .expect("tip");
    lab.jj_work(["bookmark", "create", "pr-4545", "-r", "feat/alpha"]);
    lab.jj_work(["new", "pr-4545", "-m", "fetched pull head advance"]);
    std::fs::write(lab.work.join("pull-head.txt"), "fetched\n").expect("write pull head");
    lab.jj_work(["bookmark", "set", "pr-4545", "-r", "@"]);
    lab.jj_work(["new"]);

    // When: carriers of the feature tip are listed.
    let carriers = Repo::open(&lab.work)
        .expect("reopen")
        .branches_containing(&tip, &ReleaseScheme::Dated, "origin")
        .expect("carriers");

    // Then: our fetched pull request is not mistaken for someone else's carrier.
    assert!(
        !carriers.contains(&BookmarkRef::Local(BranchName::new("pr-4545"))),
        "fetched pull head was reported: {carriers:?}"
    );
}

#[test]
fn bookmark_tips_keeps_local_and_remote_refs_distinct() {
    // Given: a fork checkout with the same branch name locally and on origin.
    let lab = lab::Lab::new();
    lab.branch("feature", "feature.txt", "original\n");
    lab.push_branch("feature");
    lab.rewrite_local_branch("feature", "rewritten\n");

    // When: typed bookmark tips are read through jj-lib.
    let tips = Repo::open(&lab.work)
        .expect("open repository")
        .bookmark_tips()
        .expect("read tips");

    // Then: the local and remote references remain separate map keys.
    let local = BookmarkRef::Local(BranchName::new("feature"));
    let remote = BookmarkRef::Remote {
        branch: BranchName::new("feature"),
        remote: RemoteName::new("origin"),
    };
    assert_ne!(tips.get(&local), tips.get(&remote));
}

#[test]
fn parents_of_octopus_includes_bookmarks_for_every_parent() {
    // Given: an octopus merge over two labelled branches and main.
    let lab = lab::Lab::new();
    lab.branch("one", "one.txt", "one\n");
    lab.branch("two", "two.txt", "two\n");
    lab.octopus("release", "one", "two");

    // When: its parents are read through jj-lib.
    let parents = Repo::open(&lab.work)
        .expect("open repository")
        .parents_of("release")
        .expect("read parents");

    // Then: every octopus parent retains its bookmark reference.
    assert_eq!(parents.len(), 3);
    assert!(parents.iter().any(|parent| {
        parent
            .bookmarks
            .contains(&BookmarkRef::Local(BranchName::new("one")))
    }));
    assert!(parents.iter().any(|parent| {
        parent
            .bookmarks
            .contains(&BookmarkRef::Local(BranchName::new("two")))
    }));
}

#[test]
fn divergent_changes_reports_both_rewrites_after_fetch() {
    // Given: the same branch rewritten independently in two jj clones.
    let lab = lab::Lab::new();
    lab.branch("feature", "feature.txt", "original\n");
    lab.rewrite_in_both_clones("feature");

    // When: divergence is read through jj-lib after fetching.
    let divergent = Repo::open(&lab.work)
        .expect("open repository")
        .divergent_changes(&std::collections::BTreeSet::new())
        .expect("read divergence");

    // Then: exactly one change has two visible commits.
    assert_eq!(divergent.len(), 2);
    assert_eq!(divergent[0].0, divergent[1].0);
    assert_ne!(divergent[0].1, divergent[1].1);
}

#[test]
fn divergent_changes_reports_copies_buried_under_descendants() {
    // Given: one change as two visible commits, EACH buried under a child, so
    // neither copy is a view head. This is the fleet's dominant shape — a
    // branch advanced past its rewritten ancestor while a remote-pinned chain
    // kept the old copy — and enumerating only head copies missed it (the jj
    // fork carried 74 divergent changes; 35 were reported).
    let lab = lab::Lab::new();
    lab.branch("feature", "feature.txt", "original\n");
    lab.rewrite_in_both_clones("feature");
    // Bury the local rewrite: make the empty working-copy child real so it survives, then
    // bury the fetched rewrite under a child of its own.
    std::fs::write(lab.work.join("local-child.txt"), "local\n").expect("write local child");
    lab.jj_work(["describe", "-m", "child of local rewrite"]);
    lab.jj_work(["new", "feature@origin", "-m", "child of fetched rewrite"]);
    std::fs::write(lab.work.join("fetched-child.txt"), "fetched\n").expect("write fetched child");
    lab.jj_work(["status"]);

    // When: divergence is read through jj-lib.
    let divergent = Repo::open(&lab.work)
        .expect("open repository")
        .divergent_changes(&std::collections::BTreeSet::new())
        .expect("read divergence");

    // Then: the buried pair is still reported.
    assert_eq!(divergent.len(), 2, "{divergent:?}");
    assert_eq!(divergent[0].0, divergent[1].0);
    assert_ne!(divergent[0].1, divergent[1].1);
}

#[test]
fn divergence_pinned_only_by_a_superseded_release_ref_is_not_reported() {
    // Given: one change as two commits, where the old copy's only visibility is a
    // remote-tracking ref we are told to ignore. This is the re-materialized
    // superseded-cut shape: bare `jj git fetch` brings such refs back forever,
    // so the reader must ignore them rather than the graph staying clean.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "feature.txt", "one\n");
    lab.rewrite_in_both_clones("feat/alpha");
    let repo = Repo::open(&lab.work).expect("open");

    // Sanity: unfiltered, the divergence is visible (two commits, one change).
    let unfiltered = repo
        .divergent_changes(&std::collections::BTreeSet::new())
        .expect("divergent unfiltered");
    assert!(
        !unfiltered.is_empty(),
        "fixture failed to create divergence"
    );

    // When: the ref holding the stale copy is ignored.
    let ignored = std::collections::BTreeSet::from([BookmarkRef::Remote {
        branch: BranchName::new("feat/alpha"),
        remote: RemoteName::new("origin"),
    }]);
    let filtered = repo
        .divergent_changes(&ignored)
        .expect("divergent filtered");

    // Then: the finding is gone — the stale copy was visible only through the
    // ignored ref, so nothing else vouches for it.
    assert!(filtered.is_empty(), "still reported: {filtered:?}");
}

#[test]
fn divergence_with_only_ignored_head_keeps_copies_vouched_by_live_heads() {
    // Given: two rewrites of one change, each kept as a non-head ancestor of a
    // live head, plus a third rewrite whose sole head ref is a dated release.
    let lab = Lab::new();
    lab.branch("feat/alpha", "feature.txt", "one\n");
    lab.rewrite_in_both_clones("feat/alpha");

    std::fs::write(lab.work.join("keep-one.txt"), "keep\n").expect("write first child");
    lab.jj_work(["describe", "-m", "keep first rewrite"]);
    lab.jj_work(["new", "feat/alpha@origin", "-m", "keep second rewrite"]);
    std::fs::write(lab.work.join("keep-two.txt"), "keep\n").expect("write second child");
    lab.jj_work(["status"]);

    let status = Command::new("jj")
        .args(["edit", "--ignore-immutable", "feat/alpha"])
        .current_dir(&lab.second)
        .env("JJ_USER", "Knives Lab")
        .env("JJ_EMAIL", "knives-lab@example.test")
        .status()
        .expect("rewrite release head");
    assert!(status.success(), "rewrite release head");
    std::fs::write(lab.second.join("feature.txt"), "third rewrite\n").expect("write third rewrite");
    let status = Command::new("jj")
        .args(["bookmark", "create", "release/2024-01-01", "-r", "@"])
        .current_dir(&lab.second)
        .env("JJ_USER", "Knives Lab")
        .env("JJ_EMAIL", "knives-lab@example.test")
        .status()
        .expect("create release bookmark");
    assert!(status.success(), "create release bookmark");
    let status = Command::new("jj")
        .args([
            "git",
            "push",
            "--remote",
            "origin",
            "--bookmark",
            "release/2024-01-01",
        ])
        .current_dir(&lab.second)
        .env("JJ_USER", "Knives Lab")
        .env("JJ_EMAIL", "knives-lab@example.test")
        .status()
        .expect("push release bookmark");
    assert!(status.success(), "push release bookmark");
    lab.fetch_work();
    lab.jj_work(["bookmark", "forget", "--include-remotes", "feat/alpha"]);
    let repo = Repo::open(&lab.work).expect("open");

    // When: the release ref is ignored.
    let unfiltered = repo
        .divergent_changes(&std::collections::BTreeSet::new())
        .expect("read unfiltered divergence");
    let ignored = std::collections::BTreeSet::from([BookmarkRef::Remote {
        branch: BranchName::new("release/2024-01-01"),
        remote: RemoteName::new("origin"),
    }]);
    let filtered = repo
        .divergent_changes(&ignored)
        .expect("read filtered divergence");

    // Then: the ignored head is excluded but its two live-vouched sibling copies remain.
    assert_eq!(unfiltered.len(), 3, "fixture should expose three copies");
    assert_eq!(
        filtered.len(),
        2,
        "live-vouched copies disappeared: {filtered:?}"
    );
    assert_eq!(filtered[0].0, filtered[1].0);
}

#[test]
fn unrelated_divergence_survives_a_nonempty_ignored_ref_set() {
    // Given: independently rewritten alpha and beta branches.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "one\n");
    lab.rewrite_in_both_clones("feat/alpha");
    lab.branch("feat/beta", "beta.txt", "one\n");
    lab.rewrite_in_both_clones("feat/beta");
    let repo = Repo::open(&lab.work).expect("open");

    // When: only alpha's remote ref is ignored.
    let unfiltered = repo
        .divergent_changes(&std::collections::BTreeSet::new())
        .expect("read unfiltered divergence");
    let ignored = std::collections::BTreeSet::from([BookmarkRef::Remote {
        branch: BranchName::new("feat/alpha"),
        remote: RemoteName::new("origin"),
    }]);
    let filtered = repo
        .divergent_changes(&ignored)
        .expect("read filtered divergence");

    // Then: alpha is suppressed while beta's pair remains reported.
    assert_eq!(unfiltered.len(), 4, "fixture should expose two divergences");
    assert_eq!(
        filtered.len(),
        2,
        "beta divergence disappeared: {filtered:?}"
    );
    assert_eq!(filtered[0].0, filtered[1].0);
}

#[test]
fn pull_heads_reads_local_upstream_pull_refs() {
    // Given: a branch published at an upstream pull-ref namespace.
    let lab = lab::Lab::new();
    lab.branch("feature", "feature.txt", "original\n");
    lab.push_branch("feature");
    lab.publish_pull("feature", 42);

    // When: pull heads are listed through the git transport.
    let heads = pull_heads(
        &lab.work,
        lab.upstream.to_str().expect("utf-8 upstream path"),
    )
    .expect("read pull heads");

    // Then: the pull number maps to its published object id.
    assert!(heads.contains_key(&42));
}

#[test]
fn remote_refs_reads_live_heads_by_pattern() {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.push_branch("feat/alpha");
    let url = lab.temp_origin().display().to_string();

    let refs = remote_refs(&url, &["refs/heads/*"]).expect("ls-remote");

    assert!(refs.contains_key("refs/heads/feat/alpha"));
    let none = remote_refs(&url, &["refs/pull/*/head"]).expect("ls-remote");
    assert!(none.is_empty(), "a path remote has no pull refs");
}

#[test]
fn changed_files_reports_sorted_paths_without_snapshotting_working_copy() {
    // Given: a branch with one changed file and an untouched working copy.
    let lab = lab::Lab::new();
    lab.branch("feature", "feature.txt", "original\n");
    let working_copy_before = lab.revision(&lab.work, "@", "change_id");

    // When: changed paths are requested for the branch revision.
    let files = changed_files(&lab.work, "feature").expect("read changed files");

    // Then: paths are normalized, sorted, and the working copy stays untouched.
    assert_eq!(files, vec!["feature.txt"]);
    assert_eq!(
        lab.revision(&lab.work, "@", "change_id"),
        working_copy_before
    );
}

#[test]
fn changed_files_between_handles_a_branch_behind_advanced_upstream() {
    // Given: a branch whose upstream trunk has advanced since the branch forked.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.advance_upstream("upstream advance\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "main@upstream",
        "-m",
        "merge upstream into branch",
    ]);
    lab.jj_work(["bookmark", "set", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new"]);
    let working_copy_before = lab.revision(&lab.work, "@", "change_id");
    let from = "fork_point(main@upstream | feat/alpha)";

    // When: the branch tree is compared directly with its fork point.
    let files = changed_files_between(&lab.work, from, "feat/alpha").expect("diff branch trees");

    // Then: the branch file is returned without changing the working copy.
    assert_eq!(files, vec!["alpha.txt"]);
    assert_eq!(
        lab.revision(&lab.work, "@", "change_id"),
        working_copy_before
    );
}

#[test]
fn file_text_reads_a_present_path_at_the_upstream_trunk() {
    // Given: a template committed on upstream's trunk.
    let lab = lab::Lab::new();
    lab.upstream_trunk_file(".github/pull_request_template.md", "## Overview\n");

    // When: the path is read at `main@upstream`.
    let text = file_text(
        &lab.work,
        "main@upstream",
        ".github/pull_request_template.md",
    )
    .expect("read a present file");

    // Then: the file's text comes back verbatim.
    assert_eq!(text.as_deref(), Some("## Overview\n"));
}

#[test]
fn file_text_reads_an_absent_path_as_none() {
    // Given: origin's trunk never had the template.
    let lab = lab::Lab::new();
    lab.upstream_trunk_file(".github/pull_request_template.md", "## Overview\n");

    // When: the path is read at `main@origin`.
    let absent = file_text(&lab.work, "main@origin", ".github/pull_request_template.md")
        .expect("a missing path is not an error");

    // Then: absence is `None`, not an error.
    assert_eq!(absent, None);
}

#[test]
fn file_text_at_an_unresolvable_revision_is_an_error() {
    // Given: a revision that names nothing.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.py", "# alpha\n");

    // When: a real path is read there.
    let unresolvable = file_text(&lab.work, "no-such-rev", "alpha.py");

    // Then: the answer is an error; a mistyped trunk must not read as "no file".
    assert!(
        unresolvable.is_err(),
        "a bad revision must not read as absent"
    );
}

#[test]
fn diff_git_writes_headers_and_added_lines_without_context() {
    // Given: a branch adding one file over the trunk.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.py", "# wired for acme-corp's IaC\n");

    // When: the branch is diffed from its fork point with the upstream trunk.
    let diff = diff_git(
        &lab.work,
        "fork_point(main@upstream | feat/alpha)",
        "feat/alpha",
    )
    .expect("diff");

    // Then: the git shape the forbidden scan reads — `+++ b/<path>`, a hunk
    // header, and the added line — and nothing else changes.
    assert!(diff.contains("+++ b/alpha.py"), "was: {diff}");
    assert!(diff.contains("@@ -0,0 +1,1 @@"), "was: {diff}");
    assert!(diff.contains("+# wired for acme-corp's IaC"), "was: {diff}");
    assert_eq!(diff.matches("diff --git").count(), 1, "was: {diff}");
}

#[test]
fn diff_git_reads_a_branch_adding_a_latin_1_file() {
    // Given: a branch adding a file whose bytes are not UTF-8.
    let lab = lab::Lab::new();
    lab.branch_with_bytes("feat/latin", "latin.txt", b"caf\xe9 acme-corp\n");

    // When: the branch is diffed.
    let diff = diff_git(
        &lab.work,
        "fork_point(main@upstream | feat/latin)",
        "feat/latin",
    )
    .expect("a non-UTF-8 file is still a diff");

    // Then: the added line is there, its bad byte a replacement character.
    assert!(diff.contains("+++ b/latin.txt"), "was: {diff}");
    assert!(diff.contains("+caf\u{FFFD} acme-corp"), "was: {diff}");
}

#[test]
fn cutting_a_release_does_not_move_another_agents_working_copy() {
    // Reproduction of a defect found in review. `create_merge` used `jj new`,
    // which moves `@`, so cutting a release moved the working copy of whoever was working in the
    // repo's default workspace on top of the release octopus with their
    // uncommitted edits pending against it. That is verbatim the accident
    // `knives start` exists to prevent, caused by `knives release`.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");

    lab.jj_work(["new", "main", "-m", "SOMEONE ELSE MID-TASK"]);
    std::fs::write(lab.work.join("their-wip.txt"), "in progress\n").expect("write");
    let before = lab.revision(&lab.work, "@", "change_id");

    let alpha =
        knives::ids::CommitId::new(lab.revision(&lab.work, "feat/alpha", "commit_id").trim());
    let beta = knives::ids::CommitId::new(lab.revision(&lab.work, "feat/beta", "commit_id").trim());
    let _ = knives::jj::write_release(
        knives::jj::Writing::Now(&lab.work),
        &knives::jj::ReleaseWrite {
            source: None,
            parents: &[alpha, beta],
            measured: knives::jj::Measured::WithoutCarriers(&[]),
            message: Some("release: test"),
            bookmark: None,
            publish_remote: None,
            earlier: &[],
            operation: "knives: cut release: test",
        },
    )
    .expect("merge");

    let after = lab.revision(&lab.work, "@", "change_id");
    assert_eq!(
        before, after,
        "cutting a release moved someone else's working copy"
    );
    assert!(
        lab.work.join("their-wip.txt").exists(),
        "their uncommitted file vanished"
    );
}

#[test]
fn a_release_write_with_no_parents_is_refused_rather_than_done_in_place() {
    // A caller that computed an empty parent set would report the change it
    // meant to make while the composition stayed exactly as it was.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let source = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit("feat/alpha")
        .expect("resolve alpha");

    let error = knives::jj::write_release(
        knives::jj::Writing::Now(&lab.work),
        &knives::jj::ReleaseWrite {
            source: Some(&source),
            parents: &[],
            measured: knives::jj::Measured::WithoutCarriers(&[]),
            message: None,
            bookmark: None,
            publish_remote: None,
            earlier: &[],
            operation: "knives: an empty edit",
        },
    )
    .expect_err("must refuse");

    assert!(
        error.to_string().contains("destination parent"),
        "the error must say what was missing: {error}"
    );
}

#[test]
fn describing_a_commit_names_the_packed_refs_lock_that_blocks_its_keep_ref() {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["new", "main@origin"]);
    let old = lab::commit_at(&lab, "feat/alpha");
    lab::git_output(&lab.work, ["pack-refs", "--all"]);
    let lock = lab.work.join(".git/packed-refs.lock");
    let held = b"held by the test\n".as_slice();
    std::fs::write(&lock, held).expect("plant the packed ref lock");
    let describe = || {
        knives::jj::describe_commit(
            knives::jj::Writing::Now(&lab.work),
            &old,
            ("revised description", "test description rewrite"),
        )
    };

    let error = describe()
        .expect_err("the keep ref cannot be written")
        .to_string();
    assert!(error.contains("Could not lock packed refs"), "{error}");
    assert_eq!(lab::commit_at(&lab, "feat/alpha"), old);
    assert_eq!(std::fs::read(&lock).expect("packed lock untouched"), held);
    std::fs::remove_file(&lock).expect("remove the test's lock");
    let rewritten = describe().expect("rewrite after releasing the lock");
    assert_ne!(rewritten, old);
    assert_eq!(lab::commit_at(&lab, "feat/alpha"), rewritten);

    let lock = lock.to_str().expect("UTF-8 lock path");
    assert!(
        error.lines().any(|line| {
            line.contains(lock) && line.contains("only if no Git or Jujutsu process uses")
        }),
        "{error}"
    );
}

#[test]
fn a_staged_rebase_names_the_packed_refs_lock_that_blocks_its_commit_write() {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.advance_upstream("new upstream base\n");
    let release = lab::commit_at(&lab, "feat/alpha");
    let onto = lab::commit_at(&lab, "main@upstream");
    lab::git_output(&lab.work, ["pack-refs", "--all"]);
    let lock = lab.work.join(".git/packed-refs.lock");
    let held = b"held by the test\n".as_slice();
    std::fs::write(&lock, held).expect("plant the packed ref lock");
    let rebase = |stage: &mut knives::jj::Stage| {
        stage.rebase_branch_onto((&release, &onto), (None, "test staged rebase"))
    };

    let mut stage = knives::jj::Stage::new(&lab.work);
    let error = rebase(&mut stage)
        .expect_err("the staged rebase cannot write a keep ref")
        .to_string();
    assert!(error.contains("Could not lock packed refs"), "{error}");
    assert!(stage.finish().is_none(), "the failed rebase staged nothing");
    assert_eq!(lab::commit_at(&lab, "feat/alpha"), release);
    assert_eq!(std::fs::read(&lock).expect("packed lock untouched"), held);

    std::fs::remove_file(&lock).expect("remove the test's lock");
    let mut stage = knives::jj::Stage::new(&lab.work);
    rebase(&mut stage).expect("stage the rebase after releasing the lock");
    let rebased = stage.opened().expect("open the staged rebase");
    assert_eq!(
        rebased
            .parent_commits("feat/alpha")
            .expect("rewritten parent"),
        [onto]
    );
    assert_eq!(lab::commit_at(&lab, "feat/alpha"), release);

    let lock = lock.to_str().expect("UTF-8 lock path");
    assert!(
        error.lines().any(|line| {
            line.contains(lock) && line.contains("only if no Git or Jujutsu process uses")
        }),
        "{error}"
    );
}

#[test]
fn the_commit_write_probe_records_nothing_and_leaves_one_commit_however_often_it_runs() {
    // Given: a checkout with a branch, and the keep refs, operations and
    // visible commits it holds.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["new", "main@origin"]);
    let keep_refs = || {
        lab::git_output(
            &lab.work,
            ["for-each-ref", "--format=%(refname)", "refs/jj/keep/"],
        )
    };
    let before = keep_refs();
    let operations = operation_ids(&lab.work);
    let visible = knives::jj::commits_matching(&lab.work, "all()").expect("list visible commits");

    // When: the commit store is probed three times, from three openings.
    for _ in 0..3 {
        Repo::open(&lab.work)
            .expect("open")
            .probe_commit_write()
            .expect("the commit store takes a write");
    }

    // Then: one commit was written, kept by one new keep ref; no operation
    // records it, and no commit became visible.
    let after = keep_refs();
    let added: Vec<&str> = after
        .lines()
        .filter(|kept| !before.lines().any(|known| known == *kept))
        .collect();
    assert_eq!(added.len(), 1, "{added:?}");
    assert_eq!(operation_ids(&lab.work), operations);
    assert_eq!(
        knives::jj::commits_matching(&lab.work, "all()").expect("list visible commits"),
        visible
    );
}

#[test]
fn describing_a_commit_rewrites_its_message_and_nothing_else() {
    // Given: a merge of alpha and beta, each inserting a section above the
    // trunk's `CHANGELOG.md`, which jj leaves conflicted in the shape a
    // release-log union resolves; a bookmark on it, a child of it, and the
    // working copy off it, on the trunk.
    let lab = Lab::new();
    let base = "## [1.0.0]\n- base\n";
    lab.upstream_trunk_file("CHANGELOG.md", base);
    lab.mirror_upstream_trunk_to_origin();
    lab.branch(
        "feat/alpha",
        "CHANGELOG.md",
        &format!("## [1.1.0]\n- alpha\n{base}"),
    );
    lab.branch(
        "feat/beta",
        "CHANGELOG.md",
        &format!("## [1.2.0]\n- beta\n{base}"),
    );
    lab.jj_work(["new", "feat/alpha", "feat/beta", "-m", "release: merge\n"]);
    lab.jj_work(["bookmark", "create", "merge", "-r", "@"]);
    lab.jj_work(["new", "merge", "-m", "a child"]);
    lab.jj_work(["bookmark", "create", "child", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    let opened = Repo::open(&lab.work).expect("open");
    let old = opened.resolve_commit("merge").expect("the merge");
    let conflicted = opened.conflicted_files(old.as_str()).expect("conflicts");
    assert_eq!(conflicted, ["CHANGELOG.md"], "the fixture must conflict");

    // When: its message is rewritten.
    let new = knives::jj::describe_commit(
        knives::jj::Writing::Now(&lab.work),
        &old,
        ("release: merge\n\nby hand", "test"),
    )
    .expect("describe");

    // Then: a new commit with the message, and the old one's tree byte for
    // byte, its conflict unresolved, its parents and its change id.
    let opened = Repo::open(&lab.work).expect("open again");
    assert_ne!(new, old);
    assert_eq!(
        opened.description_of(new.as_str()).expect("message"),
        "release: merge\n\nby hand"
    );
    assert!(opened.same_tree(&old, &new).expect("trees"));
    assert_eq!(
        opened.conflicted_files(new.as_str()).expect("conflicts"),
        conflicted
    );
    assert_eq!(
        opened.parent_commits(new.as_str()).expect("parents"),
        opened.parent_commits(old.as_str()).expect("old parents")
    );
    assert_eq!(
        opened.change_id_of(new.as_str()).expect("change"),
        opened.change_id_of(old.as_str()).expect("old change")
    );
    // And: the bookmark moved to it, the old commit is hidden, and its child
    // now rests on it.
    assert_eq!(opened.resolve_commit("merge").expect("the merge"), new);
    assert!(!opened.is_visible(&old).expect("visibility"));
    assert_eq!(
        opened.parent_commits("child").expect("its parent"),
        std::slice::from_ref(&new)
    );

    // And when: the working copy rests on its child, the rewrite refuses,
    // names the workspace, and moves nothing.
    lab.jj_work(["new", "child"]);
    let refused = knives::jj::describe_commit(
        knives::jj::Writing::Now(&lab.work),
        &new,
        ("release: other", "test"),
    );
    assert!(
        matches!(
            &refused,
            Err(knives::jj::JjError::WorkingCopyAbove { workspaces, .. })
                if workspaces == &["default".to_owned()]
        ),
        "{refused:?}"
    );
    assert_eq!(
        Repo::open(&lab.work)
            .expect("open")
            .resolve_commit("merge")
            .expect("the merge"),
        new
    );
    lab.jj_work(["new", "main@origin"]);

    // And when: a tag pins it, the rewrite refuses and moves nothing.
    lab.jj_work(["tag", "set", "pinned", "-r", "merge"]);
    let refused = knives::jj::describe_commit(
        knives::jj::Writing::Now(&lab.work),
        &new,
        ("release: other", "test"),
    );
    assert!(
        matches!(refused, Err(knives::jj::JjError::Immutable { .. })),
        "{refused:?}"
    );
    assert_eq!(
        Repo::open(&lab.work)
            .expect("open")
            .resolve_commit("merge")
            .expect("the merge"),
        new
    );
}

/// Stage a fresh release of alpha and beta, without publishing an operation.
fn staged_release(lab: &Lab) -> (knives::jj::Staged, CommitId) {
    let parents = [
        lab::commit_at(lab, "feat/alpha"),
        lab::commit_at(lab, "feat/beta"),
    ];
    let mut stage = knives::jj::Stage::new(&lab.work);
    let written = knives::jj::write_release(
        knives::jj::Writing::Staged(&mut stage),
        &knives::jj::ReleaseWrite {
            source: None,
            parents: &parents,
            measured: knives::jj::Measured::WithoutCarriers(&[]),
            message: Some("release: staged"),
            bookmark: Some("release/staged"),
            publish_remote: None,
            earlier: &[],
            operation: "knives: stage a release",
        },
    )
    .expect("stage the release");
    (
        stage.finish().expect("one staged operation"),
        written.commit,
    )
}

#[test]
fn a_staged_write_leaves_operation_heads_and_bookmarks_unchanged_and_resolves_only_in_its_stage() {
    // Given: two member branches and the head's operation ids.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let before = operation_ids(&lab.work);

    // When: a release is built as an unpublished operation.
    let (staged, written) = staged_release(&lab);

    // Then: its own view resolves it, but the head and git still name nothing.
    assert_eq!(operation_ids(&lab.work), before);
    let head = Repo::open(&lab.work).expect("open the head");
    assert!(head.resolve_commit(written.as_str()).is_err());
    assert!(head.local_bookmark_tip("release/staged").is_none());
    assert_eq!(
        lab::git_output(
            &lab.work,
            [
                "for-each-ref",
                "--format=%(refname)",
                "refs/heads/release/staged"
            ]
        ),
        ""
    );
    assert_eq!(
        staged
            .opened()
            .expect("open the stage")
            .resolve_commit("release/staged")
            .expect("staged bookmark"),
        written
    );
}

#[test]
fn landing_a_staged_release_adds_one_operation_and_keeps_an_unrelated_writers_bookmark() {
    // Given: a staged write, followed by an unrelated writer's bookmark.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (staged, written) = staged_release(&lab);
    lab.jj_work(["bookmark", "create", "elsewhere", "-r", "main"]);
    let elsewhere = lab::commit_at(&lab, "elsewhere");
    let before = operation_ids(&lab.work);

    // When: the publication's write is landed.
    let landed = staged
        .land("knives: land the release")
        .expect("compare and swap")
        .expect("unchanged preimages");

    // Then: replay adds exactly one operation, with both writers' bookmarks.
    assert!(!landed.own_working_copy_moved);
    assert_eq!(operation_ids(&lab.work).len(), before.len() + 1);
    assert_eq!(lab::commit_at(&lab, "release/staged"), written);
    assert_eq!(lab::commit_at(&lab, "elsewhere"), elsewhere);
}

#[test]
fn landing_a_staged_release_refuses_a_bookmark_moved_since_its_base() {
    // Given: the release name was absent at B, but another writer made it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (staged, written) = staged_release(&lab);
    lab.jj_work(["bookmark", "create", "release/staged", "-r", "feat/alpha"]);
    let other = lab::commit_at(&lab, "release/staged");
    let before = operation_ids(&lab.work);

    // When: the staged write tries to land.
    let moved = staged
        .land("knives: do not land")
        .expect("compare and swap")
        .expect_err("the bookmark changed");

    // Then: no operation or bookmark changed and the write is still hidden.
    assert!(moved.iter().any(|moved| matches!(moved,
        knives::jj::Moved::Bookmark { name, .. } if name == "release/staged")));
    assert_eq!(operation_ids(&lab.work), before);
    assert_eq!(lab::commit_at(&lab, "release/staged"), other);
    assert!(
        Repo::open(&lab.work)
            .expect("open")
            .resolve_commit(written.as_str())
            .is_err()
    );
}

#[test]
fn a_staged_release_can_expose_a_parent_that_was_already_hidden_at_its_base() {
    // Given: alpha is indexed but hidden before the release is staged.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let alpha = lab::commit_at(&lab, "feat/alpha");
    lab.jj_work(["new", "main"]);
    lab.jj_work(["bookmark", "delete", "feat/alpha"]);
    lab.jj_work(["abandon", alpha.as_str()]);
    assert!(!lab::is_visible(&lab, &alpha));
    let mut stage = knives::jj::Stage::new(&lab.work);

    // When: an explicit hidden parent is part of the staged write.
    let written = knives::jj::write_release(
        knives::jj::Writing::Staged(&mut stage),
        &knives::jj::ReleaseWrite {
            source: None,
            parents: std::slice::from_ref(&alpha),
            measured: knives::jj::Measured::WithoutCarriers(&[]),
            message: Some("release: explicit hidden parent"),
            bookmark: Some("release/staged"),
            publish_remote: None,
            earlier: &[],
            operation: "knives: expose the parent",
        },
    )
    .expect("stage the release");
    let staged = stage.finish().expect("staged operation");

    // Then: landing accepts it; an already-hidden parent is no new refusal.
    staged
        .land("knives: land with hidden parent")
        .expect("compare and swap")
        .expect("valid hidden parent");
    assert_eq!(lab::commit_at(&lab, "release/staged"), written.commit);
    assert!(lab::is_visible(&lab, &alpha));
}

#[test]
fn measuring_a_resolution_writes_nothing_to_the_repository() {
    // A cut or an edit measures a fix by hand against a fresh merge of its
    // parents, then replays the fix's change onto the cut, each in a
    // transaction it drops. Through the repository's own store, each commit
    // those transactions wrote stayed there under a `refs/jj/keep/` ref
    // (INFRA-10245).
    // Given: two branches, and a merge of them made by hand that adds a file
    // of its own.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let alpha = lab::commit_at(&lab, "feat/alpha");
    let beta = lab::commit_at(&lab, "feat/beta");
    lab.jj_work(["new", alpha.as_str(), beta.as_str(), "-m", "resolution"]);
    std::fs::write(lab.work.join("fix.txt"), "fixed by hand\n").expect("write the fix");
    let resolution =
        CommitId::new(lab.jj_work_output(["log", "--no-graph", "-r", "@", "-T", "commit_id"]));
    lab.jj_work(["new", "main@origin"]);
    let before = lab::repository(&lab.work);

    // When: the fix is measured against the merge of both branches, onto
    // alpha alone.
    let repo = Repo::open(&lab.work).expect("open the lab");
    let parents = [alpha.clone(), beta];
    let uncarried = repo
        .uncarried_resolution_paths(
            knives::jj::ResolutionBaseline::Automerge(&parents),
            &resolution,
            &alpha,
        )
        .expect("measure the fix");
    drop(repo);

    // Then: alpha does not carry the fix, and the repository holds every
    // ref, object, metadata file and lock it held before, and no other.
    assert!(uncarried.contains(&"fix.txt".to_owned()), "{uncarried:?}");
    assert_eq!(
        lab::repository(&lab.work),
        before,
        "measuring a resolution changed the repository"
    );
}

/// A checkout holding `C`, a commit jj knows only as `scratch-gone@origin`,
/// after the remote deleted that branch and a plain `git fetch --prune`
/// removed its remote-tracking ref, which jj has not imported yet.
fn work_only_a_pruned_remote_ref_named() -> (Lab, CommitId) {
    let lab = Lab::new();
    lab.foreign_origin_branch("main@origin", "scratch-gone", "gone\n");
    lab.jj_work(["git", "fetch", "--remote", "origin"]);
    let c = lab::commit_at(&lab, "scratch-gone@origin");
    lab::git_output(
        &lab.work,
        ["update-ref", "-d", "refs/remotes/origin/scratch-gone"],
    );
    (lab, c)
}

#[test]
fn importing_git_refs_keeps_a_working_copy_a_new_tag_makes_immutable() {
    // jj's default `immutable_heads()` holds every tag. A jj command that
    // finds its workspace's working copy immutable after a write starts a new
    // empty commit on top of it as the working copy, and `jj git import`
    // does so after it imports a tag Git set on the working copy, even with
    // `--ignore-working-copy` (INFRA-10245). knives imports before each
    // release verb, and its import touches no working copy. Given: work in
    // the working copy, and a tag set on it with Git alone.
    let lab = Lab::new();
    lab.jj_work(["new", "main@origin"]);
    std::fs::write(lab.work.join("wip.txt"), "work in progress\n").expect("write the work");
    lab.jj_work(["status"]);
    let at = || {
        lab.jj_work_output([
            "--ignore-working-copy",
            "log",
            "--no-graph",
            "-r",
            "@",
            "-T",
            "commit_id",
        ])
    };
    let before = at();
    lab::git_output(&lab.work, ["tag", "wip", before.trim()]);

    // When: knives imports Git's refs.
    knives::jj::import_git_refs(&lab.work).expect("import Git's refs");

    // Then: the tag is in jj's view, and the working copy is the commit it
    // was.
    let tagged = lab.jj_work_output([
        "--ignore-working-copy",
        "log",
        "--no-graph",
        "-r",
        "wip",
        "-T",
        "commit_id",
    ]);
    assert_eq!(
        tagged.trim(),
        before.trim(),
        "the import did not take the tag"
    );
    assert_eq!(
        at().trim(),
        before.trim(),
        "the import moved the working copy"
    );
}

#[test]
fn a_jj_command_knives_runs_on_the_working_copy_hides_no_work() {
    // A jj command run without `--ignore-working-copy` in a colocated
    // checkout imports Git's refs first, and with jj's default
    // `git.abandon-unreachable-commits` that import abandons a commit whose
    // only ref Git deleted (INFRA-10245). `release rebase` snapshots so in
    // each pass, `start` adds a workspace, a workspace's removal snapshots
    // it, and a landing updates a stale working copy.
    type Step = fn(&Lab) -> Result<(), knives::jj::JjError>;
    let steps: [(&str, Step); 4] = [
        ("snapshot_checkout", |lab| {
            knives::jj::snapshot_checkout(&lab.work)
        }),
        ("snapshot_workspace", |lab| {
            knives::jj::snapshot_workspace(&lab.work).map(drop)
        }),
        ("update_stale_checkout", |lab| {
            knives::jj::update_stale_checkout(&lab.work)
        }),
        ("add_workspace", |lab| {
            let added = lab.temp_path().join("added-by-knives");
            knives::jj::add_workspace(&lab.work, "added-by-knives", &added, "main@origin")
        }),
    ];
    let mut hid = Vec::new();
    for (name, step) in steps {
        // Given: work only a pruned remote-tracking ref named.
        let (lab, c) = work_only_a_pruned_remote_ref_named();

        // When: knives runs the jj command.
        step(&lab).unwrap_or_else(|error| panic!("{name}: {error}"));

        // Then: C is still visible.
        let repo = Repo::open(&lab.work).expect("open the lab");
        if !repo.is_visible(&c).expect("visibility answerable") {
            hid.push(name);
        }
    }
    assert!(
        hid.is_empty(),
        "these hid work whose only ref Git deleted: {hid:?}"
    );
}

/// A lab with `outside` and an advanced upstream, and a stage that rebases
/// `outside` onto it, writes a release on the rebased commit, then restores
/// `outside` to its original commit; and, with `concurrent_child`, an
/// anonymous child of the original made while the stage waits, which the
/// landing's preview of the stage up to the release rebases.
fn staged_release_then_restore(concurrent_child: bool) -> (Lab, knives::jj::Staged) {
    let lab = Lab::new();
    lab.branch("outside", "outside.txt", "outside\n");
    lab.advance_upstream("upstream advance\n");
    let repo = Repo::open(&lab.work).expect("open the lab");
    let original = repo.resolve_commit("outside").expect("outside");
    let trunk = repo
        .resolve_commit("main@upstream")
        .expect("the upstream trunk");
    drop(repo);
    let mut stage = knives::jj::Stage::new(&lab.work);
    stage
        .rebase_branch_onto((&original, &trunk), (None, "test: stage a rebase"))
        .expect("stage the rebase");
    let moved = stage
        .opened()
        .expect("read the stage")
        .resolve_commit("outside")
        .expect("the rebased outside");
    assert_ne!(moved, original, "fixture: the stage rebased outside");
    let parents = [moved];
    knives::jj::write_release(
        knives::jj::Writing::Staged(&mut stage),
        &knives::jj::ReleaseWrite {
            source: None,
            parents: &parents,
            measured: knives::jj::Measured::WithoutCarriers(&[]),
            message: Some("release: staged on the rebased outside"),
            bookmark: Some("release/staged"),
            publish_remote: None,
            earlier: &[],
            operation: "test: stage a release",
        },
    )
    .expect("stage the release");
    knives::jj::restore_local_bookmarks(
        knives::jj::Writing::Staged(&mut stage),
        &[("outside".to_owned(), original.clone())],
        "test: restore the original outside",
    )
    .expect("stage the restore");
    let staged = stage.finish().expect("a staged operation");
    if concurrent_child {
        lab.jj_work(["new", original.as_str(), "-m", "concurrent anonymous child"]);
        std::fs::write(lab.work.join("concurrent.txt"), "independent work\n")
            .expect("write the child's file");
        lab.jj_work(["new", "main@origin"]);
    }
    (lab, staged)
}

#[test]
fn a_landing_leaves_no_keep_ref_of_a_preview_it_dropped() {
    // A landing merges the stage on the current head and rebases what
    // rests on what it moves, then previews each staged release's
    // retention on that merge: tentative copies, built in transactions it
    // drops. Through the repository's own store each stayed there under a
    // `refs/jj/keep/` ref (INFRA-10245).
    for concurrent_child in [false, true] {
        // Given: the stage, and in the second run the concurrent child.
        let (lab, staged) = staged_release_then_restore(concurrent_child);

        // When: the stage lands.
        let landed = staged.land("test: land");

        // Then: it landed, and every keep ref names a commit something
        // holds.
        assert!(
            matches!(landed, Ok(Ok(_))),
            "concurrent child {concurrent_child}: {landed:?}"
        );
        assert_eq!(
            lab::keep_refs_of_dropped_commits(&lab.work),
            Vec::<(String, String)>::new(),
            "concurrent child {concurrent_child}: keep refs of dropped commits"
        );
    }
}

/// A lab with `outside` and an advanced upstream, and a stage that rebases
/// `outside` onto the upstream trunk, then, in a second operation, writes
/// `release/staged` on the rebased commit, published to origin; with that
/// trunk. The release's write starts at an operation the stage made, so its
/// landing previews the stage up to that operation on the head.
fn staged_rebase_then_release() -> (Lab, knives::jj::Staged, CommitId) {
    let lab = Lab::new();
    lab.branch("outside", "outside.txt", "outside\n");
    lab.advance_upstream("upstream advance\n");
    let repo = Repo::open(&lab.work).expect("open the lab");
    let original = repo.resolve_commit("outside").expect("outside");
    let trunk = repo
        .resolve_commit("main@upstream")
        .expect("the upstream trunk");
    drop(repo);
    let mut stage = knives::jj::Stage::new(&lab.work);
    stage
        .rebase_branch_onto((&original, &trunk), (None, "test: stage a rebase"))
        .expect("stage the rebase");
    let rebased = stage
        .opened()
        .expect("read the stage")
        .resolve_commit("outside")
        .expect("the rebased outside");
    let parents = [rebased];
    knives::jj::write_release(
        knives::jj::Writing::Staged(&mut stage),
        &knives::jj::ReleaseWrite {
            source: None,
            parents: &parents,
            measured: knives::jj::Measured::WithoutCarriers(&[]),
            message: Some("release: staged on the rebased outside"),
            bookmark: Some("release/staged"),
            publish_remote: Some("origin"),
            earlier: &[],
            operation: "test: stage a release",
        },
    )
    .expect("stage the release");
    let staged = stage.finish().expect("a staged operation");
    (lab, staged, trunk)
}

#[test]
fn a_landing_refuses_a_remote_ref_of_a_name_it_writes_that_moved_since_the_stage_read_it() {
    // A recording verb's confirming pass checks its write against the
    // repository as it read it. A plain `git push` of a branch the write
    // moves, made after that read, moves only Git's remote-tracking ref,
    // which jj's view does not hold until something imports it, so the
    // landing committed the write against a publish remote it never saw
    // (INFRA-10245). The landing imports Git's refs once more and refuses a
    // remote ref of a name it moves or a release it writes that moved since
    // the stage's base.
    for moved in [None, Some("release/staged"), Some("outside")] {
        // Given: the stage; then, but in the control, a push with Git alone
        // of the trunk to that name on origin.
        let (lab, staged, trunk) = staged_rebase_then_release();
        if let Some(name) = moved {
            lab::git_output(
                &lab.work,
                [
                    "push",
                    "-q",
                    "origin",
                    &format!("+{}:refs/heads/{name}", trunk.as_str()),
                ],
            );
        }

        // When: the stage lands.
        let landed = staged.land("test: land");

        // Then: the control landed; each push refused the landing, naming
        // the remote ref that moved.
        match moved {
            None => assert!(matches!(landed, Ok(Ok(_))), "control: {landed:?}"),
            Some(name) => assert!(
                matches!(&landed, Ok(Err(changed)) if changed
                    .iter()
                    .any(|change| change.line().starts_with(&format!("{name}@origin ")))),
                "{name}: {landed:?}"
            ),
        }
    }
}

#[test]
fn a_landing_refuses_a_remote_ref_of_a_bookmark_the_stage_made_that_another_writer_made_too() {
    // A `cut --at` stages the release's new local bookmark alone
    // (`set_bookmark`), with no release write. Another writer made the same
    // local bookmark on the same commit and pushed another commit to the
    // publish remote under that name: the landing moved no bookmark, since
    // the head named the stage's commit already, and no staged release named
    // it, so its remote ref was never compared. The cut recorded B while the
    // publish remote held C (INFRA-10245 review). Every bookmark the stage
    // itself moves counts.
    for pushed in [false, true] {
        // Given: `outside`, a stage that makes `release/new` on it, and then
        // another writer's `release/new` on the same commit, and in the
        // second run its push of the trunk to origin as `release/new`.
        let lab = Lab::new();
        lab.branch("outside", "outside.txt", "outside\n");
        let repo = Repo::open(&lab.work).expect("open the lab");
        let held = repo.resolve_commit("outside").expect("outside");
        let trunk = repo.resolve_commit("main@origin").expect("the trunk");
        drop(repo);
        let mut stage = knives::jj::Stage::new(&lab.work);
        knives::jj::set_bookmark(
            knives::jj::Writing::Staged(&mut stage),
            "release/new",
            held.as_str(),
        )
        .expect("stage the bookmark");
        let staged = stage.finish().expect("a staged operation");
        lab.jj_work(["bookmark", "create", "release/new", "-r", held.as_str()]);
        if pushed {
            lab::git_output(
                &lab.work,
                [
                    "push",
                    "-q",
                    "origin",
                    &format!("{}:refs/heads/release/new", trunk.as_str()),
                ],
            );
        }

        // When: the stage lands.
        let landed = staged.land("test: land");

        // Then: the control landed; the push refused the landing, naming
        // the remote ref.
        if pushed {
            assert!(
                matches!(&landed, Ok(Err(changed)) if changed
                    .iter()
                    .any(|change| change.line().starts_with("release/new@origin "))),
                "{landed:?}"
            );
        } else {
            assert!(matches!(landed, Ok(Ok(_))), "control: {landed:?}");
        }
    }
}

#[test]
fn a_landing_whose_merge_fails_on_a_missing_object_says_so_though_a_bookmark_moved() {
    // Where the landing's merge fails while another writer moved a bookmark
    // the stage moves, the landing refuses as a changed fork, for the one
    // failure that move explains: jj-lib's refusal to write as new a commit
    // it holds. Any other failure, as a missing object, was hidden behind
    // that refusal (INFRA-10245 review). It is returned as it is.
    // Given: the stage; an anonymous child of the original `outside`, which
    // the merge rebases; `outside` moved by another writer; then the
    // child's tree removed from the object store.
    let (lab, staged, _trunk) = staged_rebase_then_release();
    let original = Repo::open(&lab.work)
        .expect("open the lab")
        .resolve_commit("outside")
        .expect("outside");
    lab.jj_work(["new", original.as_str(), "-m", "concurrent child"]);
    std::fs::write(lab.work.join("concurrent.txt"), "independent work\n")
        .expect("write the child's file");
    lab.jj_work(["new", "main@origin"]);
    lab.jj_work([
        "bookmark",
        "set",
        "outside",
        "-r",
        "main@origin",
        "--allow-backwards",
    ]);
    let child = lab::git_output(
        &lab.work,
        [
            "log",
            "--all",
            "--format=%H",
            "--grep=^concurrent child$",
            "-n",
            "1",
        ],
    );
    let tree = lab::git_output(&lab.work, ["rev-parse", &format!("{child}^{{tree}}")]);
    let object = lab
        .work
        .join(".git/objects")
        .join(&tree[..2])
        .join(&tree[2..]);
    assert!(
        object.is_file(),
        "fixture: the child's tree {tree} is loose"
    );
    std::fs::remove_file(&object).expect("remove the child's tree");

    // When: the stage lands.
    let landed = staged.land("test: land");

    // Then: it fails with the missing object, not a changed fork.
    assert!(
        matches!(&landed, Err(error) if error.to_string().contains("not found")),
        "{landed:?}"
    );
}

/// Sleep until just after the next whole second, so that what follows starts
/// a second of its own.
fn wait_for_a_new_second() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970");
    std::thread::sleep(
        std::time::Duration::from_secs(1)
            .saturating_sub(std::time::Duration::from_nanos(u64::from(
                now.subsec_nanos(),
            )))
            .saturating_add(std::time::Duration::from_millis(10)),
    );
}

#[test]
fn a_landing_refuses_a_branch_another_writer_rewrote_in_the_second_the_stage_moved_it() {
    // jj-lib refuses to write as new a commit its index already holds
    // ("Newly-created commit ... already exists"). A landing merged the
    // stage on the head before it compared any bookmark. Where another
    // writer had rewritten a commit the stage also moved, keeping all but
    // its committer time, the merge rebased that rewrite as the stage had
    // rebased the original, and, within the same second, wrote the very
    // commit the stage wrote: the landing failed with that error after the
    // push, where it refuses a changed fork (INFRA-10245, seen as a flaky
    // `a_rebase_whose_release_another_writer_moves_during_its_push_...`).
    // Each bookmark the stage moves is compared with the head before any
    // merge. A run that crosses a second boundary lands no collision, so
    // the scenario runs three times.
    for attempt in 0..3 {
        // Given: a branch `outside` of two commits and an advanced
        // upstream; then, at the start of a second, a stage that moves the
        // branch onto the upstream trunk, and another writer's rewrite of
        // the branch's tip that keeps all but its committer time.
        let lab = Lab::new();
        lab.branch("outside", "outside.txt", "outside\n");
        lab::extend_branch(&lab, "outside", "follow.txt", "follow-up\n");
        lab.advance_upstream("upstream advance\n");
        let repo = Repo::open(&lab.work).expect("open the lab");
        let tip = repo.resolve_commit("outside").expect("outside");
        let trunk = repo
            .resolve_commit("main@upstream")
            .expect("the upstream trunk");
        drop(repo);
        wait_for_a_new_second();
        let mut stage = knives::jj::Stage::new(&lab.work);
        stage
            .rebase_branch_onto((&tip, &trunk), (None, "test: stage a rebase"))
            .expect("stage the rebase");
        let staged = stage.finish().expect("a staged operation");
        lab.jj_work([
            "metaedit",
            "--force-rewrite",
            "--ignore-immutable",
            "-r",
            "outside",
        ]);

        // When: the stage lands.
        let landed = staged.land("test: land");

        // Then: it refuses, naming the branch the other writer moved.
        assert!(
            matches!(&landed, Ok(Err(changed)) if changed
                .iter()
                .any(|change| change.line().starts_with("outside names "))),
            "attempt {attempt}: {landed:?}"
        );
    }
}

/// The names of the entries of `directory`.
fn entries_of(directory: &std::path::Path) -> BTreeSet<String> {
    std::fs::read_dir(directory)
        .expect("list the directory")
        .map(|entry| {
            entry
                .expect("read an entry")
                .file_name()
                .into_string()
                .expect("a UTF-8 name")
        })
        .collect()
}

#[test]
fn a_landing_records_no_operation_of_its_retention_preview() {
    // A landing previews the stage up to each release write's operation on
    // the head, to check what that write keeps and hides. The preview's
    // commits go to a scratch store, but its operation, view and index link
    // went to the repository's: an operation jj lists nowhere, and, when the
    // preview rebased a commit, a view naming a commit no store holds, so
    // `jj --at-operation` on it failed (INFRA-10245 review). The reading
    // that replays writes operations, views and indexes to scratch stores
    // too.
    for concurrent_child in [true, false] {
        // Given: a stage whose release is written at an operation it made,
        // and in the second run a child the preview rebases.
        let (lab, staged) = staged_release_then_restore(concurrent_child);
        let store = lab.work.join(".jj/repo");
        let operations = store.join("op_store/operations");
        let views = store.join("op_store/views");
        let links = store.join("index/op_links");
        let before = (
            entries_of(&operations),
            entries_of(&views),
            entries_of(&links),
        );

        // When: it lands.
        let landed = staged.land("test: land");

        // Then: it landed, and each operation and index link the
        // repository gained loads, and is of an operation the operation log
        // lists.
        assert!(
            matches!(landed, Ok(Ok(_))),
            "concurrent child {concurrent_child}: {landed:?}"
        );
        let gained = |directory: &std::path::Path, then: &BTreeSet<String>| {
            entries_of(directory)
                .difference(then)
                .filter(|name| !name.starts_with('.') && !name.contains(".tmp"))
                .cloned()
                .collect::<Vec<_>>()
        };
        let new_operations = gained(&operations, &before.0);
        let new_views = gained(&views, &before.1);
        let new_links = gained(&links, &before.2);
        for operation in &new_operations {
            let at = Command::new("jj")
                .args([
                    "--ignore-working-copy",
                    "--at-operation",
                    operation,
                    "log",
                    "--no-graph",
                    "-r",
                    "heads(all())",
                    "-T",
                    "commit_id",
                ])
                .current_dir(&lab.work)
                .output()
                .expect("run jj log");
            assert!(
                at.status.success(),
                "concurrent child {concurrent_child}: jj --at-operation {operation}: {}",
                String::from_utf8_lossy(&at.stderr)
            );
        }
        let listed: BTreeSet<String> = operation_ids(&lab.work).into_iter().collect();
        for operation in &new_operations {
            assert!(
                listed.contains(operation),
                "concurrent child {concurrent_child}: operation {operation} is in no operation \
                 log: {new_operations:?}"
            );
        }
        for link in &new_links {
            assert!(
                listed.contains(link),
                "concurrent child {concurrent_child}: index link {link} is of no listed \
                 operation: {new_links:?}"
            );
        }
        assert!(
            new_views.len() <= new_operations.len(),
            "concurrent child {concurrent_child}: views {new_views:?} for operations \
             {new_operations:?}"
        );
    }
}
