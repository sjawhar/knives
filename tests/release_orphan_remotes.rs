//! Which bookmarks keep the work on top of the previous release when the
//! next release is cut.
//!
//! The orphan gate of `knives release cut` lists each commit on top of the
//! previous release that the cut leaves and nothing keeps, and refuses the
//! cut. A branch of `origin` or of the publish remote keeps the work it
//! holds, tracked or not, as a local bookmark does. A branch with a release
//! name keeps nothing, and neither does a branch of `upstream`. The published
//! remedy of `adopt` reads the keepers the same way. These tests drive only
//! the knives binary.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::ids::CommitId;
use knives::jj::Repo;
use lab::{Lab, commit_at, knives_release, release_parents, release_test_home};

/// The previous release, P.
const PREVIOUS: &str = "release/2026-08-04";
/// The cut each test takes after P.
const NEXT: &str = "release/2026-08-05";

/// A fork whose publish remote is a remote of its own, `release`, in the
/// shape of the orphan gate's rehearsal: the previous release P, a flat merge of
/// alpha and beta, pushed to `release` and tagged; and C1, a commit on top of
/// P that the next cut does not carry, as a lane's branch was on 8.0.9.
///
/// Only `holder`, a `(remote, branch)`, holds C1: the branch is pushed there
/// and forgotten here, so it is that remote's alone, and untracked. `None`
/// leaves C1 held by nothing. Returns the lab, its home, P and C1.
fn work_on_a_published_release(
    holder: Option<(&str, &str)>,
) -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let release_remote = lab.temp_path().join("release.git");
    lab::git_bare_repository(&release_remote);
    let release_url = release_remote.to_str().expect("utf-8 path");
    lab.jj_work(["git", "remote", "add", "release", release_url]);
    let (home, _consumer) = release_test_home(&lab);
    let registry = home.path().join("repos.toml");
    let entry = std::fs::read_to_string(&registry).expect("read the registry");
    std::fs::write(&registry, format!("{entry}release = \"{release_url}\"\n"))
        .expect("name the publish remote");
    let cut = knives_release(&lab, &home, &["cut", PREVIOUS]);
    assert!(cut.status.success(), "{cut:?}");
    assert_eq!(
        release_parents(&lab, PREVIOUS).len(),
        2,
        "P must be a flat merge of alpha and beta"
    );
    let previous = commit_at(&lab, PREVIOUS);
    lab.jj_work(["git", "push", "--remote", "release", "--bookmark", PREVIOUS]);
    lab.jj_work(["tag", "set", "v1.0.0", "-r", PREVIOUS]);
    lab.jj_work(["new", PREVIOUS, "-m", "work on the release"]);
    std::fs::write(lab.work.join("n1.txt"), "n1\n").expect("write C1");
    lab.jj_work(["new"]);
    let on_top = CommitId::new(lab.revision(&lab.work, "@-", "commit_id"));
    lab.jj_work(["new", "main@origin"]);
    if let Some((remote, branch)) = holder {
        lab.jj_work(["bookmark", "create", branch, "-r", on_top.as_str()]);
        lab.jj_work(["git", "push", "--remote", remote, "--bookmark", branch]);
        lab.jj_work(["bookmark", "forget", branch]);
    }
    let held_by: Vec<String> = Repo::open(&lab.work)
        .expect("open")
        .bookmark_tips()
        .expect("read bookmark tips")
        .into_iter()
        .filter(|(_, commit)| *commit == on_top)
        .map(|(reference, _)| reference.to_string())
        .collect();
    let named: Vec<String> = holder
        .map(|(remote, branch)| format!("{branch}@{remote}"))
        .into_iter()
        .collect();
    assert_eq!(
        held_by, named,
        "C1 must be held by the named branch alone, or this test proves nothing"
    );
    (lab, home, previous, on_top)
}

/// Assert that the cut in `output` was made and that its orphan gate did not
/// refuse it or list `commit`.
fn assert_not_refused_for(output: &std::process::Output, commit: &CommitId) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let listed = format!("    {}", commit.short());
    assert!(
        !stdout.contains("would be dropped") && !stdout.lines().any(|line| line == listed),
        "the orphan gate listed {}: {stdout}",
        commit.short()
    );
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains(&format!("cut {NEXT} as ")), "{stdout}");
}

/// Assert that the orphan gate refused the cut in `output` (exit 3), listing
/// `commit` alone, and that nothing was cut.
fn assert_refused_for(lab: &Lab, output: &std::process::Output, commit: &CommitId) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "demo: refusing to cut: 1 commit(s) are reachable only from {PREVIOUS} or its \
             descendants and would be dropped:\n    {}\n",
            commit.short()
        )),
        "{stdout}"
    );
    assert!(
        Repo::open(&lab.work)
            .expect("reopen after the refusal")
            .resolve_commit(NEXT)
            .is_err(),
        "the refused cut was made anyway"
    );
}

#[test]
fn the_orphan_gate_keeps_a_commit_an_untracked_origin_branch_holds() {
    // Given (R10, K13 1): C1 on top of the published P, held only by an
    // untracked branch of `origin`, as BET's branches of sjawhar/rocq held
    // work on 8.0.9.
    let (lab, home, _previous, on_top) = work_on_a_published_release(Some(("origin", "bet/n1")));

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", NEXT]);

    // Then: the orphan gate keeps C1, and the cut is made.
    assert_not_refused_for(&output, &on_top);
}

#[test]
fn a_keeper_deleted_after_the_confirming_pass_read_refuses_the_cut() {
    // The orphan gate keeps a commit that any branch holds, so each branch
    // decides what the cut may drop. A plain `git push --delete` of the one
    // branch holding C1, made after the confirming pass's import, went
    // unseen: the cut recorded a composition that strands C1 (INFRA-10245
    // review). The landing compares each branch the write's checks read
    // with what it named at the stage's base.
    // Given (R10, K13 1): C1 held only by an untracked branch of `origin`;
    // and a `jj` that, right after the third `jj git import`, deletes that
    // branch on origin: knives imports once before the verb, once under the
    // lock before each pass, and once as the write lands.
    let (lab, home, _previous, on_top) = work_on_a_published_release(Some(("origin", "bet/n1")));
    let (_shim, path, deleted) =
        lab::jj_that_acts_after_imports(&lab, 3, "git push -q origin --delete bet/n1");

    // When: the next release is cut.
    let output = lab::release_command(&lab, &home, lab::ReleaseOutput::Text, &["cut", NEXT])
        .env("PATH", path)
        .output()
        .expect("run knives release cut");

    // Then: the deletion ran; the cut refused, naming that branch, and the
    // next release was not made.
    let out = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(deleted.exists(), "the deletion did not run: {out}");
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("bet/n1@origin"), "{out}");
    assert!(out.contains("the fork changed while"), "{out}");
    assert!(
        Repo::open(&lab.work)
            .expect("reopen after the refusal")
            .resolve_commit(NEXT)
            .is_err(),
        "the refused cut was made anyway: {out}"
    );
    assert!(
        lab::is_visible(&lab, &on_top),
        "C1 is not visible any more: {out}"
    );
}

#[test]
fn an_idle_working_copy_moved_off_the_work_below_it_after_the_confirming_pass_read_refuses_the_cut()
{
    // A working copy keeps its commit and every ancestor. The commit it sits
    // on is often an empty one without a description, which keeps nothing of
    // itself: what it kept is the described work below it, and stepping away
    // strands that (INFRA-10245 review).
    // Given (R10, K13 1): C1 on top of the published P, held by nothing but
    // an empty child the work checkout has checked out; and a `jj` that,
    // just before the fourth `jj git import`, steps that working copy off it.
    let (lab, home, _previous, on_top) = work_on_a_published_release(None);
    lab.jj_work(["new", on_top.as_str()]);
    let (_shim, path, stepped) = lab::jj_that_acts_before_import(&lab, 4, "jj new main@origin");

    // When: the next release is cut.
    let output = lab::release_command(&lab, &home, lab::ReleaseOutput::Text, &["cut", NEXT])
        .env("PATH", path)
        .output()
        .expect("run knives release cut");

    // Then: the step ran; the cut refused, naming the workspace, and the
    // next release was not made.
    let out = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(stepped.exists(), "the working copy did not move: {out}");
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains("the working copy of workspace default moved"),
        "{out}"
    );
    assert!(
        Repo::open(&lab.work)
            .expect("reopen after the refusal")
            .resolve_commit(NEXT)
            .is_err(),
        "the refused cut was made anyway: {out}"
    );
    assert!(
        lab::is_visible(&lab, &on_top),
        "C1 is not visible any more: {out}"
    );
}

#[test]
fn a_working_copy_moved_off_work_the_cut_never_reads_refuses_nothing() {
    // The gate reads the published release and what descends from it. Work
    // off the trunk, outside that history, is none of the cut's business, so
    // a working copy that leaves it must refuse nothing (INFRA-10245
    // review).
    // Given: a published release; a described commit off the trunk that the
    // work checkout has checked out and nothing else holds; and a `jj` that,
    // just before the fourth `jj git import`, steps the working copy off it.
    let (lab, home, _previous, _on_top) = work_on_a_published_release(Some(("origin", "keep/c1")));
    lab.jj_work(["new", "main@origin", "-m", "work of my own"]);
    std::fs::write(lab.work.join("mine.txt"), "mine\n").expect("write the unrelated work");
    let (_shim, path, stepped) = lab::jj_that_acts_before_import(&lab, 4, "jj new main@origin");

    // When: the next release is cut.
    let output = lab::release_command(&lab, &home, lab::ReleaseOutput::Text, &["cut", NEXT])
        .env("PATH", path)
        .output()
        .expect("run knives release cut");

    // Then: the step ran, nothing refused for that work, and the cut was
    // made. The old release stays, as the keeper of C1 gives it descendants,
    // which is exit 1 and no refusal.
    let out = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(stepped.exists(), "the working copy did not move: {out}");
    assert!(
        !out.contains("the working copy of workspace default moved"),
        "the landing refused for work the cut never reads: {out}"
    );
    assert_ne!(output.status.code(), Some(3), "{out}");
    assert!(
        Repo::open(&lab.work)
            .expect("reopen after the cut")
            .resolve_commit(NEXT)
            .is_ok(),
        "the cut was not made: {out}"
    );
}

#[test]
fn a_working_copy_moved_off_the_work_it_kept_after_the_confirming_pass_read_refuses_the_cut() {
    // A working copy keeps its commit and every ancestor from being an
    // orphan, so a workspace that steps off work nothing else holds strands
    // it. A `jj new` made after the confirming pass's import went unseen,
    // and the cut recorded a composition that strands C1 (INFRA-10245
    // review).
    // Given (R10, K13 1): C1 on top of the published P, held by nothing but
    // the work checkout, which has it checked out; and a `jj` that, just
    // before the fourth `jj git import`, steps that working copy off it.
    let (lab, home, _previous, on_top) = work_on_a_published_release(None);
    lab.jj_work(["edit", on_top.as_str()]);
    let (_shim, path, stepped) = lab::jj_that_acts_before_import(&lab, 4, "jj new main@origin");

    // When: the next release is cut.
    let output = lab::release_command(&lab, &home, lab::ReleaseOutput::Text, &["cut", NEXT])
        .env("PATH", path)
        .output()
        .expect("run knives release cut");

    // Then: the step ran; the cut refused, naming the workspace, and the
    // next release was not made.
    let out = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(stepped.exists(), "the working copy did not move: {out}");
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains("the working copy of workspace default moved"),
        "{out}"
    );
    assert!(
        Repo::open(&lab.work)
            .expect("reopen after the refusal")
            .resolve_commit(NEXT)
            .is_err(),
        "the refused cut was made anyway: {out}"
    );
    assert!(
        lab::is_visible(&lab, &on_top),
        "C1 is not visible any more: {out}"
    );
}

#[test]
fn the_orphan_gate_keeps_a_commit_a_publish_remote_branch_holds() {
    // Given (R10, K13 2): C1 held only by a branch of the publish remote,
    // under a name that is not a release name.
    let (lab, home, _previous, on_top) = work_on_a_published_release(Some(("release", "bet/n1")));

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", NEXT]);

    // Then: the orphan gate keeps C1, and the cut is made.
    assert_not_refused_for(&output, &on_top);
}

#[test]
fn the_orphan_gate_refuses_a_commit_nothing_holds() {
    // Given (R10, K13 3, a control): C1 held by nothing.
    let (lab, home, _previous, on_top) = work_on_a_published_release(None);

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", NEXT]);

    // Then: the orphan gate refuses it and lists C1.
    assert_refused_for(&lab, &output, &on_top);
}

#[test]
fn a_release_named_origin_branch_keeps_nothing() {
    // Given (R10, K13 4, a control): C1 held only by `release/scratch` on
    // `origin`, a release name that is not a dated cut.
    let (lab, home, _previous, on_top) =
        work_on_a_published_release(Some(("origin", "release/scratch")));

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", NEXT]);

    // Then: the orphan gate refuses it and lists C1.
    assert_refused_for(&lab, &output, &on_top);
}

#[test]
fn an_upstream_branch_keeps_nothing() {
    // Given (R10, K13 5, a control): C1 held only by a branch of `upstream`,
    // which its owner can delete.
    let (lab, home, _previous, on_top) = work_on_a_published_release(Some(("upstream", "bet/n1")));

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", NEXT]);

    // Then: the orphan gate refuses it and lists C1.
    assert_refused_for(&lab, &output, &on_top);
}

/// Edit the published P by hand: a new commit on P's parents with P's tree
/// and alpha repaired, the name moved onto it. The tag makes P immutable to
/// jj, so P itself cannot be edited. Returns the edit.
fn edit_the_published_release(lab: &Lab) -> CommitId {
    let parents = release_parents(lab, PREVIOUS);
    lab.jj_work([
        "new",
        parents[0].as_str(),
        parents[1].as_str(),
        "-m",
        PREVIOUS,
    ]);
    lab.jj_work(["restore", "--from", PREVIOUS]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha, repaired\n").expect("repair alpha");
    lab.jj_work(["bookmark", "set", PREVIOUS, "-r", "@", "--allow-backwards"]);
    lab.jj_work(["new", "main@origin"]);
    commit_at(lab, PREVIOUS)
}

/// The line of the published remedy that `adopt` prints for `edited`, the
/// hand edit of P (`previous`). Its cut states the drop of `dropped`, where
/// the orphan gate would list that commit.
fn published_remedy(previous: &CommitId, edited: &CommitId, dropped: Option<&CommitId>) -> String {
    let stated = dropped.map_or_else(String::new, |commit| {
        format!(
            " with `--allow-drop {}`, which must print `--allow-drop: nothing dropped` naming \
             exactly {} (any other answer is a stop)",
            commit.short(),
            commit.short()
        )
    });
    format!(
        "demo: {PREVIOUS} is published (tag v1.0.0 names {p}), so a hand edit cannot be \
         recorded under it: move {PREVIOUS} back to its published commit ({PREVIOUS}@release, \
         {p}) (`jj bookmark set {PREVIOUS} -r {p} --allow-backwards`), then if the working copy \
         is on {e} or on an empty commit on it, `jj new 'trunk()'`, then cut a new dated \
         name{stated}, then `jj restore --from {e} --into <new name>`, then adopt the new name, \
         then `jj abandon {e}`, then `jj bookmark forget {PREVIOUS}` (never `jj bookmark \
         delete`, which a push would carry to the remote)\n",
        p = previous.short(),
        e = edited.short(),
    )
}

#[test]
fn the_published_remedy_drops_no_commit_an_origin_branch_holds() {
    // Given (R10, K13 6): the published P edited by hand, and C1 held only
    // by an untracked branch of `origin`.
    let (lab, home, previous, on_top) = work_on_a_published_release(Some(("origin", "bet/n1")));
    let edited = edit_the_published_release(&lab);

    // When: the edit is adopted.
    let adopted = knives_release(&lab, &home, &["adopt", "--why", "a repair"]);

    // Then: adopt refuses it with the published remedy, whose cut states no
    // drop: the orphan gate keeps C1.
    let stdout = String::from_utf8_lossy(&adopted.stdout);
    assert_eq!(adopted.status.code(), Some(3), "{stdout}");
    assert!(
        !stdout.contains(on_top.short()),
        "the remedy names {}: {stdout}",
        on_top.short()
    );
    assert!(
        stdout.contains(&published_remedy(&previous, &edited, None)),
        "{stdout}"
    );
}

#[test]
fn the_published_remedy_names_a_commit_nothing_holds() {
    // Given (R10, K13 6, a control): the published P edited by hand, and C1
    // held by nothing.
    let (lab, home, previous, on_top) = work_on_a_published_release(None);
    let edited = edit_the_published_release(&lab);

    // When: the edit is adopted.
    let adopted = knives_release(&lab, &home, &["adopt", "--why", "a repair"]);

    // Then: adopt refuses it with the published remedy, whose cut states the
    // drop of C1.
    let stdout = String::from_utf8_lossy(&adopted.stdout);
    assert_eq!(adopted.status.code(), Some(3), "{stdout}");
    assert!(
        stdout.contains(&published_remedy(&previous, &edited, Some(&on_top))),
        "{stdout}"
    );
}

/// What holds work on top of P besides a bookmark's tip: W, the working
/// copy of a second workspace, and S2, the copy of a commit S that a fetch
/// in this clone made, while a branch of `origin` still names S.
struct HeldBeyondTips {
    /// The working copy of the workspace `held`: on P, not empty, and with
    /// no description, as a lane's working copy is once it snapshots a file.
    working_copy: CommitId,
    /// S, a merge of P and `side@origin` pushed as `scratch/merge` and
    /// forgotten here: hidden in this clone, still named by
    /// `scratch/merge@origin`.
    original: CommitId,
    /// S2, the visible commit of S's change the fetch made when it rebased S
    /// onto `side`'s rewrite.
    copy: CommitId,
}

/// Add [`HeldBeyondTips`] to [`work_on_a_published_release`]'s fork, in
/// the shape that blocked the cut of oh-my-pi's `sami` release c0944ab14ded
/// (INFRA-10245): a live lane's working copy on the release, and a scratch
/// chain that `jj git fetch` rebased onto the new version of a parent
/// another clone rewrote. The checkout states knives' own
/// `immutable_heads()` (as `knives start` writes it), which leaves an
/// untracked remote branch mutable, so the fetch rewrites S.
fn held_beyond_tips(lab: &Lab) -> HeldBeyondTips {
    let rule = lab::lab_entry(lab).immutable_heads();
    lab.jj_work([
        "config",
        "set",
        "--repo",
        "revset-aliases.\"immutable_heads()\"",
        rule.as_str(),
    ]);

    // W: a second workspace on P whose working copy snapshots a file.
    let held = lab.temp_path().join("held");
    let held_path = held.to_str().expect("utf-8 path");
    lab.jj_work([
        "workspace",
        "add",
        "--name",
        "held",
        "-r",
        PREVIOUS,
        held_path,
    ]);
    std::fs::write(held.join("w.txt"), "a lane's unfinished work\n").expect("write W");
    lab::jj(&held, ["status"]);
    let working_copy = CommitId::new(lab.revision(&lab.work, "held@", "commit_id"));
    assert_eq!(
        (
            lab.revision(&lab.work, "held@", "empty"),
            lab.revision(&lab.work, "held@", "description"),
            lab.revision(&lab.work, "held@-", "commit_id"),
        ),
        (
            "false".to_owned(),
            String::new(),
            commit_at(lab, PREVIOUS).to_string()
        ),
        "W must be a non-empty, undescribed working copy on P"
    );

    // S: a merge of P and another clone's `side`, pushed and forgotten.
    lab.foreign_origin_branch("main@origin", "side", "side\n");
    lab.jj_work(["git", "fetch", "--remote", "origin"]);
    lab.jj_work(["new", PREVIOUS, "side@origin", "-m", "scratch: P with side"]);
    std::fs::write(lab.work.join("s.txt"), "scratch\n").expect("write S");
    lab.jj_work(["bookmark", "create", "scratch/merge", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.jj_work([
        "git",
        "push",
        "--remote",
        "origin",
        "--bookmark",
        "scratch/merge",
    ]);
    lab.jj_work(["bookmark", "forget", "scratch/merge"]);
    let original = commit_at(lab, "scratch/merge@origin");

    // The other clone rewrites `side`; the fetch here rebases S onto it.
    lab.rewrite_in_second_clone("side", "side, rewritten\n");
    lab.jj_work(["git", "fetch", "--remote", "origin"]);
    let repo = Repo::open(&lab.work).expect("open after the fetch");
    let change = repo.change_id_of(original.as_str()).expect("S's change");
    let copies = repo
        .visible_commits_of_change(change.as_str())
        .expect("S's visible copies");
    let [copy] = copies.as_slice() else {
        panic!("the fetch must leave one visible copy of S: {copies:?}");
    };
    assert!(
        !repo.is_visible(&original).expect("S's visibility")
            && commit_at(lab, "scratch/merge@origin") == original
            && *copy != original,
        "S must be hidden and still named by scratch/merge@origin, and S2 a new commit"
    );
    HeldBeyondTips {
        working_copy,
        original,
        copy: copy.clone(),
    }
}

#[test]
fn a_workspace_working_copy_and_a_fetch_rewritten_copy_are_kept() {
    // Given (INFRA-10245): C1 on P, held by an untracked branch of `origin`;
    // W, a second workspace's non-empty working copy on P; and S2, the copy
    // of S that a fetch made, where `scratch/merge@origin` still names S.
    let (lab, home, _previous, on_top) = work_on_a_published_release(Some(("origin", "bet/n1")));
    let held = held_beyond_tips(&lab);

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", NEXT]);

    // Then: the orphan gate keeps W and S2 as it keeps C1, and the cut is
    // made.
    for commit in [&on_top, &held.working_copy, &held.copy] {
        assert_not_refused_for(&output, commit);
    }
    assert_ne!(held.original, held.copy);
}

#[test]
fn work_nothing_holds_is_refused_beside_a_held_working_copy_and_copy() {
    // Given (INFRA-10245, a control): C1 on P, held by nothing; W and S2 as
    // in [`a_workspace_working_copy_and_a_fetch_rewritten_copy_are_kept`].
    let (lab, home, _previous, on_top) = work_on_a_published_release(None);
    held_beyond_tips(&lab);

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", NEXT]);

    // Then: the orphan gate refuses it and lists C1 alone.
    assert_refused_for(&lab, &output, &on_top);
}

/// Two versions of one change on top of P, neither a rewrite of the other,
/// as two concurrent rewrites of one commit D leave them: D1 is D described
/// again at the operation before D2 was made, and D2 is D rebased onto W.
/// Each has D, and not the other, in its rewrite history.
struct DivergentVersions {
    /// D1, pushed to `origin` as `bet/d`, forgotten and abandoned here:
    /// hidden in this clone, still named by `bet/d@origin`.
    pushed: CommitId,
    /// D2: visible, with D1's change id, on W.
    other: CommitId,
    /// W: D2's parent, work on P that nothing holds.
    parent: CommitId,
}

/// Add [`DivergentVersions`] to [`work_on_a_published_release`]'s fork. The
/// checkout states knives' own `immutable_heads()`, which leaves the
/// untracked `bet/d@origin` mutable, so D1 can be abandoned.
fn divergent_versions_of_one_change(lab: &Lab) -> DivergentVersions {
    let rule = lab::lab_entry(lab).immutable_heads();
    lab.jj_work([
        "config",
        "set",
        "--repo",
        "revset-aliases.\"immutable_heads()\"",
        rule.as_str(),
    ]);

    // W, work on P, and D, one change on P.
    lab.jj_work(["new", PREVIOUS, "-m", "work under the other version"]);
    let parent_change = lab.revision(&lab.work, "@", "change_id");
    std::fs::write(lab.work.join("w2.txt"), "w2\n").expect("write W");
    lab.jj_work(["new", PREVIOUS, "-m", "one change"]);
    let change = lab.revision(&lab.work, "@", "change_id");
    std::fs::write(lab.work.join("d.txt"), "d\n").expect("write D");
    lab.jj_work(["new", "main@origin"]);
    let parent = CommitId::new(lab.revision(&lab.work, &parent_change, "commit_id"));
    let original = lab.revision(&lab.work, &change, "commit_id");
    let before = lab::operation_ids(&lab.work)
        .into_iter()
        .next()
        .expect("the operation that made D");

    // D2: D rebased onto W. D1: D described again at the operation before
    // the rebase, so the two operations are concurrent and neither version
    // rewrote the other.
    lab.jj_work(["rebase", "-r", original.as_str(), "-d", parent.as_str()]);
    lab.jj_work([
        "--ignore-working-copy",
        "--at-op",
        before.as_str(),
        "describe",
        "-r",
        original.as_str(),
        "-m",
        "one change, the pushed version",
    ]);
    let other = CommitId::new(lab.revision(
        &lab.work,
        &format!("children({})", parent.as_str()),
        "commit_id",
    ));
    let pushed = CommitId::new(lab.revision(
        &lab.work,
        &format!("change_id({change}) ~ {}", other.as_str()),
        "commit_id",
    ));

    // D1 is pushed as `bet/d`, forgotten, and abandoned here.
    lab.jj_work(["bookmark", "create", "bet/d", "-r", pushed.as_str()]);
    lab.jj_work(["git", "push", "--remote", "origin", "--bookmark", "bet/d"]);
    lab.jj_work(["bookmark", "forget", "bet/d"]);
    lab.jj_work(["abandon", pushed.as_str()]);

    let repo = Repo::open(&lab.work).expect("open after the abandon");
    assert!(
        !repo.is_visible(&pushed).expect("D1's visibility")
            && commit_at(lab, "bet/d@origin") == pushed
            && repo.is_visible(&other).expect("D2's visibility")
            && repo.change_id_of(pushed.as_str()).expect("D1's change")
                == repo.change_id_of(other.as_str()).expect("D2's change")
            && repo.parent_commits(other.as_str()).expect("D2's parents") == [parent.clone()]
            && repo.parent_commits(parent.as_str()).expect("W's parents")
                == [commit_at(lab, PREVIOUS)],
        "D1 must be hidden and named by bet/d@origin, and D2 a visible commit of its change on W, \
         on P"
    );
    let history = lab.jj_work_output([
        "--ignore-working-copy",
        "evolog",
        "--no-graph",
        "-r",
        other.as_str(),
        "-T",
        "commit.commit_id() ++ \"\\n\"",
    ]);
    assert!(
        history.lines().any(|line| line == original)
            && !history.lines().any(|line| line == pushed.as_str()),
        "D2's rewrite history must hold D and not D1, or this test proves nothing: {history}"
    );
    DivergentVersions {
        pushed,
        other,
        parent,
    }
}

#[test]
fn a_divergent_version_of_a_hidden_commit_a_branch_names_is_refused() {
    // Given (INFRA-10245): C1 on P, held by an untracked branch of `origin`;
    // D1 and D2, two versions of one change on P that neither rewrote from
    // the other; `bet/d@origin` naming D1, which this clone has hidden; and
    // D2 on W, which nothing holds.
    let (lab, home, _previous, _on_top) = work_on_a_published_release(Some(("origin", "bet/n1")));
    let divergent = divergent_versions_of_one_change(&lab);

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", NEXT]);

    // Then: D2 has D1's change id but no rewrite of D1 made it, so the
    // branch that names D1 keeps neither D2 nor W: the orphan gate refuses
    // the cut and lists both.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(3),
        "the orphan gate kept D2 ({}) and W ({}), which bet/d@origin's D1 ({}) does not hold: \
         {stdout}",
        divergent.other.short(),
        divergent.parent.short(),
        divergent.pushed.short()
    );
    assert!(
        stdout.contains(&format!(
            "demo: refusing to cut: 2 commit(s) are reachable only from {PREVIOUS} or its \
             descendants and would be dropped:\n"
        )),
        "{stdout}"
    );
    for commit in [&divergent.other, &divergent.parent] {
        let listed = format!("    {}", commit.short());
        assert!(
            stdout.lines().any(|line| line == listed),
            "the orphan gate did not list {}: {stdout}",
            commit.short()
        );
    }
    assert!(
        Repo::open(&lab.work)
            .expect("reopen after the refusal")
            .resolve_commit(NEXT)
            .is_err(),
        "the refused cut was made anyway"
    );
}

#[test]
fn a_branch_pushed_on_the_release_while_the_cut_runs_is_judged_from_one_state() {
    // Given (INFRA-10245): C1 on P, held by an untracked branch of `origin`;
    // the cut started and held at its first revset query, after it opened
    // the repository and read the bookmarks it keeps; meanwhile another lane
    // makes C2 on P, pushes it as `bet/n2` and forgets its local bookmark,
    // so this clone holds C2 as `bet/n2@origin` alone, as a lane's
    // `jj describe` imported a new branch on oh-my-pi's release during its
    // cut.
    let (lab, home, _previous, on_top) = work_on_a_published_release(Some(("origin", "bet/n1")));
    let holding = lab::Holding::new(&lab::on_path("jj"), "*knives_internal_query*");
    let mut cut = lab::release_command(&lab, &home, lab::ReleaseOutput::Text, &["cut", NEXT]);
    let child = match holding.hold(&mut cut) {
        Ok(child) => child,
        Err(output) => panic!(
            "the cut ended before its first revset query: {}",
            lab::text(&output)
        ),
    };
    lab.jj_work(["new", PREVIOUS, "-m", "work made while the cut runs"]);
    std::fs::write(lab.work.join("n2.txt"), "n2\n").expect("write C2");
    lab.jj_work(["bookmark", "create", "bet/n2", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    lab.jj_work(["git", "push", "--remote", "origin", "--bookmark", "bet/n2"]);
    lab.jj_work(["bookmark", "forget", "bet/n2"]);
    let made = commit_at(&lab, "bet/n2@origin");

    // When: the cut goes on.
    let output = holding.release(child);

    // Then: the orphan gate judges the state the cut read its keepers from,
    // where C2 does not exist yet, and the cut is made: it lists neither C1
    // nor C2.
    assert_not_refused_for(&output, &on_top);
    assert_not_refused_for(&output, &made);
}

#[test]
fn work_whose_only_branch_git_deleted_stays_visible_and_is_refused() {
    // Given (INFRA-10245): C1 on P, held only by `scratch@origin`; then
    // origin's `scratch` deleted by a plain `git push` from the colocated
    // checkout, which deletes Git's `refs/remotes/origin/scratch` too, and
    // no jj command run since: jj's view still has `scratch@origin` at C1.
    // An import with jj's default `git.abandon-unreachable-commits` would
    // abandon C1, as it is no longer reachable from any ref.
    let (lab, home, _previous, on_top) = work_on_a_published_release(Some(("origin", "scratch")));
    lab::git_output(
        &lab.work,
        ["push", "--quiet", "origin", ":refs/heads/scratch"],
    );
    assert_eq!(
        (
            lab::git_output(&lab.work, ["for-each-ref", "refs/remotes/origin/scratch"]),
            commit_at(&lab, "scratch@origin"),
        ),
        (String::new(), on_top.clone()),
        "fixture: Git deleted the branch, and jj's view has not imported the deletion"
    );

    // When: a verb that only reads runs, which imports Git's refs; then the
    // next release is cut.
    let members = knives_release(&lab, &home, &["members", PREVIOUS]);
    let visible = lab.revision(
        &lab.work,
        &format!("visible_heads() & {}", on_top.as_str()),
        "commit_id",
    );
    let output = knives_release(&lab, &home, &["cut", NEXT]);

    // Then: the import abandoned nothing, so C1 is still a visible head,
    // and the orphan gate refuses the cut, naming C1 and its override.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        visible == on_top.as_str() && output.status.code() == Some(3),
        "C1 must stay visible after the import and the cut must refuse it: visible heads \
         holding C1: {visible:?}; cut exit {:?}\nmembers: {}\ncut: {}",
        output.status.code(),
        lab::text(&members),
        lab::text(&output)
    );
    assert_refused_for(&lab, &output, &on_top);
    assert!(
        stdout.contains(&format!(
            "  name each drop: --allow-drop {}\n",
            on_top.short()
        )),
        "{stdout}"
    );
}

#[test]
fn a_read_verb_rewrites_no_working_copy_after_a_plain_git_force_push() {
    // Given (INFRA-10245): X, a commit on `main@origin` pushed as origin's
    // `side` and forgotten here, so only `side@origin` holds it; the
    // default workspace's working copy on X; then a plain
    // `git push --force` from the colocated checkout moves origin's `side`,
    // and Git's `refs/remotes/origin/side`, back to `main`, and no jj
    // command runs since. An import with jj's default
    // `git.abandon-unreachable-commits` would abandon X and rebase the
    // working copy off it, which leaves the workspace stale.
    let (lab, home, _previous, _on_top) = work_on_a_published_release(None);
    lab.jj_work(["new", "main@origin", "-m", "work on side"]);
    std::fs::write(lab.work.join("x.txt"), "x\n").expect("write X");
    lab.jj_work(["bookmark", "create", "side", "-r", "@"]);
    lab.jj_work(["new"]);
    let x = commit_at(&lab, "side");
    lab.jj_work(["git", "push", "--remote", "origin", "--bookmark", "side"]);
    lab.jj_work(["bookmark", "forget", "side"]);
    let working_copy = lab.revision(&lab.work, "@", "commit_id");
    assert_eq!(
        lab.revision(&lab.work, "@-", "commit_id"),
        x.as_str(),
        "fixture: the working copy is on X"
    );
    lab::git_output(
        &lab.work,
        [
            "push",
            "--quiet",
            "--force",
            "origin",
            "refs/remotes/origin/main:refs/heads/side",
        ],
    );
    assert_eq!(
        (
            lab::git_output(&lab.work, ["rev-parse", "refs/remotes/origin/side"]),
            commit_at(&lab, "side@origin"),
        ),
        (
            commit_at(&lab, "main@origin").as_str().to_owned(),
            x.clone()
        ),
        "fixture: Git moved the branch off X, and jj's view has not imported the move"
    );

    // When: a verb that only reads runs, which imports Git's refs.
    let members = knives_release(&lab, &home, &["members", PREVIOUS]);

    // Then: X is still visible, and the working copy is the commit it was.
    assert_eq!(
        (
            lab.revision(
                &lab.work,
                &format!("{} & ::visible_heads()", x.as_str()),
                "commit_id"
            ),
            lab.revision(&lab.work, "@", "commit_id"),
        ),
        (x.as_str().to_owned(), working_copy),
        "the import must abandon nothing and rewrite no working copy: (X where visible, the \
         default workspace's working copy) after `members`:\n{}",
        lab::text(&members)
    );
}

#[test]
fn a_dated_cut_over_a_local_release_behind_its_publish_remote_calls_no_publication_dropped() {
    // A fixed release branch's cut refuses while its local bookmark is behind
    // the publish remote's ref, because its orphan gate read the remote's
    // newer commits as dropped work. A dated release's gate leaves out every
    // commit a dated release name names, locally or on the publish remote, as
    // release machinery, so it calls no such commit dropped; the plan's
    // finding that the name's two refs differ says what changed (INFRA-10245).
    // Given: P, a dated release of alpha, cut and pushed to origin, with
    // `P@origin` untracked, so a jj import moves it alone; then B, a merge of
    // P and `feat/gamma` made by hand with no bookmark on it, published by a
    // plain `git push` of B to origin's P. The cut's import moves `P@origin`
    // to B, a fast-forward of P, and the local P stays where it was.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", PREVIOUS]);
    assert!(first.status.success(), "{}", lab::text(&first));
    let previous = commit_at(&lab, PREVIOUS);
    lab.jj_work(["git", "push", "--remote", "origin", "--bookmark", PREVIOUS]);
    lab.jj_work(["bookmark", "untrack", &format!("{PREVIOUS}@origin")]);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "-r",
        previous.as_str(),
        "-r",
        "feat/gamma",
        "-m",
        "P, composed by hand",
    ]);
    let b = CommitId::new(lab.revision(&lab.work, "@", "commit_id"));
    lab.jj_work(["new", "-r", "main@origin"]);
    let refspec = format!("{}:refs/heads/{PREVIOUS}", b.as_str());
    lab::git_output(&lab.work, ["push", "--quiet", "origin", refspec.as_str()]);

    // When: the next release is cut.
    let cut = knives_release(&lab, &home, &["cut", NEXT]);
    let out = lab::text(&cut);

    // Then: the cut does not call B, the publish remote's fast-forward of the
    // local release, dropped work; it cuts the composition in hand, and the
    // finding that P's two refs differ names B.
    assert!(
        !out.contains("would be dropped"),
        "the cut called B ({}), the publish remote's fast-forward of the local {PREVIOUS} ({}), \
         dropped work: exit {:?}\n{out}",
        b.short(),
        previous.short(),
        cut.status.code()
    );
    assert!(matches!(cut.status.code(), Some(0 | 1)), "{out}");
    assert!(out.contains(&format!("cut {NEXT} as ")), "{out}");
    assert!(
        out.lines().any(|line| {
            line.contains(&format!("!! {PREVIOUS} names both "))
                && line.contains(b.short())
                && line.contains(previous.short())
                && line.contains("their trees differ")
        }),
        "{out}"
    );
}
