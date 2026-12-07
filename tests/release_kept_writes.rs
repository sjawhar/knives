//! A recorded write's commit travels with the fork, and a forward `advance`
//! is a succession the composition gate reads.
//!
//! Each release write keeps its commit on the publish remote, under
//! `refs/knives-kept/`, and a cut in a clone that never made a write fetches
//! it from there, or from origin, before its gate reads it; a checkout whose
//! publish remote is another forge repository writes nothing. A member of
//! the previous cut that an `advance` moved its branch past, to a member of
//! the newest write that holds it, is superseded by that member while the
//! cut still holds it, whether or not the clone holds the write that listed
//! it; a member that no member of the newest write holds, or that the cut no
//! longer holds, is held to its lines as before.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use std::path::{Path, PathBuf};
use std::process::Output;

use knives::ids::CommitId;
use lab::{
    Lab, ReleaseOutput, commit_at, extend_branch, release_command, release_ran, release_test_home,
    text,
};

/// The release every write below is a write of.
const RELEASE: &str = "release/2026-08-04";
/// The release a clone that did not make those writes cuts next.
const NEXT: &str = "release/2026-08-05";
/// `alpha.txt` at the first tip of `feat/alpha`, and at the commit that
/// grows it: the later commit changes the line, word for word, so the
/// first tip's line is lost wherever its own lines are read.
const ALPHA_FIRST: &str = "first draft\n";
const ALPHA_GROWN: &str = "final text\n";
/// `beta.txt` at the first tip of `feat/beta`, and at the commit it is
/// rebuilt as, apart from that tip.
const BETA_FIRST: &str = "early notes\n";
const BETA_REBUILT: &str = "second attempt\n";

/// A fresh jj clone of the lab's origin at `name` under the lab's directory,
/// with `upstream` added and everything both remotes hold fetched: a clone of
/// the fork on a machine that made none of the writes the ledger records.
fn fresh_clone(lab: &Lab, name: &str) -> PathBuf {
    let clone = lab.temp_path().join(name);
    let (origin, path) = (
        lab.temp_origin().display().to_string(),
        clone.display().to_string(),
    );
    lab.jj_at(
        lab.temp_path(),
        ["git", "clone", origin.as_str(), path.as_str()],
    );
    lab.jj_at(
        &clone,
        ["config", "set", "--repo", "user.name", "Knives Lab"],
    );
    lab.jj_at(
        &clone,
        [
            "config",
            "set",
            "--repo",
            "user.email",
            "knives-lab@example.test",
        ],
    );
    let upstream = lab.upstream.display().to_string();
    lab.jj_at(
        &clone,
        ["git", "remote", "add", "upstream", upstream.as_str()],
    );
    lab.jj_at(&clone, ["git", "fetch", "--all-remotes"]);
    clone
}

/// `knives release <args>` run in the checkout `dir`, whatever its exit.
fn release_in(lab: &Lab, home: &tempfile::TempDir, dir: &Path, args: &[&str]) -> Output {
    release_command(lab, home, ReleaseOutput::Text, args)
        .current_dir(dir)
        .output()
        .expect("run knives release in the clone")
}

/// Whether the checkout `clone` holds `commit`.
fn holds(clone: &Path, commit: &CommitId) -> bool {
    knives::jj::Repo::open(clone)
        .expect("open the clone")
        .resolve_commit(commit.as_str())
        .is_ok()
}

/// The commit the bare repository `remote` keeps as
/// `refs/knives-kept/<namespace>/<commit>`, where it keeps one.
fn kept_on(remote: &Path, namespace: &str, commit: &CommitId) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(remote)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/knives-kept/{namespace}/{}", commit.as_str()),
        ])
        .output()
        .expect("run git rev-parse in the remote");
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Whether `commit` is a visible commit of the checkout `clone`, one that
/// `jj log` shows, rather than one it holds hidden.
fn visible_in(clone: &Path, commit: &CommitId) -> bool {
    knives::jj::commits_matching(clone, "all()")
        .expect("list visible commits")
        .contains(commit)
}

/// A `record: published` note on [`RELEASE`] naming its commit, as the
/// release owner writes one once its tag is pushed: the next release then
/// starts as its composition, which a cut of the same tree and parents names
/// anew.
fn mark_published(lab: &Lab, home: &tempfile::TempDir) {
    let noted = lab::knives(
        lab,
        home,
        &[
            "notch",
            RELEASE,
            "-m",
            "record: published as v1.0.0",
            "--evidence",
            commit_at(lab, RELEASE).as_str(),
            "--repo",
            "demo",
        ],
    );
    assert!(noted.status.success(), "{}", text(&noted));
}

/// Push `feat/alpha`, `feat/beta` and [`RELEASE`] to origin, and mark the
/// release published.
fn publish(lab: &Lab, home: &tempfile::TempDir) {
    for branch in ["feat/alpha", "feat/beta", RELEASE] {
        lab.push_branch(branch);
    }
    mark_published(lab, home);
}

#[test]
fn a_cut_after_a_forward_advance_is_written_in_a_clone_without_the_earlier_cut() {
    // Given: in the work checkout, the clone that made every write, a cut of
    // `feat/alpha` and `feat/beta`; `feat/alpha` grown by a commit that
    // changes the line its old tip added; `advance feat/alpha`; the advanced
    // release fixed by hand and adopted; the branches and the release pushed
    // and the release published.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", ALPHA_FIRST);
    lab.branch("feat/beta", "beta.txt", BETA_FIRST);
    let (home, _consumer) = release_test_home(&lab);
    release_ran(&lab, &home, &["cut", RELEASE]);
    let (earlier, old_alpha) = (commit_at(&lab, RELEASE), commit_at(&lab, "feat/alpha"));
    extend_branch(&lab, "feat/alpha", "alpha.txt", ALPHA_GROWN);
    let alpha = commit_at(&lab, "feat/alpha");
    release_ran(&lab, &home, &["advance", "feat/alpha"]);
    lab::edit_by_hand(&lab, RELEASE, &[("notes.txt", "notes by hand\n")]);
    lab::adopt(&lab, &home, RELEASE, "notes written by hand");
    publish(&lab, &home);
    // And: a clone of the fork made after that, which fetched only the
    // release and the branches; the publish remote keeps no write's commit,
    // as for writes an older knives recorded, so no fetch brings the cut.
    lab::forget_kept_writes(&lab.temp_origin());
    let clone = fresh_clone(&lab, "cutting");
    assert!(
        !holds(&clone, &earlier) && holds(&clone, &old_alpha),
        "fixture: the clone holds the old tip of `feat/alpha` and not the cut that lists it"
    );

    // When: the next release is cut there.
    let cut = release_in(&lab, &home, &clone, &["cut", NEXT]);

    // Then: it is written. The old tip of `feat/alpha` is superseded by the
    // tip the advance took, a member of the newest write that holds it, so
    // its lines that the later commit changed are no loss; the newer tip is
    // read as every member of the newest write is.
    let out = text(&cut);
    assert!(matches!(cut.status.code(), Some(0 | 1)), "{out}");
    assert!(!out.contains("refusing to cut"), "{out}");
    assert!(!out.contains("does not hold that commit"), "{out}");
    let parents = knives::jj::Repo::open(&clone)
        .expect("open the clone")
        .parents_of(NEXT)
        .expect("the next release is cut");
    assert!(parents.iter().any(|parent| parent.commit == alpha), "{out}");
}

#[test]
fn each_recorded_write_keeps_its_commit_on_the_publish_remote_for_a_clone_that_never_made_it() {
    // Given: in the work checkout, a cut of `feat/alpha` and `feat/beta`;
    // `feat/alpha` dropped; `feat/alpha` grown by a commit that changes the
    // line its old tip added, then included again; the release fixed by hand
    // and adopted; the branches and the release pushed and published.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", ALPHA_FIRST);
    lab.branch("feat/beta", "beta.txt", BETA_FIRST);
    let (home, _consumer) = release_test_home(&lab);
    release_ran(&lab, &home, &["cut", RELEASE]);
    let cut = commit_at(&lab, RELEASE);
    release_ran(&lab, &home, &["drop", "feat/alpha", "--why", "not ready"]);
    let dropped = commit_at(&lab, RELEASE);
    extend_branch(&lab, "feat/alpha", "alpha.txt", ALPHA_GROWN);
    release_ran(&lab, &home, &["include", "feat/alpha"]);
    let included = commit_at(&lab, RELEASE);
    lab::edit_by_hand(&lab, RELEASE, &[("notes.txt", "notes by hand\n")]);
    lab::adopt(&lab, &home, RELEASE, "notes written by hand");
    let adopted = commit_at(&lab, RELEASE);
    publish(&lab, &home);

    // Then: the publish remote keeps each write's commit under knives' own
    // namespace, the cut's, each edit's and the adopt's, though no branch or
    // tag names the cut or the edits.
    for (namespace, write) in [
        ("cuts", &cut),
        ("edits", &dropped),
        ("edits", &included),
        ("adopts", &adopted),
    ] {
        assert_eq!(
            kept_on(&lab.temp_origin(), namespace, write).as_deref(),
            Some(write.as_str()),
            "origin keeps no {namespace} ref at {}",
            write.short()
        );
    }

    // Given: a clone of the fork made after that, which fetched only the
    // release and the branches.
    let clone = fresh_clone(&lab, "reading");
    assert!(
        !holds(&clone, &cut),
        "fixture: the clone does not hold the cut"
    );

    // When: the next release is cut there.
    let next = release_in(&lab, &home, &clone, &["cut", NEXT]);

    // Then: the cut fetched the recorded writes it lacked from the publish
    // remote, and holds each hidden, as a write another clone replaced is;
    // its gate read the old tip of `feat/alpha` against the cut that lists
    // it: it is refused for the line that the later commit changed, which a
    // drop and an include carry no further, never as a member it cannot
    // read.
    let out = text(&next);
    for write in [&cut, &dropped, &included] {
        assert!(
            holds(&clone, write),
            "the clone did not fetch {}: {out}",
            write.short()
        );
        assert!(
            !visible_in(&clone, write),
            "the fetch made {} visible: {out}",
            write.short()
        );
    }
    assert_eq!(next.status.code(), Some(3), "{out}");
    assert!(!out.contains("does not hold that commit"), "{out}");
    assert!(out.contains(ALPHA_FIRST.trim_end()), "{out}");
}

#[test]
fn a_member_no_member_of_the_newest_write_descends_from_is_still_refused() {
    // Given: in the work checkout, a cut of `feat/alpha` and `feat/beta`;
    // `feat/alpha` grown by a commit that changes the line its old tip
    // added, and advanced; `feat/beta` rebuilt apart from its old tip, on
    // the trunk with that line changed, and advanced from its old tip by
    // `--from`; the old tip of `feat/beta` kept on origin under another
    // name; the branches and the release pushed and published.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", ALPHA_FIRST);
    lab.branch("feat/beta", "beta.txt", BETA_FIRST);
    let (home, _consumer) = release_test_home(&lab);
    release_ran(&lab, &home, &["cut", RELEASE]);
    let (earlier, old_alpha, old_beta) = (
        commit_at(&lab, RELEASE),
        commit_at(&lab, "feat/alpha"),
        commit_at(&lab, "feat/beta"),
    );
    extend_branch(&lab, "feat/alpha", "alpha.txt", ALPHA_GROWN);
    release_ran(&lab, &home, &["advance", "feat/alpha"]);
    lab.jj_work([
        "bookmark",
        "create",
        "keep/beta-first",
        "-r",
        old_beta.as_str(),
    ]);
    lab.push_branch("keep/beta-first");
    lab.jj_work(["new", "main@origin", "-m", "feat/beta, rebuilt"]);
    std::fs::write(lab.work_path().join("beta.txt"), BETA_REBUILT).expect("rebuild feat/beta");
    lab.jj_work([
        "bookmark",
        "set",
        "feat/beta",
        "-r",
        "@",
        "--allow-backwards",
    ]);
    lab.jj_work(["new"]);
    release_ran(
        &lab,
        &home,
        &["advance", "feat/beta", "--from", old_beta.as_str()],
    );
    publish(&lab, &home);
    // And: a clone of the fork made after that, which fetched only the
    // release and the branches; the publish remote keeps no write's commit,
    // as for writes an older knives recorded.
    lab::forget_kept_writes(&lab.temp_origin());
    let clone = fresh_clone(&lab, "cutting");
    assert!(
        !holds(&clone, &earlier) && holds(&clone, &old_alpha) && holds(&clone, &old_beta),
        "fixture: the clone holds both old tips and not the cut that lists them"
    );

    // When: the next release is cut there.
    let cut = release_in(&lab, &home, &clone, &["cut", NEXT]);

    // Then: it is refused for the old tip of `feat/beta`, which no member of
    // the newest write holds, though an advance replaced it: a drop that
    // `--allow-drop` states, as before. The old tip of `feat/alpha`, which
    // the advance moved its branch past, is no member it cannot read.
    let out = text(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!("--allow-drop {}", old_beta.short())),
        "{out}"
    );
    assert!(!out.contains("does not hold that commit"), "{out}");
    assert!(!out.contains(old_alpha.short()), "{out}");
}

#[test]
fn a_member_abandoned_after_its_branch_advanced_past_it_is_still_read() {
    // Given: a cut of `feat/alpha` and `feat/beta`; `feat/alpha` grown by a
    // commit that adds a file of its own, and advanced; then the old tip of
    // `feat/alpha` abandoned, so jj rebases the commit that grew it, and the
    // release with it, apart from that tip. The member of the newest write
    // still holds the old tip in its history, hidden, while the release
    // holds only its rewrite, which carries none of the old tip's lines.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", ALPHA_FIRST);
    lab.branch("feat/beta", "beta.txt", BETA_FIRST);
    let (home, _consumer) = release_test_home(&lab);
    release_ran(&lab, &home, &["cut", RELEASE]);
    let old_alpha = commit_at(&lab, "feat/alpha");
    extend_branch(&lab, "feat/alpha", "alpha-more.txt", ALPHA_GROWN);
    release_ran(&lab, &home, &["advance", "feat/alpha"]);
    lab.jj_work(["abandon", old_alpha.as_str()]);
    assert!(
        !knives::jj::Repo::open(&lab.work)
            .expect("open the work checkout")
            .is_ancestor(&old_alpha, &commit_at(&lab, RELEASE))
            .expect("read the release's history"),
        "fixture: the release no longer holds the old tip of `feat/alpha`"
    );

    // When: the next release is cut.
    let cut = release_in(&lab, &home, &lab.work, &["cut", NEXT]);

    // Then: it is refused for the old tip, whose lines the cut lacks: the
    // advance moved its branch past it, but the cut no longer holds it, so
    // it is read, not superseded, and nothing is cut.
    let out = text(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains(old_alpha.short()), "{out}");
    assert!(
        knives::jj::Repo::open(&lab.work)
            .expect("open the work checkout")
            .resolve_commit(NEXT)
            .is_err(),
        "{out}"
    );
}

#[test]
fn a_member_whose_branch_was_advanced_then_dropped_is_not_superseded() {
    // Given: a cut of `feat/alpha` and `feat/beta`; `feat/alpha` grown by a
    // commit that changes the line its old tip added, and advanced; then
    // `feat/alpha` dropped. The advanced tip holds the old tip in its
    // history, but no member of the newest write, the drop, does.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", ALPHA_FIRST);
    lab.branch("feat/beta", "beta.txt", BETA_FIRST);
    let (home, _consumer) = release_test_home(&lab);
    release_ran(&lab, &home, &["cut", RELEASE]);
    let old_alpha = commit_at(&lab, "feat/alpha");
    extend_branch(&lab, "feat/alpha", "alpha.txt", ALPHA_GROWN);
    release_ran(&lab, &home, &["advance", "feat/alpha"]);
    release_ran(&lab, &home, &["drop", "feat/alpha", "--why", "not ready"]);

    // When: the next release is cut.
    let cut = release_in(&lab, &home, &lab.work, &["cut", NEXT]);

    // Then: it is refused for the old tip of `feat/alpha`, a member of the
    // previous cut that nothing supersedes, and nothing is cut.
    let out = text(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains(old_alpha.short()), "{out}");
    assert!(
        knives::jj::Repo::open(&lab.work)
            .expect("open the work checkout")
            .resolve_commit(NEXT)
            .is_err(),
        "{out}"
    );

    // And: beta is rebased onto the advanced alpha tip outside knives. The
    // candidate now reaches the old alpha tip, but the newest write still
    // records beta before that rebase, which never descended from alpha.
    // Candidate ancestry alone must not turn the recorded drop into an
    // advance: alpha's changed line is still read against the earlier cut.
    lab.jj_work(["rebase", "-b", "feat/beta", "-d", "feat/alpha"]);
    let cut = release_in(&lab, &home, &lab.work, &["cut", NEXT]);
    let out = text(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains(old_alpha.short()), "{out}");
    assert!(
        knives::jj::Repo::open(&lab.work)
            .expect("open the work checkout")
            .resolve_commit(NEXT)
            .is_err(),
        "{out}"
    );
}

#[test]
fn a_write_the_split_release_remote_lacks_is_fetched_from_origin() {
    // Given: in the work checkout, a cut; `feat/alpha` grown and advanced;
    // the branches and the release pushed and published; the registry entry
    // with no `release` of its own, so each write kept its commit on origin.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", ALPHA_FIRST);
    lab.branch("feat/beta", "beta.txt", BETA_FIRST);
    let (home, _consumer) = release_test_home(&lab);
    release_ran(&lab, &home, &["cut", RELEASE]);
    let earlier = commit_at(&lab, RELEASE);
    extend_branch(&lab, "feat/alpha", "alpha.txt", ALPHA_GROWN);
    release_ran(&lab, &home, &["advance", "feat/alpha"]);
    publish(&lab, &home);
    // And: the registry entry then given a `release` remote, an empty bare
    // repository, and a clone of the fork with that remote too, which
    // fetched only the branches and the release from origin.
    let release_remote = lab.temp_path().join("release.git");
    let release_path = release_remote.to_str().expect("utf-8 release path");
    lab::git_output(lab.temp_path(), ["init", "--quiet", "--bare", release_path]);
    let registry = home.path().join("repos.toml");
    let entry = std::fs::read_to_string(&registry).expect("read the registry");
    std::fs::write(&registry, format!("{entry}release = \"{release_path}\"\n"))
        .expect("give the entry a release remote");
    let clone = fresh_clone(&lab, "cutting");
    lab.jj_at(&clone, ["git", "remote", "add", "release", release_path]);
    assert!(
        !holds(&clone, &earlier) && kept_on(&lab.temp_origin(), "cuts", &earlier).is_some(),
        "fixture: origin keeps the cut, and the clone does not hold it"
    );

    // When: the next release is cut there.
    let cut = release_in(&lab, &home, &clone, &["cut", NEXT]);

    // Then: the cut asked the publish remote, which keeps none of the
    // writes, then origin, and brought the cut from there.
    let out = text(&cut);
    assert!(holds(&clone, &earlier), "{out}");
    assert!(
        kept_on(&release_remote, "cuts", &earlier).is_none(),
        "{out}"
    );
    assert!(out.contains("fetched 1 recorded write(s)"), "{out}");
}

#[test]
fn a_write_from_a_checkout_whose_publish_remote_is_another_repository_is_refused() {
    // Given: a work checkout whose `origin`, the publish remote of an entry
    // with no `release` of its own, names another forge repository than the
    // registry's `origin`, which git would push to.
    const STRANGER: &str = "https://forge.invalid/stranger/work.git";
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", ALPHA_FIRST);
    lab.branch("feat/beta", "beta.txt", BETA_FIRST);
    let (home, _consumer) = release_test_home(&lab);
    lab::git_output(&lab.work, ["remote", "set-url", "origin", STRANGER]);
    let operations = lab::operation_ids(&lab.work);

    // When: a release is cut there.
    let cut = release_in(&lab, &home, &lab.work, &["cut", RELEASE]);

    // Then: it is refused before anything is written, naming the remote, the
    // registry's URL for it, and the command that sets it.
    let out = text(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!("origin remote is {STRANGER}")),
        "{out}"
    );
    assert!(
        out.contains("remote set-url origin https://forge.invalid/acme/work.git"),
        "{out}"
    );
    assert_eq!(lab::operation_ids(&lab.work), operations, "{out}");
    assert!(
        knives::jj::Repo::open(&lab.work)
            .expect("open the work checkout")
            .resolve_commit(RELEASE)
            .is_err(),
        "{out}"
    );
}
