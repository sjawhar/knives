//! `probe_landed`: whether a branch's content reached the trunk, ancestry aside.
//!
//! A squash merge lands content ancestry cannot see. The probe replays the
//! branch onto the trunk in scratch commits no operation ever records, writes nothing
//! to the shared op log, never abandons a commit it did not create, forks and
//! probes against the configured trunk, and answers the same from many threads
//! as from one.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::detect::landed::RebaseOutcome;
use knives::ids::{BookmarkRef, BranchName};
use knives::jj::{Repo, probe_landed};
use lab::{Lab, extend_branch, operation_ids};
use std::path::Path;
use std::process::Command;

/// Every commit object in a colocated checkout's git store, reachable or not.
/// A probe's replay runs in a transaction it drops, so no operation records
/// the commits it wrote, but their objects stay: this counts what it replayed.
fn stored_commits(checkout: &Path) -> usize {
    let output = Command::new("git")
        .args([
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objecttype)",
        ])
        .current_dir(checkout)
        .output()
        .expect("list the git store's objects");
    assert!(
        output.status.success(),
        "git cat-file failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| *line == "commit")
        .count()
}

#[test]
fn a_fork_whose_trunk_is_dev_probes_and_forks_against_dev() {
    // Given: an upstream whose only branch is dev, and a feature branch on it
    let lab = Lab::with_trunk("dev");
    lab.branch("feat/alpha", "feature.txt", "content\n");
    // When: the landed probe measures against dev@upstream
    let outcome = knives::jj::probe_landed(
        lab.work_path(),
        &knives::ids::BranchName::new("feat/alpha"),
        "dev@upstream",
    )
    .expect("probe runs");
    // Then: unmerged work replays clean and non-empty — the probe found the
    // trunk rather than erroring on a nonexistent main
    assert_eq!(outcome, RebaseOutcome::CleanNonEmpty);

    lab.publish_pull("feat/alpha", 1);
    lab.squash_merge_pull(1, None);
    let outcome = knives::jj::probe_landed(
        lab.work_path(),
        &knives::ids::BranchName::new("feat/alpha"),
        "dev@upstream",
    )
    .expect("probe runs after squash merge");
    assert_eq!(outcome, RebaseOutcome::Empty);
}

#[test]
fn squash_merge_lands_content_that_ancestry_cannot_see() {
    // The reason this crate probes instead of asking about ancestry. Both halves
    // are asserted, and the second goes through the crate, so a regression in
    // `probe_landed` fails this test rather than only the environment fact.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.push_branch("feat/alpha");
    lab.publish_pull("feat/alpha", 7);
    lab.squash_merge_pull(7, None);
    lab.fetch_work();

    // Ancestry says the branch is not in the trunk.
    let merged_in = lab.revision(
        &lab.work,
        "feat/alpha & ::main@upstream",
        "commit_id ++ \"\\n\"",
    );
    assert!(
        merged_in.trim().is_empty(),
        "the branch became an ancestor; the premise is gone"
    );

    // The crate says its content is there anyway.
    let verdict = knives::jj::probe_landed(
        &lab.work,
        &knives::ids::BranchName::new("feat/alpha"),
        "main@upstream",
    )
    .expect("probe");
    assert_eq!(verdict, knives::detect::RebaseOutcome::Empty);
}

#[test]
fn probe_landed_is_empty_after_plain_squash_merge() {
    // Given: a branch squash-merged unchanged upstream.
    let lab = lab::Lab::new();
    lab.branch("feature", "feature.txt", "original\n");
    lab.push_branch("feature");
    lab.publish_pull("feature", 8);
    lab.squash_merge_pull(8, None);

    // When: the branch is replayed onto upstream main.
    let outcome = probe_landed(&lab.work, &BranchName::new("feature"), "main@upstream")
        .expect("probe landed");

    // Then: jj reports that replay as empty.
    assert_eq!(outcome, RebaseOutcome::Empty);
}

#[test]
fn probe_landed_is_conflicted_after_maintainer_changes_squash_content() {
    // Given: a branch squash-merged with maintainer edits.
    let lab = lab::Lab::new();
    lab.branch("feature", "feature.txt", "original\n");
    lab.push_branch("feature");
    lab.publish_pull("feature", 9);
    lab.squash_merge_pull(9, Some("maintainer rewrite\n"));

    // When: the branch is replayed onto upstream main.
    let outcome = probe_landed(&lab.work, &BranchName::new("feature"), "main@upstream")
        .expect("probe landed");

    // Then: jj preserves the maintainer conflict.
    assert_eq!(outcome, RebaseOutcome::Conflicted);
}

#[test]
fn probe_landed_is_clean_nonempty_for_open_branch() {
    // Given: an open branch not present upstream.
    let lab = lab::Lab::new();
    lab.branch("feature", "feature.txt", "original\n");
    lab.advance_upstream("advance\n");
    lab.rebase_and_force_push("feature");

    // When: it is replayed onto upstream main.
    let outcome = probe_landed(&lab.work, &BranchName::new("feature"), "main@upstream")
        .expect("probe landed");

    // Then: the replay is clean but still carries work.
    assert_eq!(outcome, RebaseOutcome::CleanNonEmpty);
}

#[test]
fn jj_lib_answers_the_same_probe_from_many_threads_as_from_one() {
    // Every parallel landed probe opens its own repository handle and replays
    // inside a transaction it drops. jj's own model is concurrent-safe by design,
    // but the loaded-repo handle is not assumed Sync, so this is measured rather
    // than believed. The operation log must also remain unchanged after all
    // concurrent probes complete.
    let lab = lab::Lab::new();
    for index in 0..8 {
        lab.branch(
            &format!("feat/b{index}"),
            &format!("b{index}.txt"),
            "content\n",
        );
    }
    let branches: Vec<BranchName> = (0..8)
        .map(|index| BranchName::new(format!("feat/b{index}")))
        .collect();

    // When: the same probes run serially and then all at once
    let serial: Vec<RebaseOutcome> = branches
        .iter()
        .map(|branch| probe_landed(&lab.work, branch, "main@upstream").expect("serial probe"))
        .collect();
    let work = lab.work.as_path();
    let operations_before = operation_ids(&lab.work);
    let concurrent: Vec<RebaseOutcome> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(branches.len());
        for branch in &branches {
            handles.push(scope.spawn(move || {
                probe_landed(work, branch, "main@upstream").expect("concurrent probe")
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().expect("a probe thread panicked"))
            .collect()
    });

    // Then: every answer is identical and in the same order
    assert_eq!(
        concurrent, serial,
        "a concurrent probe answered differently from a serial one"
    );
    assert!(
        serial
            .iter()
            .all(|outcome| *outcome == RebaseOutcome::CleanNonEmpty),
        "the fixture's unmerged branches should all be unlanded: {serial:?}"
    );
    // And: concurrent probes wrote no operation into the shared log.
    assert_eq!(operation_ids(&lab.work), operations_before);

    // And: the repository is still readable afterwards and retains every branch.
    let tips = Repo::open(&lab.work)
        .expect("reopen after concurrent probes")
        .bookmark_tips()
        .expect("read tips");
    assert!(
        (0..8).all(
            |index| tips.contains_key(&BookmarkRef::Local(BranchName::new(format!(
                "feat/b{index}"
            ))))
        ),
        "a feature bookmark disappeared after concurrent probes: {tips:?}"
    );
}

#[test]
fn probe_landed_cleans_only_its_temporary_commits() {
    // Given: an open branch and a stable working copy.
    let lab = lab::Lab::new();
    lab.branch("feature", "feature.txt", "original\n");
    let children_before = lab.revision(&lab.work, "children(main@upstream)", "commit_id");
    let branch_before = lab.revision(&lab.work, "feature", "commit_id");
    let working_copy_before = lab.revision(&lab.work, "@", "change_id");

    // When: landing is probed.
    probe_landed(&lab.work, &BranchName::new("feature"), "main@upstream").expect("probe landed");

    // Then: only temporary probe commits have disappeared.
    assert_eq!(
        lab.revision(&lab.work, "children(main@upstream)", "commit_id"),
        children_before
    );
    assert_eq!(
        lab.revision(&lab.work, "feature", "commit_id"),
        branch_before
    );
    assert_eq!(
        lab.revision(&lab.work, "@", "change_id"),
        working_copy_before
    );
}

#[test]
fn probes_write_nothing_to_the_shared_op_log() {
    // Given: an open branch and upstream drift, so the probe does real replay
    // work. A probe answers a read-only question; in a repo shared by several
    // agents every operation it writes is a reconciliation point and op-log
    // noise (the shape that derailed the 2026-08-08 cut diagnosis).
    let lab = lab::Lab::new();
    lab.branch("feature", "feature.txt", "original\n");
    lab.advance_upstream("advance\n");
    let operations_before = operation_ids(&lab.work);

    // When: the landed probe runs.
    let landed = probe_landed(&lab.work, &BranchName::new("feature"), "main@upstream")
        .expect("probe landed");

    // Then: a real answer, and the op log gained nothing at all.
    assert_eq!(landed, RebaseOutcome::CleanNonEmpty);
    assert_eq!(operation_ids(&lab.work), operations_before);
}

#[test]
fn the_range_probe_cleans_up_every_scratch_commit() {
    // Given: an octopus range whose replay creates a parent/child scratch chain.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("feat/pair", "feat/alpha", "feat/beta");
    let before = lab.revision(&lab.work, "all()", "commit_id ++ \"\\n\"");

    // When: the landed-range probe replays the octopus range in a transaction
    // it drops.
    let outcome = knives::jj::probe_landed(
        &lab.work,
        &knives::ids::BranchName::new("feat/pair"),
        "main",
    )
    .expect("an octopus range must be probed, not refused");

    // Then: the two branch commits replay with content, and the merge of their
    // replays adds nothing of its own — a verdict every replay feeds, not only
    // the last one, which is empty here.
    assert_eq!(outcome, RebaseOutcome::CleanNonEmpty);

    // Then: enumerating every visible commit finds no scratch-chain residue.
    let after = lab.revision(&lab.work, "all()", "commit_id ++ \"\\n\"");
    assert_eq!(before, after, "the range probe left commits behind");
}

#[test]
fn the_probe_never_abandons_a_commit_it_did_not_create() {
    // Reproduction of a data-loss defect found in review. The cleanup used to
    // identify its own commits by set difference over children(onto). A dirty
    // `@` that is a child of `onto` has its commit id rewritten by any
    // snapshotting command, so it appeared in that difference and was abandoned.
    // Three commits and two bookmarks of another agent's work were destroyed by
    // a single `knives status`. Cleanup now abandons only ids jj reported creating.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");

    // Another agent's work, sitting as a child of the trunk with a dirty tree.
    lab.jj_work(["new", "main", "-m", "SOMEONE ELSE MID-TASK"]);
    std::fs::write(lab.work.join("their-wip.txt"), "precious\n").expect("write");
    lab.jj_work(["bookmark", "create", "their-work", "-r", "@"]);
    let theirs = lab.revision(&lab.work, "their-work", "commit_id");

    let _ = knives::jj::probe_landed(
        &lab.work,
        &knives::ids::BranchName::new("feat/alpha"),
        "main",
    );

    // Their commit, their bookmark and their file all survive.
    let still_there = lab.revision(&lab.work, "their-work", "commit_id");
    assert_eq!(
        still_there.trim(),
        theirs.trim(),
        "the probe abandoned another agent's commit"
    );
    assert!(
        lab.work.join("their-wip.txt").exists(),
        "the probe destroyed another agent's uncommitted file"
    );
}

#[test]
fn a_branch_that_conflicts_at_its_first_commit_is_judged_without_replaying_the_rest() {
    // Replaying a commit onto a conflicted parent carries the parent's conflict
    // forward with this commit's change added to it, so down a long branch whose
    // first replay conflicts the unresolved conflict can grow, and the later
    // replays then cost far more than the first: on a 1,328-commit branch forked
    // 31,332 commits behind the trunk, a `knives status` that replayed the whole
    // range was still running when it was killed at 900 s. The first conflict
    // already decides the verdict, so nothing past it is replayed.
    // Given: upstream adds a file, and a twelve-commit branch writes its own
    // version of it in every commit
    let lab = Lab::new();
    lab.upstream_trunk_file("shared.txt", "upstream\n");
    lab.branch("feat/long", "shared.txt", "ours 0\n");
    for index in 1..12 {
        extend_branch(&lab, "feat/long", "shared.txt", &format!("ours {index}\n"));
    }
    let before = stored_commits(&lab.work);

    // When: the branch is probed against the trunk
    let outcome = probe_landed(&lab.work, &BranchName::new("feat/long"), "main@upstream")
        .expect("probe landed");

    // Then: it conflicts, and only the commit that conflicted was replayed
    assert_eq!(outcome, RebaseOutcome::Conflicted);
    assert_eq!(
        stored_commits(&lab.work) - before,
        1,
        "the probe replayed past the first conflict"
    );
}

#[test]
fn a_conflict_after_clean_commits_still_conflicts() {
    // Given: a branch whose first two commits replay clean onto the trunk and
    // whose third conflicts with it
    let lab = Lab::new();
    lab.upstream_trunk_file("shared.txt", "upstream\n");
    lab.branch("feat/late", "first.txt", "first\n");
    extend_branch(&lab, "feat/late", "second.txt", "second\n");
    extend_branch(&lab, "feat/late", "shared.txt", "ours\n");
    extend_branch(&lab, "feat/late", "fourth.txt", "fourth\n");
    let before = stored_commits(&lab.work);

    // When: the branch is probed against the trunk
    let outcome = probe_landed(&lab.work, &BranchName::new("feat/late"), "main@upstream")
        .expect("probe landed");

    // Then: the late conflict decides it, and the replay stopped there
    assert_eq!(outcome, RebaseOutcome::Conflicted);
    assert_eq!(
        stored_commits(&lab.work) - before,
        3,
        "the probe replayed past the conflicting third commit"
    );
}

#[test]
fn each_commit_is_replayed_onto_the_replay_of_its_parent() {
    // Given: a branch whose second commit rewrites the file its first commit
    // adds, and a trunk that has moved on without that file
    let lab = Lab::new();
    lab.advance_upstream("advance\n");
    lab.branch("feat/pair", "added.txt", "first\n");
    extend_branch(&lab, "feat/pair", "added.txt", "second\n");

    // When: the branch is probed against the trunk
    let outcome = probe_landed(&lab.work, &BranchName::new("feat/pair"), "main@upstream")
        .expect("probe landed");

    // Then: it replays clean. The second commit lands on the replay of the
    // first, which has the file; replayed onto the trunk itself it would edit
    // a file the trunk does not have, and conflict.
    assert_eq!(outcome, RebaseOutcome::CleanNonEmpty);
}

#[test]
fn a_merge_is_replayed_onto_the_replays_of_every_parent_in_the_range() {
    // Given: two branches merged into one, and a commit past that merge which
    // rewrites the file each branch added
    let lab = Lab::new();
    lab.advance_upstream("advance\n");
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("feat/pair", "feat/alpha", "feat/beta");
    lab.jj_work(["new", "feat/pair", "-m", "rewrite both files"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha rewritten\n").expect("rewrite alpha");
    std::fs::write(lab.work.join("beta.txt"), "beta rewritten\n").expect("rewrite beta");
    lab.jj_work(["bookmark", "set", "feat/pair", "-r", "@"]);
    lab.jj_work(["new"]);

    // When: the branch is probed against the trunk
    let outcome = probe_landed(&lab.work, &BranchName::new("feat/pair"), "main@upstream")
        .expect("probe landed");

    // Then: it replays clean. The merge lands on the replays of both branches,
    // so the commit past it finds both files; drop either parent's replay and
    // that commit rewrites a file its own parent does not have, and conflicts.
    assert_eq!(outcome, RebaseOutcome::CleanNonEmpty);
}

#[test]
fn an_empty_commit_at_the_tip_does_not_make_a_branch_read_as_landed() {
    // The verdict is `Empty` — the branch landed, delete it — only when every
    // replay is empty. Given: a branch that adds a file and then re-states it
    // in a second commit, which changes nothing and so replays empty
    let lab = Lab::new();
    lab.advance_upstream("advance\n");
    lab.branch("feat/tail", "added.txt", "ours\n");
    extend_branch(&lab, "feat/tail", "added.txt", "ours\n");

    // When: the branch is probed against the trunk
    let outcome = probe_landed(&lab.work, &BranchName::new("feat/tail"), "main@upstream")
        .expect("probe landed");

    // Then: the first replay's content decides it, not the empty last one
    assert_eq!(outcome, RebaseOutcome::CleanNonEmpty);
}

/// What a read must leave as it found it in a colocated checkout: every ref,
/// every Git object, every file of jj's commit metadata
/// (`.jj/repo/store/extra`), and every lock file under `.git` and `.jj`.
#[derive(Debug, PartialEq, Eq)]
struct Repository {
    refs: Vec<String>,
    objects: Vec<String>,
    commit_metadata: Vec<String>,
    locks: Vec<String>,
}

fn repository(checkout: &Path) -> Repository {
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(checkout)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    };
    let mut locks = files_under(&checkout.join(".git"));
    locks.extend(files_under(&checkout.join(".jj")));
    locks.retain(|path| {
        let path = Path::new(path);
        path.file_name().is_some_and(|name| name == "lock")
            || path
                .extension()
                .is_some_and(|extension| extension == "lock")
    });
    Repository {
        refs: git(&["for-each-ref", "--format=%(refname) %(objectname)"]),
        objects: git(&[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname) %(objecttype)",
        ]),
        commit_metadata: files_under(&checkout.join(".jj/repo/store/extra")),
        locks,
    }
}

/// Every file under `directory`, recursively, by its full path, sorted.
fn files_under(directory: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("list a repository directory") {
            let path = entry.expect("read a directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path.display().to_string());
            }
        }
    }
    files.sort();
    files
}

/// `knives --json status demo --no-github`, which runs the landed probe: the
/// landed verdict it gives `branch`, if any, and all it said.
fn status_landed(lab: &Lab, home: &tempfile::TempDir, branch: &str) -> (Option<String>, String) {
    let output = lab::knives(lab, home, &["--json", "status", "demo", "--no-github"]);
    let said = lab::text(&output);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("status JSON ({error}): {said}"));
    let landed = report["branches"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == branch))
        .and_then(|row| row["landed"].as_str())
        .map(str::to_owned);
    (landed, said)
}

#[test]
fn the_landed_probe_of_status_leaves_the_repository_as_it_found_it() {
    // On 2026-12-29 one `knives status` wrote 701 replayed commits into a
    // fork's shared store in 88 seconds: a `refs/jj/keep/*` ref, a Git object
    // and a commit-metadata table file for each, and no operation recorded
    // any of it. A read writes nothing to the repository it reads.
    // Given: an open branch, a trunk that moved on, and refs packed as a
    // repository that has run `git gc` holds them.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.advance_upstream("advance\n");
    lab::git_output(&lab.work, ["pack-refs", "--all"]);
    let (home, _consumer) = lab::release_test_home(&lab);
    let before = repository(&lab.work);

    // When: status runs with the landed probe.
    let (landed, said) = status_landed(&lab, &home, "feat/alpha");

    // Then: the probe replayed the branch and answered, and the repository
    // holds every ref, object, metadata file and lock it held before, and no
    // other.
    assert_eq!(landed.as_deref(), Some("not-in-trunk"), "{said}");
    assert_eq!(
        repository(&lab.work),
        before,
        "the landed probe of a status changed the repository it read"
    );
}

#[test]
fn the_landed_probe_of_status_answers_while_a_stale_packed_refs_lock_stands() {
    // A writer killed while it holds `.git/packed-refs.lock` leaves the lock
    // behind, as the process that wrote those 701 commits did. A read takes
    // no ref lock, so it answers while one stands.
    // Given: an open branch, a trunk that moved on, packed refs, and the
    // lock a killed writer left.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.advance_upstream("advance\n");
    lab::git_output(&lab.work, ["pack-refs", "--all"]);
    let (home, _consumer) = lab::release_test_home(&lab);
    let lock = lab.work.join(".git/packed-refs.lock");
    std::fs::write(&lock, "").expect("leave a stale packed-refs lock");

    // When: status runs with the landed probe.
    let (landed, said) = status_landed(&lab, &home, "feat/alpha");

    // Then: the probe answered, and the lock is the one it found.
    assert_eq!(
        landed.as_deref(),
        Some("not-in-trunk"),
        "the landed probe of a status needed the packed-refs lock: {said}"
    );
    assert!(lock.exists(), "status removed a lock it did not take");
}
