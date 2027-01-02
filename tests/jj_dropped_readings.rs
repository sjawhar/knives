//! The readings that write commits in a jj-lib transaction they drop: a
//! replay onto a release, the paths a resolution's change is not carried
//! at, whether a release holds a write rebased, the measure of a
//! resolution against a fresh automerge, and a cut's or an edit's audit
//! candidate.
//!
//! Each runs on a reading whose commit store keeps what it writes in
//! memory, so it leaves every file of the repository as it was: jj-lib's
//! git backend took `packed-refs.lock` and the lock of a `refs/jj/keep/`
//! ref for each commit it wrote, and a process stopped while it held them
//! left both behind. Each answers as it did when its commits went into the
//! repository.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::detect::landed::RebaseOutcome;
use knives::ids::CommitId;
use knives::jj::{self, Repo, ResolutionBaseline};
use lab::{Lab, commit_at, files_changed_since, jj as run_jj, repository_files};
use std::process::Command;

/// Commits on a trunk commit `base`: `change` adds `change.txt`; `lacks`
/// adds `other.txt` only; `holds` adds the same `change.txt` on its own;
/// `conflicts` adds another `change.txt`; `rebuilt` is `lacks` with
/// `change.txt` added, the change rebased onto it; `merged` is jj's merge
/// of `lacks` and `change`; `resolved` is that merge with `other.txt`
/// edited. The refs are packed, so a ref update takes `packed-refs.lock`.
struct Shapes {
    lab: Lab,
    base: CommitId,
    change: CommitId,
    lacks: CommitId,
    holds: CommitId,
    conflicts: CommitId,
    rebuilt: CommitId,
    merged: CommitId,
    resolved: CommitId,
}

fn shapes() -> Shapes {
    let lab = Lab::new();
    lab.branch("feat/change", "change.txt", "change\n");
    lab.branch("rel/lacks", "other.txt", "other\n");
    lab.branch("rel/holds", "change.txt", "change\n");
    lab.branch("rel/conflicts", "change.txt", "another change\n");
    let work = &lab.work;
    run_jj(work, ["new", "-r", "rel/lacks", "-m", "rel/rebuilt"]);
    std::fs::write(work.join("change.txt"), "change\n").expect("write change.txt");
    run_jj(work, ["bookmark", "create", "rel/rebuilt", "-r", "@"]);
    run_jj(
        work,
        [
            "new",
            "-r",
            "rel/lacks",
            "-r",
            "feat/change",
            "-m",
            "rel/merged",
        ],
    );
    run_jj(work, ["bookmark", "create", "rel/merged", "-r", "@"]);
    run_jj(
        work,
        [
            "new",
            "-r",
            "rel/lacks",
            "-r",
            "feat/change",
            "-m",
            "rel/resolved",
        ],
    );
    std::fs::write(work.join("other.txt"), "fixed\n").expect("write other.txt");
    run_jj(work, ["bookmark", "create", "rel/resolved", "-r", "@"]);
    run_jj(work, ["new", "-r", "main@origin"]);
    let packed = Command::new("git")
        .args(["pack-refs", "--all"])
        .current_dir(&lab.work)
        .output()
        .expect("pack the refs");
    assert!(packed.status.success(), "git pack-refs: {packed:?}");
    Shapes {
        base: commit_at(&lab, "main@origin"),
        change: commit_at(&lab, "feat/change"),
        lacks: commit_at(&lab, "rel/lacks"),
        holds: commit_at(&lab, "rel/holds"),
        conflicts: commit_at(&lab, "rel/conflicts"),
        rebuilt: commit_at(&lab, "rel/rebuilt"),
        merged: commit_at(&lab, "rel/merged"),
        resolved: commit_at(&lab, "rel/resolved"),
        lab,
    }
}

#[test]
fn a_replay_onto_a_release_writes_nothing_and_reads_each_outcome() {
    // Given: the shapes, and a reading of them
    let shapes = shapes();
    let repo = Repo::open(&shapes.lab.work).expect("open the fixture");
    let before = repository_files(&shapes.lab.work);

    // When: the change is replayed from its base onto each release
    let outcome = |target: &CommitId| {
        repo.base_replay_outcome(&shapes.change, &shapes.base, target)
            .expect("replay the change")
    };

    // Then: each answer is the replay's, and no file of the repository
    // changed
    assert_eq!(outcome(&shapes.lacks), RebaseOutcome::CleanNonEmpty);
    assert_eq!(outcome(&shapes.holds), RebaseOutcome::Empty);
    assert_eq!(outcome(&shapes.conflicts), RebaseOutcome::Conflicted);
    let changed = files_changed_since(&shapes.lab.work, &before);
    assert!(changed.is_empty(), "the replays wrote {changed:?}");
}

#[test]
fn the_paths_a_resolution_is_not_carried_at_are_read_without_a_write() {
    // Given: the shapes, and a reading of them
    let shapes = shapes();
    let repo = Repo::open(&shapes.lab.work).expect("open the fixture");
    let before = repository_files(&shapes.lab.work);

    // When: the change, measured from its base, is read onto a release that
    // lacks it and onto one that holds it
    let uncarried = |onto: &CommitId| {
        repo.uncarried_resolution_paths(
            ResolutionBaseline::Written(&shapes.base),
            &shapes.change,
            onto,
        )
        .expect("read the uncarried paths")
    };

    // Then: only the release that lacks it misses its path, and no file of
    // the repository changed
    assert_eq!(uncarried(&shapes.lacks), ["change.txt"]);
    assert_eq!(uncarried(&shapes.holds), Vec::<String>::new());
    let changed = files_changed_since(&shapes.lab.work, &before);
    assert!(changed.is_empty(), "the reading wrote {changed:?}");
}

#[test]
fn whether_a_release_holds_a_write_rebased_is_read_without_a_write() {
    // Given: the shapes, and a reading of them
    let shapes = shapes();
    let repo = Repo::open(&shapes.lab.work).expect("open the fixture");
    let before = repository_files(&shapes.lab.work);

    // When: the change, a write whose one parent is the base, is rebased
    // onto the release that lacks it
    let composed = [shapes.base.clone()];
    let members = [shapes.lacks.clone()];
    let holds = |release: &CommitId| {
        repo.holds_rebased_write((&shapes.change, &composed), &members, release)
            .expect("read the rebased write")
    };

    // Then: the release with the change on top holds it, the release alone
    // does not, and no file of the repository changed
    assert!(holds(&shapes.rebuilt));
    assert!(!holds(&shapes.lacks));
    let changed = files_changed_since(&shapes.lab.work, &before);
    assert!(changed.is_empty(), "the reading wrote {changed:?}");
}

#[test]
fn a_resolution_measured_against_a_fresh_automerge_writes_nothing() {
    // Given: the shapes, and a reading of them
    let shapes = shapes();
    let repo = Repo::open(&shapes.lab.work).expect("open the fixture");
    let before = repository_files(&shapes.lab.work);

    // When: the merge with `other.txt` edited is measured against a fresh
    // automerge of its parents
    let parents = [shapes.lacks.clone(), shapes.change.clone()];
    let measured = jj::resolution_changes(
        &repo,
        ResolutionBaseline::Automerge(&parents),
        &shapes.resolved,
    )
    .expect("measure the resolution");

    // Then: the one change is beyond the conflicts, with the file the
    // automerge held, and no file of the repository changed
    assert!(measured.resolved.is_empty(), "{measured:?}");
    assert_eq!(measured.beyond, ["other.txt"]);
    assert_eq!(
        measured.baseline.get("other.txt"),
        Some(&vec![b"other\n".to_vec()])
    );
    let changed = files_changed_since(&shapes.lab.work, &before);
    assert!(changed.is_empty(), "the measure wrote {changed:?}");
}

#[test]
fn a_cut_candidate_and_an_edit_candidate_are_built_without_a_write() {
    // Given: the shapes, and a reading of them
    let shapes = shapes();
    let repo = Repo::open(&shapes.lab.work).expect("open the fixture");
    let merged = repo.write_facts(&shapes.merged).expect("read jj's merge");
    let before = repository_files(&shapes.lab.work);
    let parents = vec![shapes.lacks.clone(), shapes.change.clone()];

    // When: a cut of a fresh merge of the two parents is built for its audit
    let cut = jj::candidate_release(
        &shapes.lab.work,
        jj::CutSpec {
            source: None,
            parents: parents.clone(),
            carriers: Vec::new(),
            message: "fixture cut".to_owned(),
        },
    )
    .expect("build the cut candidate");

    // Then: it is jj's merge of them, with no conflict
    let facts = cut.facts();
    assert_eq!(facts.parents, parents);
    assert_eq!(facts.tree, merged.tree);
    assert_eq!(
        cut.conflicted_files().expect("read its conflicts"),
        Vec::<String>::new()
    );
    assert!(
        cut.same_path_value(&shapes.merged, "change.txt")
            .expect("read its file")
    );
    drop(cut);

    // When: an edit of jj's merge onto the same parents is built for its
    // check
    let write = jj::ReleaseWrite {
        source: Some(&shapes.merged),
        parents: &parents,
        measured: jj::Measured::WithoutCarriers(&[]),
        message: None,
        bookmark: None,
        publish_remote: None,
        earlier: &[],
        operation: "fixture edit",
    };
    let record = jj::EditRecord {
        brought: &[],
        trunk: None,
    };
    let edit = jj::edit_candidate(&shapes.lab.work, &write, record).expect("build the edit");

    // Then: it holds the merge's tree, and neither build changed a file of
    // the repository
    let facts = edit.facts();
    assert_eq!(facts.parents, parents);
    assert_eq!(facts.tree, merged.tree);
    drop(edit);
    let changed = files_changed_since(&shapes.lab.work, &before);
    assert!(changed.is_empty(), "the candidates wrote {changed:?}");
}
