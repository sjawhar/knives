//! `knives release cut NAME --at REV`: a release cut outside knives recorded
//! as NAME's cut by one command, with no new commit, no temporary name and no
//! throwaway cut.
//!
//! The record is the cut event a knives cut writes, so `adopt`, the edit
//! verbs and another machine's `audit` read the release as recorded. Refused,
//! writing nothing: a conflicted commit, a commit that shares no history with
//! the trunk, one that merges no member, a name that sorts before a release
//! the series already holds or records, a change no member explains, and a
//! release made as merges on its previous release. A parent the trunk holds
//! is never a member. The same commit recorded again writes nothing, and
//! records of one name run at once take turns. A record is held against the
//! newest write of the newest release the ledger records, so a member that
//! `include` added since that release's cut is held too. A clone that does
//! not hold that write is refused, naming it and the fetch. A fix by hand is
//! held file by file, each file against its reference: the newest recorded
//! write that holds the file with no conflict, so a write that leaves the
//! file conflicted neither ends the hold nor stands for the fix. A file's
//! hold ends where its reference no longer holds the adopt's content there.
//! A deletion is content: a commit that holds a file the fix deleted lacks
//! the fix. A clone that cannot measure the fix, as where it does not hold
//! the adopt's commit, holds each named file to what its reference holds
//! there, nothing included. The adopt event lists the files of its fix
//! whole, so a path that holds a separator reads back whole; an older adopt
//! event names them in its text alone, and such a clone holds each path
//! that a list of up to 16 pieces may name. A list of more pieces does not
//! read whole there, nor does a list of files resolved by hand that another
//! part follows, as the list may end there or name a path that holds that
//! part, so the record is refused, naming the adopt, and its fetch where
//! this repository does not hold the adopt and origin or the publish remote
//! has a branch or tag at it, else `--allow-drop` alone, and saying that `--allow-drop` is the last resort,
//! as it waives the record's other checks too; or recorded under
//! `--allow-drop` with the drop stated. A record that lacks a file with no
//! reference here is told to fetch the write where the walk for that
//! reference stopped where origin or the publish remote has it, and keeps
//! the adopt of the new content where neither does.
//! A published name that the publish remote lacks is not recorded until it
//! is pushed, and the refusal gives the commands. A printed command quotes
//! the name for the shell.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use std::path::Path;
use std::process::{Output, Stdio};

use knives::ids::CommitId;
use knives::ledger::{Entry, Kind, Ledger, RecordedParent};
use lab::{Lab, commit_at, file_at_revision, knives_release, release_test_home};

/// A release of the default series.
const RELEASE: &str = "release/2026-08-04";

/// The first cut of series `old`: the previous release of [`NEXT`].
const PREVIOUS: &str = "release/old/2026-08-04";

/// Series `old`'s next release, made by hand on [`PREVIOUS`].
const NEXT: &str = "release/old/2026-08-05";

fn text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The fork's ledger entries, as the release homes keep them.
fn ledger_entries(home: &tempfile::TempDir) -> Vec<Entry> {
    Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries
}

/// The newest event the ledger records about `name`.
fn newest_event(home: &tempfile::TempDir, name: &str) -> Entry {
    let entries = ledger_entries(home);
    entries
        .iter()
        .rev()
        .find(|entry| entry.kind == Kind::Event && entry.subject.as_deref() == Some(name))
        .cloned()
        .unwrap_or_else(|| panic!("no event about {name}: {entries:?}"))
}

/// Every bookmark in the work checkout, local and remote, with its commit.
fn bookmarks(lab: &Lab) -> knives::detect::BookmarkTips {
    knives::jj::Repo::open(lab.work_path())
        .expect("open the work checkout")
        .bookmark_tips()
        .expect("read bookmark tips")
}

/// Every visible commit in the work checkout.
fn visible_commits(lab: &Lab) -> Vec<CommitId> {
    let mut commits =
        knives::jj::commits_matching(lab.work_path(), "all()").expect("list visible commits");
    commits.sort();
    commits
}

/// The commit of the work checkout's `revision`, a revset that names one.
fn commit_of(lab: &Lab, revision: &str) -> CommitId {
    CommitId::new(lab.revision(lab.work_path(), revision, "commit_id").trim())
}

/// `feat/alpha` and `feat/beta` on the trunk, merged by hand as
/// [`RELEASE`] and pushed to the publish remote: a release no knives cut
/// wrote, which the ledger does not record. It is what a release is, a flat
/// merge of its members, with no trunk parent.
fn hand_cut_lab() -> (Lab, tempfile::TempDir) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.jj_work(["new", "-r", "feat/alpha", "-r", "feat/beta", "-m", RELEASE]);
    lab.jj_work(["bookmark", "create", RELEASE, "-r", "@"]);
    lab.jj_work(["new"]);
    lab.push_branch(RELEASE);
    let (home, _consumer) = release_test_home(&lab);
    (lab, home)
}

/// `knives release cut <name> --at <commit>`, whatever its exit.
fn record(lab: &Lab, home: &tempfile::TempDir, name: &str, commit: &CommitId) -> Output {
    knives_release(lab, home, &["cut", name, "--at", commit.as_str()])
}

/// [`record`] in series `old`.
fn record_in_series(lab: &Lab, home: &tempfile::TempDir, name: &str, revision: &str) -> Output {
    knives_release(
        lab,
        home,
        &["--series", "old", "cut", name, "--at", revision],
    )
}

/// The line `cut --at` prints once it recorded `name` at `commit`.
fn recorded_line(name: &str, commit: &CommitId) -> String {
    format!(
        "demo: recorded {name} at {} as its cut; nothing was committed",
        commit.short()
    )
}

#[test]
fn a_hand_cut_release_is_recorded_by_one_command() {
    // Given: a release merged by hand and pushed to the publish remote,
    // which no ledger entry records, so adopt has no write to replace.
    let (lab, home) = hand_cut_lab();
    let commit = commit_at(&lab, RELEASE);
    let refused = knives_release(&lab, &home, &["adopt", RELEASE]);
    assert_eq!(refused.status.code(), Some(3), "{}", text(&refused));
    assert!(
        text(&refused).contains("cut the release first"),
        "{}",
        text(&refused)
    );
    let (entries, refs, commits) = (
        ledger_entries(&home),
        bookmarks(&lab),
        visible_commits(&lab),
    );

    // When: the release is recorded at its commit.
    let recorded = record(&lab, &home, RELEASE, &commit);

    // Then: it exits 0 and says so, with no push to make: the publish remote
    // holds the name.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(out.contains(&recorded_line(RELEASE, &commit)), "{out}");
    assert!(!out.contains("push release/"), "{out}");

    // And: the ledger gains exactly one entry, the cut event, whose evidence
    // starts with the commit; no bookmark moved and no commit was made.
    let after = ledger_entries(&home);
    assert_eq!(after.len(), entries.len() + 1, "{after:?}");
    let event = newest_event(&home, RELEASE);
    assert!(
        event
            .text
            .starts_with(&format!("cut {RELEASE} as {} ", commit.short())),
        "{event:?}"
    );
    assert!(
        event.text.contains("; recorded: composed outside knives"),
        "{event:?}"
    );
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(commit.as_str()),
        "{event:?}"
    );
    assert_eq!(bookmarks(&lab), refs, "{out}");
    assert_eq!(visible_commits(&lab), commits, "{out}");

    // And: adopt now reads the release as its recorded cut.
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    assert!(
        text(&adopted).contains("nothing to adopt"),
        "{}",
        text(&adopted)
    );
}

#[test]
fn a_record_that_supersedes_a_release_with_a_stale_parent_exits_on_its_own_result() {
    // Given: knives cut `feat/base` and `feat/pr`, stacked on it, as
    // RELEASE; then `feat/base` took `feat/pr` by moving onto it and went on
    // with a commit, `feat/pr`'s bookmark kept. RELEASE's parent at
    // `feat/base`'s old tip now carries no bookmark: a stale parent, a
    // finding of the plan of RELEASE.
    let lab = Lab::new();
    lab.branch("feat/base", "base.txt", "base\n");
    lab.jj_work(["new", "-r", "feat/base", "-m", "feat/pr"]);
    std::fs::write(lab.work.join("pr.txt"), "pr\n").expect("write feat/pr");
    lab.jj_work(["bookmark", "create", "feat/pr", "-r", "@"]);
    lab.jj_work(["new"]);
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.jj_work(["bookmark", "set", "feat/base", "-r", "feat/pr"]);
    lab.jj_work(["new", "-r", "feat/base", "-m", "feat/base goes on"]);
    std::fs::write(lab.work.join("after.txt"), "after\n").expect("write feat/base");
    lab.jj_work(["bookmark", "set", "feat/base", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin", "-r", "feat/base", "-m", "next"]);
    let next = commit_of(&lab, "@");
    lab.jj_work(["new"]);

    // When: a hand merge of the trunk and `feat/base` is recorded as the
    // next release.
    let recorded = record(&lab, &home, "release/2026-08-05", &next);

    // Then: it is recorded and exits 0: the stale parent is RELEASE's,
    // which the record supersedes.
    let out = text(&recorded);
    assert!(
        out.contains(&recorded_line("release/2026-08-05", &next)),
        "{out}"
    );
    assert_eq!(recorded.status.code(), Some(0), "{out}");
}

#[test]
fn a_record_of_a_stacked_member_without_its_base_counts_the_bases_work_as_its_own() {
    // Given: `feat/pr`, stacked on `feat/base`, and hand merges of the trunk
    // and `feat/pr` alone, one as it merges and one with `feat/base`'s file
    // removed by hand: `feat/base` is left out, its commit riding in under
    // `feat/pr`.
    for drops in [false, true] {
        let lab = Lab::new();
        lab.branch("feat/base", "base.txt", "base\n");
        lab.jj_work(["new", "-r", "feat/base", "-m", "feat/pr"]);
        std::fs::write(lab.work.join("pr.txt"), "pr\n").expect("write feat/pr");
        lab.jj_work(["bookmark", "create", "feat/pr", "-r", "@"]);
        lab.jj_work(["new", "-r", "main@origin", "-r", "feat/pr", "-m", "release"]);
        if drops {
            std::fs::remove_file(lab.work.join("base.txt")).expect("drop base.txt");
        }
        // `jj new` snapshots the merge, with the removal, before it is read.
        lab.jj_work(["new"]);
        let release = commit_of(&lab, "@-");
        let (home, _consumer) = release_test_home(&lab);

        // When: it is recorded.
        let recorded = record(&lab, &home, RELEASE, &release);

        // Then: `feat/pr`'s own change from the trunk holds `feat/base`'s
        // file: the merge that holds it is recorded, exit 0, and the one
        // that dropped it is refused, exit 3, naming `feat/pr` and the file.
        let out = text(&recorded);
        if drops {
            assert_eq!(recorded.status.code(), Some(3), "{out}");
            assert!(
                out.lines().any(|line| {
                    line.contains("!! feat/pr")
                        && line.contains(
                            "the cut tree is missing or diverges from the member's content",
                        )
                }),
                "{out}"
            );
            assert!(out.contains("base.txt:1: added line lost ‹base›"), "{out}");
        } else {
            assert!(out.contains(&recorded_line(RELEASE, &release)), "{out}");
            assert_eq!(recorded.status.code(), Some(0), "{out}");
        }
    }
}

#[test]
fn recording_an_absent_name_makes_its_bookmark_at_the_commit() {
    // Given: a release merged by hand that no ref names.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.jj_work([
        "new",
        "-r",
        "main@origin",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (home, _consumer) = release_test_home(&lab);
    let refs = bookmarks(&lab);

    // When: it is recorded as a name no ref holds.
    let recorded = record(&lab, &home, RELEASE, &commit);

    // Then: it exits 0, the local bookmark names the commit, no other
    // bookmark moved, and the line says how to push the name.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert_eq!(commit_at(&lab, RELEASE), commit, "{out}");
    let mut after = bookmarks(&lab);
    after.retain(|reference, _| reference.branch().as_str() != RELEASE);
    assert_eq!(after, refs, "{out}");
    assert!(
        out.contains(&format!(
            "{}; push {RELEASE} with jj git push --remote origin --bookmark {RELEASE}",
            recorded_line(RELEASE, &commit)
        )),
        "{out}"
    );
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(commit.as_str())
    );
}

#[test]
fn a_record_whose_event_fails_after_it_made_the_bookmark_names_a_heading_held_twice_once() {
    // Given: alpha, and beta, whose changelog's one `[Unreleased]` section
    // holds `### Added` twice, merged by hand at a commit no ref names; and
    // a state file nobody can read, which the record reads to name who
    // records its event, after it made the bookmark.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch(
        "feat/beta",
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- Beta's addition.\n\n### Added\n\n\
         - An earlier addition.\n",
    );
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (home, _consumer) = release_test_home(&lab);
    std::fs::write(home.path().join("state.json"), "{not json").expect("corrupt state");

    // When: an anonymous terminal user records it as a name no ref holds.
    let output = lab::release_command(
        &lab,
        &home,
        lab::ReleaseOutput::Text,
        &["cut", RELEASE, "--at", commit.as_str()],
    )
    .output()
    .expect("run knives release cut --at");

    // Then: the command exits with the record's failure, the bookmark it
    // made names the commit, and one line names the file and the heading,
    // for that commit.
    let out = text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains("state.json"), "{out}");
    assert_eq!(commit_at(&lab, RELEASE), commit, "{out}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.matches("[Unreleased] holds").count(), 1, "{out}");
    assert!(
        stdout.contains(
            "  CHANGELOG.md: [Unreleased] holds `### Added` twice; knives changed no line for \
             it; join them by hand before you push\n"
        ),
        "{out}"
    );
}

#[test]
fn the_push_a_record_prints_quotes_a_name_the_shell_would_read_apart() {
    // Given: a release merged by hand that no ref names, and a name whose
    // label holds a quote and a dollar sign, as the series' grammar allows.
    const NAME: &str = "release/2026-08-04-it's-$HOME";
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (home, _consumer) = release_test_home(&lab);

    // When: it is recorded under that name.
    let recorded = record(&lab, &home, NAME, &commit);

    // Then: it exits 0, and the push it prints holds the name as one shell
    // word: in single quotes, its own quote written '\''.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&format!(
            "{}; push {NAME} with jj git push --remote origin --bookmark \
             'release/2026-08-04-it'\\''s-$HOME'\n",
            recorded_line(NAME, &commit)
        )),
        "{out}"
    );
}

#[test]
fn recording_again_at_the_same_commit_writes_nothing() {
    // Given: a release cut by hand and recorded once.
    let (lab, home) = hand_cut_lab();
    let commit = commit_at(&lab, RELEASE);
    let first = record(&lab, &home, RELEASE, &commit);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first));
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded again at the same commit.
    let again = record(&lab, &home, RELEASE, &commit);

    // Then: it exits 0, says it is already recorded, and writes nothing.
    let out = text(&again);
    assert_eq!(again.status.code(), Some(0), "{out}");
    assert!(out.contains("is already recorded"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

#[test]
fn a_name_older_than_the_newest_recorded_cut_is_refused() {
    // Given: a knives cut of `release/2026-08-05`, which the ledger records,
    // whose local bookmark is then forgotten, so only the ledger names it,
    // and a release merged by hand that no ref names.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(cut.status.success(), "{}", text(&cut));
    lab.jj_work(["bookmark", "forget", "release/2026-08-05"]);
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: the hand merge is recorded under the older name.
    let recorded = record(&lab, &home, RELEASE, &commit);

    // Then: it is refused, the newer name named with the ledger as what
    // holds it, and nothing is written.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(
            "refusing to record release/2026-08-04: release/2026-08-05 sorts after it, and the \
             ledger records a cut or edit of it"
        ),
        "{out}"
    );
    assert!(out.contains("the older name first"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

#[test]
fn a_conflicted_commit_is_refused() {
    // Given: a merge made by hand of two branches that write one file each
    // their own way, left conflicted, which no ref names.
    let lab = Lab::new();
    lab.branch("feat/alpha", "shared.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "beta\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (home, _consumer) = release_test_home(&lab);
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded.
    let recorded = record(&lab, &home, RELEASE, &commit);

    // Then: it is refused, the conflicted file named, and nothing is
    // written.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: {RELEASE} at {} still has 1 conflicted file(s), so it is not resolved yet; \
             resolve them, then record it:\n    shared.txt\n",
            commit.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

#[test]
fn a_commit_that_shares_no_history_with_the_trunk_is_refused() {
    // Given: a commit made on a history of its own, which no ref names: it
    // holds none of the trunk, so it is no release of the series.
    let lab = Lab::new();
    lab.jj_work(["new", "-r", "root()", "-m", "an unrelated history"]);
    std::fs::write(lab.work_path().join("other.txt"), "other\n").expect("write other.txt");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (home, _consumer) = release_test_home(&lab);
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded as the series' release.
    let recorded = record(&lab, &home, RELEASE, &commit);

    // Then: it is refused, and nothing is written.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

#[test]
fn the_root_commit_is_refused() {
    // Given: the repository's root commit, which has no parent and no file.
    let lab = Lab::new();
    let root = commit_of(&lab, "root()");
    let (home, _consumer) = release_test_home(&lab);
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded as a release.
    let recorded = record(&lab, &home, RELEASE, &root);

    // Then: it is refused, and nothing is written.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

#[test]
fn a_change_no_member_explains_is_refused_outside_a_stacked_series() {
    // Given: RELEASE recorded, then the next release merged by hand of three
    // branches, with a file added in the merge itself that no member has.
    let (lab, home) = hand_cut_lab();
    let first = record(&lab, &home, RELEASE, &commit_at(&lab, RELEASE));
    assert_eq!(first.status.code(), Some(0), "{}", text(&first));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/gamma",
        "-m",
        "the next release, merged by hand",
    ]);
    std::fs::write(lab.work_path().join("unexplained.txt"), "no member\n")
        .expect("write unexplained.txt");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded.
    let recorded = record(&lab, &home, "release/2026-08-05", &commit);

    // Then: it is refused, naming the file no member or trunk explains, and
    // nothing is written.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(out.contains("unexplained.txt"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

#[test]
fn a_reviewed_resolution_only_new_file_can_be_recorded_at_its_cut() {
    // The previous cut and each member lack the file; only the new merge
    // resolution creates it, as in the published 60c09c1f cut.
    let (lab, home) = hand_cut_lab();
    let previous = record(&lab, &home, RELEASE, &commit_at(&lab, RELEASE));
    assert_eq!(previous.status.code(), Some(0), "{}", text(&previous));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/gamma",
        "-m",
        "reviewed resolution",
    ]);
    std::fs::write(lab.work_path().join("guard.txt"), "reviewed resolution\n")
        .expect("write the new file");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let name = "release/2026-08-05";

    let refused = record(&lab, &home, name, &commit);
    assert_eq!(refused.status.code(), Some(3), "{}", text(&refused));
    assert!(text(&refused).contains("guard.txt"), "{}", text(&refused));
    let decision = knives_release(
        &lab,
        &home,
        &[
            "decide",
            name,
            "--at",
            commit.as_str(),
            "--path",
            "guard.txt",
            "--evidence",
            "https://example.com/review",
            "--resolution-only",
        ],
    );
    assert_eq!(decision.status.code(), Some(0), "{}", text(&decision));
    let recorded = record(&lab, &home, name, &commit);
    assert!(
        matches!(recorded.status.code(), Some(0 | 1)),
        "{}",
        text(&recorded)
    );
    assert!(
        text(&recorded).contains("as its cut"),
        "{}",
        text(&recorded)
    );
    assert_eq!(
        newest_event(&home, name).anchor.as_deref(),
        Some(commit.as_str())
    );
}

#[test]
fn a_resolution_decision_is_bound_to_the_file_its_bytes_and_a_new_file() {
    // The cut adds a new resolution file, guard.txt, and also drifts an
    // existing file, alpha.txt, that feat/alpha holds. A resolution decision
    // explains only the new file at its exact bytes.
    let (lab, home) = hand_cut_lab();
    let previous = record(&lab, &home, RELEASE, &commit_at(&lab, RELEASE));
    assert_eq!(previous.status.code(), Some(0), "{}", text(&previous));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/gamma",
        "-m",
        "reviewed resolution",
    ]);
    std::fs::write(lab.work_path().join("guard.txt"), "reviewed resolution\n")
        .expect("write the new file");
    // alpha.txt exists on feat/alpha; changing it in the merge is drift of
    // an existing file, which a resolution decision must never explain.
    std::fs::write(lab.work_path().join("alpha.txt"), "drifted in the merge\n")
        .expect("drift the existing file");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let name = "release/2026-08-06";
    let decide = |path: &str| {
        knives_release(
            &lab,
            &home,
            &[
                "decide",
                name,
                "--at",
                commit.as_str(),
                "--path",
                path,
                "--evidence",
                "https://example.com/review",
                "--resolution-only",
            ],
        )
    };

    // A decision for the drifting existing file does not explain it: still refused.
    assert_eq!(decide("alpha.txt").status.code(), Some(0));
    let existing = record(&lab, &home, name, &commit);
    assert_eq!(existing.status.code(), Some(3), "{}", text(&existing));
    assert!(text(&existing).contains("alpha.txt"), "{}", text(&existing));

    // With the new file decided too, the drifting existing file still refuses it.
    assert_eq!(decide("guard.txt").status.code(), Some(0));
    let still = record(&lab, &home, name, &commit);
    assert_eq!(still.status.code(), Some(3), "{}", text(&still));
    assert!(text(&still).contains("alpha.txt"), "{}", text(&still));
    assert!(
        text(&still).contains("guard.txt: reviewed new resolution file decided"),
        "{}",
        text(&still)
    );
}

#[test]
fn a_resolution_decision_with_other_bytes_does_not_explain_the_new_file() {
    // A decision recorded against the wrong bytes of the new file leaves it
    // unexplained, as the file-bound decision record is bound to exact bytes.
    let (lab, home) = hand_cut_lab();
    let previous = record(&lab, &home, RELEASE, &commit_at(&lab, RELEASE));
    assert_eq!(previous.status.code(), Some(0), "{}", text(&previous));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/gamma",
        "-m",
        "reviewed resolution",
    ]);
    std::fs::write(lab.work_path().join("guard.txt"), "reviewed resolution\n")
        .expect("write the new file");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    // A second commit holds the same new file with different bytes; a
    // decision at it binds a different SHA-256 for guard.txt.
    lab.jj_work(["new", "-r", commit.as_str(), "-m", "other bytes"]);
    std::fs::write(lab.work_path().join("guard.txt"), "other bytes\n")
        .expect("rewrite the new file");
    lab.jj_work(["new"]);
    let other = commit_of(&lab, "@-");
    let name = "release/2026-08-07";

    let decision = knives_release(
        &lab,
        &home,
        &[
            "decide",
            name,
            "--at",
            other.as_str(),
            "--path",
            "guard.txt",
            "--evidence",
            "https://example.com/review",
            "--resolution-only",
        ],
    );
    assert_eq!(decision.status.code(), Some(0), "{}", text(&decision));
    let refused = record(&lab, &home, name, &commit);
    assert_eq!(refused.status.code(), Some(3), "{}", text(&refused));
    assert!(text(&refused).contains("guard.txt"), "{}", text(&refused));

    // Bind the same wrong hash to the actual commit in a separate event.
    // This isolates the hash check from the commit check.
    let ledger = Ledger::at(lab::ledger_path(home.path()));
    let mut wrong = ledger
        .read()
        .expect("read ledger")
        .entries
        .into_iter()
        .find(|entry| !entry.resolution_files.is_empty())
        .expect("resolution decision");
    wrong.resolution_files[0].cut = commit.as_str().to_owned();
    ledger.append(&wrong).expect("write wrong-hash decision");
    let refused = record(&lab, &home, name, &commit);
    assert_eq!(refused.status.code(), Some(3), "{}", text(&refused));
    assert!(text(&refused).contains("guard.txt"), "{}", text(&refused));
}

#[test]
fn a_first_record_with_a_change_no_member_explains_is_refused() {
    // Given: the series' first release, merged by hand of two branches, with
    // a file added in the merge itself that no member has. No release of the
    // series is recorded or named before it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "the first release, merged by hand",
    ]);
    std::fs::write(lab.work_path().join("unexplained.txt"), "no member\n")
        .expect("write unexplained.txt");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (home, _consumer) = release_test_home(&lab);
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded.
    let recorded = record(&lab, &home, RELEASE, &commit);

    // Then: it is refused as a later record is, naming the file no member or
    // trunk explains, and nothing is written: the series' first record is
    // the release every later record's drift is measured from.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(out.contains("unexplained.txt"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

#[test]
fn a_first_record_refusal_names_the_members_fork_point_with_the_trunk() {
    // Given: the series' first release, merged by hand of two branches, with
    // a file added in the merge itself that no member has.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.jj_work(["new", "-r", "feat/alpha", "-r", "feat/beta", "-m", RELEASE]);
    std::fs::write(lab.work_path().join("unexplained.txt"), "no member\n")
        .expect("write unexplained.txt");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (home, _consumer) = release_test_home(&lab);

    // When: it is recorded.
    let recorded = record(&lab, &home, RELEASE, &commit);

    // Then: the refusal names what the drift was measured from: no release
    // precedes the first record, so it is the members' fork point with the
    // trunk, never a previous release.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(
            "  !! unexplained.txt: changed between the members' fork point with the trunk and \
             this cut with no member or trunk explaining it"
        ),
        "{out}"
    );
    assert!(!out.contains("between the previous release"), "{out}");
}

#[test]
fn a_hand_merge_from_the_trunk_records_only_its_branches() {
    // Given: a release merged by hand from the trunk, as `git merge` makes
    // one there: its parents are the trunk, then two branches.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.jj_work([
        "new",
        "-r",
        "main@upstream",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "merged by hand from the trunk",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (home, _consumer) = release_test_home(&lab);

    // When: it is recorded.
    let recorded = record(&lab, &home, RELEASE, &commit);

    // Then: it exits 0, and the cut event records exactly the two branches:
    // a parent the trunk holds is never a member.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    let event = newest_event(&home, RELEASE);
    let members = [commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta")];
    let mut evidence = vec![commit.as_str().to_owned()];
    evidence.extend(members.iter().map(|member| member.as_str().to_owned()));
    assert_eq!(event.evidence, evidence, "{event:?}");
    let parents: Vec<&str> = event
        .parents
        .iter()
        .map(|parent| parent.commit.as_str())
        .collect();
    assert_eq!(
        parents,
        members.each_ref().map(CommitId::as_str),
        "{event:?}"
    );
    assert!(event.text.contains(" with 2 parent(s): "), "{event:?}");
}

#[test]
fn a_commit_that_merges_no_member_is_refused() {
    // Given: a one-commit branch on the trunk, given as the release: its one
    // parent is the trunk, which is never a member.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let commit = commit_at(&lab, "feat/alpha");
    let (home, _consumer) = release_test_home(&lab);
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded as the series' release.
    let recorded = record(&lab, &home, RELEASE, &commit);

    // Then: it is refused, saying it merges no member, and nothing is
    // written.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "refusing to record {RELEASE} at {}: it merges no member",
            commit.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

#[test]
fn a_hand_merge_on_the_previous_release_is_refused_outside_a_stacked_series() {
    // Given: RELEASE recorded, then the next release merged by hand of
    // RELEASE itself and one more branch.
    let (lab, home) = hand_cut_lab();
    let previous = commit_at(&lab, RELEASE);
    let first = record(&lab, &home, RELEASE, &previous);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "-r",
        RELEASE,
        "-r",
        "feat/gamma",
        "-m",
        "the next release, made on the last",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded.
    let recorded = record(&lab, &home, "release/2026-08-05", &commit);

    // Then: it is refused, naming the previous release as never a member
    // and saying that a release must be a flat octopus merge of the trunk
    // and its member branches, with no setting named, and nothing is
    // written.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "its parent {} is {RELEASE}, the series' previous release, which is never a member",
            previous.short()
        )),
        "{out}"
    );
    assert!(
        out.contains(
            "the series' previous release, which is never a member; a release must be a flat \
             octopus merge of the trunk and its member branches: merge the members, not the \
             previous release"
        ),
        "{out}"
    );
    assert!(!out.contains("stacked"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

#[test]
fn a_record_that_lacks_a_member_included_after_the_last_cut_is_refused_naming_it() {
    // Given: RELEASE recorded at a hand merge of feat/alpha and feat/beta,
    // then feat/gamma included into it, which the ledger records as an edit
    // after the cut, and the next release merged by hand of feat/alpha,
    // feat/beta and feat/delta, without feat/gamma.
    let (lab, home) = hand_cut_lab();
    let first = record(&lab, &home, RELEASE, &commit_at(&lab, RELEASE));
    assert_eq!(first.status.code(), Some(0), "{}", text(&first));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let include = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert_eq!(include.status.code(), Some(0), "{}", text(&include));
    lab.branch("feat/delta", "delta.txt", "delta\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/delta",
        "-m",
        "the next release, merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded as the next release.
    let recorded = record(&lab, &home, "release/2026-08-05", &commit);

    // Then: it is refused, naming RELEASE, the newest release the ledger
    // records, and feat/gamma, the member its newest write holds that the
    // commit does not carry, and nothing is written.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record release/2026-08-05 at {}: it does not carry 1 member(s) of \
             {RELEASE}, the newest release that the ledger records in the series:\n    \
             feat/gamma@{}\n",
            commit.short(),
            commit_at(&lab, "feat/gamma").short()
        )),
        "{out}"
    );
    assert!(out.contains("nothing was recorded"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

#[test]
fn a_published_name_the_publish_remote_lacks_is_refused_with_the_push_that_records_it() {
    // Given: a release merged by hand that no ref names, its commit tagged:
    // the tag marks it published, and the publish remote holds no ref of
    // the name yet.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    lab.jj_work(["tag", "set", "v1.0.0", "-r", commit.as_str()]);
    let (home, _consumer) = release_test_home(&lab);
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded.
    let refused = record(&lab, &home, RELEASE, &commit);

    // Then: it is refused and nothing is written. The refusal gives the
    // commands that record it: make the bookmark, push it to the publish
    // remote, record again. It never gives the remedy of a hand edit.
    let out = text(&refused);
    let at = commit.short();
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record {RELEASE} at {at}: it is published (tag v1.0.0 names \
             {at}), and origin does not hold {RELEASE}; a published release is recorded once \
             the publish remote holds it: `jj bookmark create {RELEASE} -r {at}`, then `jj git \
             push --remote origin --bookmark {RELEASE}`, then `knives release --repo demo cut \
             {RELEASE} --at {at}`"
        )),
        "{out}"
    );
    assert!(!out.contains("a hand edit cannot be recorded"), "{out}");
    assert!(!out.contains("cut a new dated name"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");

    // When: the bookmark is made and pushed, as the refusal says, and the
    // record runs again.
    lab.jj_work(["bookmark", "create", RELEASE, "-r", at]);
    lab.push_branch(RELEASE);
    let recorded = record(&lab, &home, RELEASE, &commit);

    // Then: it is recorded, with no push left to make.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(out.contains(&recorded_line(RELEASE, &commit)), "{out}");
    assert!(!out.contains("; push "), "{out}");
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(commit.as_str()),
        "{out}"
    );
}

#[test]
fn a_tag_set_after_the_confirming_pass_read_refuses_the_record_of_a_name_the_publish_remote_lacks()
{
    tag_after_the_confirming_pass_read(true);
}

#[test]
fn a_tag_set_after_the_confirming_pass_read_refuses_the_record_that_makes_the_name() {
    tag_after_the_confirming_pass_read(false);
}

/// A tag on the commit a `cut NAME --at` records makes the record wait for
/// the push of the name. A Git tag set after the confirming pass's import
/// went unseen until the landing's import, and the record went ahead while
/// the publish remote held no ref of the name (INFRA-10245 review): where
/// the bookmark names the commit already, the landing only watched the name
/// and its remote refs; where the record makes the bookmark, the landing
/// checked what it keeps and hides, which the tag does not change. The
/// landing refuses where a tag on a commit the write read was set, moved or
/// deleted since. `named`: whether the name's bookmark is made before the
/// record, so that the record moves nothing.
fn tag_after_the_confirming_pass_read(named: bool) {
    // Given: a release merged by hand, its bookmark made and never pushed
    // where `named`; and a `jj` that, right after the third `jj git import`,
    // tags the release with Git: knives imports once before the verb and
    // once under the lock before each pass.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    if named {
        lab.jj_work(["bookmark", "create", RELEASE, "-r", commit.as_str()]);
    }
    let (home, _consumer) = release_test_home(&lab);
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));
    let (_shim, path, tagged) =
        lab::jj_that_acts_after_imports(&lab, 3, &format!("git tag v1.0.0 {}", commit.as_str()));

    // When: it is recorded.
    let output = lab::release_command(
        &lab,
        &home,
        lab::ReleaseOutput::Text,
        &["cut", RELEASE, "--at", commit.as_str()],
    )
    .env("PATH", path)
    .output()
    .expect("run knives release cut --at");

    // Then: the tag was set; the record refused, naming the tag, and wrote
    // nothing.
    let out = text(&output);
    let at = commit.short();
    assert!(tagged.exists(), "the tag was not set: {out}");
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "tag v1.0.0 names {at} now, where it named no commit when this write was checked"
        )),
        "{out}"
    );
    assert!(out.contains("the fork changed while"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");

    // When: the record runs again.
    let again = record(&lab, &home, RELEASE, &commit);

    // Then: it reads the tag, so it waits for the push of the name.
    let out = text(&again);
    assert_eq!(again.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record {RELEASE} at {at}: it is published (tag v1.0.0 names \
             {at}), and origin does not hold {RELEASE}"
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

/// A release merged by hand from alpha and beta, its bookmark made at it,
/// and a home that records it, with a branch gamma beside it that no
/// release holds: the lab, the home, the release and gamma's commit.
fn hand_merge_named() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let gamma = commit_at(&lab, "feat/gamma");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    lab.jj_work(["bookmark", "create", RELEASE, "-r", commit.as_str()]);
    let (home, _consumer) = release_test_home(&lab);
    (lab, home, commit, gamma)
}

/// `cut NAME --at commit` with `path` as PATH.
fn record_on_path(
    lab: &Lab,
    home: &tempfile::TempDir,
    commit: &CommitId,
    path: std::ffi::OsString,
) -> Output {
    lab::release_command(
        lab,
        home,
        lab::ReleaseOutput::Text,
        &["cut", RELEASE, "--at", commit.as_str()],
    )
    .env("PATH", path)
    .output()
    .expect("run knives release cut --at")
}

#[test]
fn a_newer_release_pushed_after_the_confirming_pass_read_refuses_the_record() {
    // A record takes a name that sorts after every other release of its
    // series. A newer release pushed with Git after the confirming pass's
    // import went unseen by that check: the landing watched only the name it
    // records, and the record went ahead out of order (INFRA-10245 review).
    // The landing compares every release of the series, here and on each
    // remote, with what the stage's base held.
    // Given: the release, pushed; C, a commit on it that no ref names; and a
    // `jj` that, right after the third `jj git import`, pushes C as the newer
    // release/2026-08-05.
    let (lab, home, commit, _gamma) = hand_merge_named();
    lab.push_branch(RELEASE);
    let later = lab::git_output(
        lab.work_path(),
        [
            "commit-tree",
            &format!("{}^{{tree}}", commit.as_str()),
            "-p",
            commit.as_str(),
            "-m",
            "a newer release, pushed by hand",
        ],
    );
    let entries = ledger_entries(&home);
    let (_shim, path, pushed) = lab::jj_that_acts_after_imports(
        &lab,
        3,
        &format!("git push -q origin {later}:refs/heads/release/2026-08-05"),
    );

    // When: it is recorded.
    let output = record_on_path(&lab, &home, &commit, path);

    // Then: the push ran; the record refused, naming the newer release's
    // remote ref, and appended no event.
    let out = text(&output);
    assert!(pushed.exists(), "the push did not run: {out}");
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "release/2026-08-05@origin names {} now, where it named no commit when this write \
             was checked",
            &later[..12]
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

#[test]
fn a_workspace_that_checks_out_the_commit_after_the_confirming_pass_read_refuses_the_record() {
    // A commit a workspace has checked out is not recorded: an edit there
    // would change it. A `jj edit` of the commit made after the confirming
    // pass read the repository went unseen: the record went ahead with the
    // commit checked out (INFRA-10245 review). The landing refuses where a
    // workspace's working copy moved to a commit of a change the write
    // records.
    // Given: the release; and a `jj` that, just before the fourth
    // `jj git import`, edits the release in the work checkout: knives imports
    // once before the verb, once under the lock before each pass, and once
    // as the write lands.
    let (lab, home, commit, _gamma) = hand_merge_named();
    let entries = ledger_entries(&home);
    let (_shim, path, edited) =
        lab::jj_that_acts_before_import(&lab, 4, &format!("jj edit {}", commit.as_str()));

    // When: it is recorded.
    let output = record_on_path(&lab, &home, &commit, path);

    // Then: the edit ran; the record refused, naming the workspace, and
    // appended no event.
    let out = text(&output);
    assert!(edited.exists(), "the edit did not run: {out}");
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains("the working copy of workspace default moved"),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

#[test]
fn a_tag_set_off_the_recorded_history_after_the_confirming_pass_read_refuses_nothing() {
    // A tag publishes the commit it names and nothing else: one set on a
    // commit outside the history of what a write records changes none of
    // its checks, so the landing does not refuse it.
    // Given: the release; and a `jj` that, right after the third
    // `jj git import`, tags gamma's commit, which the release does not hold.
    let (lab, home, commit, gamma) = hand_merge_named();
    let entries = ledger_entries(&home).len();
    let (_shim, path, tagged) =
        lab::jj_that_acts_after_imports(&lab, 3, &format!("git tag other {}", gamma.as_str()));

    // When: it is recorded.
    let output = record_on_path(&lab, &home, &commit, path);

    // Then: the tag was set, and the record went ahead with one event.
    let out = text(&output);
    assert!(tagged.exists(), "the tag was not set: {out}");
    assert_eq!(output.status.code(), Some(0), "{out}");
    assert!(out.contains(&recorded_line(RELEASE, &commit)), "{out}");
    assert_eq!(ledger_entries(&home).len(), entries + 1, "{out}");
}

#[test]
fn a_local_tag_deleted_while_its_remote_copy_names_the_commit_refuses_nothing() {
    // A commit is published by a tag of a name, local or fetched from a
    // remote. Deleting the local tag while the fetched one still names the
    // commit leaves that evidence as it was, so the landing does not refuse.
    // Given: the release, pushed, and tagged on origin; a fetch that brings
    // the tag; and a `jj` that, right after the third `jj git import`,
    // deletes the local Git tag.
    let (lab, home, commit, _gamma) = hand_merge_named();
    lab.push_branch(RELEASE);
    lab::git_output(&lab.temp_origin(), ["tag", "same-tag", commit.as_str()]);
    lab.jj_work(["git", "fetch"]);
    let entries = ledger_entries(&home).len();
    let (_shim, path, deleted) =
        lab::jj_that_acts_after_imports(&lab, 3, "git tag -d same-tag >/dev/null");

    // When: it is recorded.
    let output = record_on_path(&lab, &home, &commit, path);

    // Then: the tag was deleted, and the record went ahead with one event.
    let out = text(&output);
    assert!(deleted.exists(), "the tag was not deleted: {out}");
    assert_eq!(output.status.code(), Some(0), "{out}");
    assert!(out.contains(&recorded_line(RELEASE, &commit)), "{out}");
    assert_eq!(ledger_entries(&home).len(), entries + 1, "{out}");
}

#[test]
fn a_bookmark_another_writer_makes_at_the_commit_the_record_names_refuses_nothing() {
    // The record makes the name at the commit. Another writer who makes the
    // same name at the same commit while it runs agrees with the write, so
    // the landing's comparison of what the checks read must not refuse it.
    // Given: a hand merge B that no ref names; and a `jj` that, just before
    // the fourth `jj git import`, creates the release at B.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (home, _consumer) = release_test_home(&lab);
    let entries = ledger_entries(&home).len();
    let (_shim, path, made) = lab::jj_that_acts_before_import(
        &lab,
        4,
        &format!("jj bookmark create {RELEASE} -r {}", commit.as_str()),
    );

    // When: it is recorded.
    let output = record_on_path(&lab, &home, &commit, path);

    // Then: the other writer's bookmark was made, and the record went ahead
    // with one event.
    let out = text(&output);
    assert!(made.exists(), "the bookmark was not made: {out}");
    assert_eq!(output.status.code(), Some(0), "{out}");
    assert_eq!(ledger_entries(&home).len(), entries + 1, "{out}");
    assert_eq!(commit_at(&lab, RELEASE), commit, "{out}");
}

#[test]
fn a_release_name_pushed_to_another_remote_after_the_confirming_pass_read_refuses_nothing() {
    // A release name on a remote that is not the publish remote is no
    // release of this fork and keeps no commit, so no check reads it and the
    // landing must not refuse for it.
    // Given: the release, pushed; a second remote `upstream`; and a `jj`
    // that, right after the third `jj git import`, pushes a newer release
    // name there.
    let (lab, home, commit, _gamma) = hand_merge_named();
    lab.push_branch(RELEASE);
    let entries = ledger_entries(&home).len();
    let (_shim, path, pushed) = lab::jj_that_acts_after_imports(
        &lab,
        3,
        &format!(
            "git push -q upstream {}:refs/heads/release/2026-08-05 && jj git fetch --remote \
             upstream",
            commit.as_str()
        ),
    );

    // When: it is recorded.
    let output = record_on_path(&lab, &home, &commit, path);

    // Then: the push ran, and the record went ahead with one event.
    let out = text(&output);
    assert!(pushed.exists(), "the push did not run: {out}");
    assert_eq!(output.status.code(), Some(0), "{out}");
    assert_eq!(ledger_entries(&home).len(), entries + 1, "{out}");
}

/// The events the ledger records about `name`.
fn events_about(home: &tempfile::TempDir, name: &str) -> Vec<Entry> {
    ledger_entries(home)
        .into_iter()
        .filter(|entry| entry.kind == Kind::Event && entry.subject.as_deref() == Some(name))
        .collect()
}

/// `knives release cut <name> --at <commit>` for each of `commits`, every
/// one started before any is waited for, each run to its end.
fn records_at_once(
    lab: &Lab,
    home: &tempfile::TempDir,
    name: &str,
    commits: &[&CommitId],
) -> Vec<Output> {
    // Every process starts before the first is waited for.
    let mut running = Vec::with_capacity(commits.len());
    for commit in commits {
        running.push(
            lab::release_command(
                lab,
                home,
                lab::ReleaseOutput::Text,
                &["cut", name, "--at", commit.as_str()],
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start knives release cut --at"),
        );
    }
    running
        .into_iter()
        .map(|child| child.wait_with_output().expect("wait for knives release"))
        .collect()
}

#[test]
fn three_records_of_one_name_at_once_write_one_event() {
    // Given: a release merged by hand and pushed, which the ledger does not
    // record.
    let (lab, home) = hand_cut_lab();
    let commit = commit_at(&lab, RELEASE);
    let entries = ledger_entries(&home);

    // When: three processes record it under its name at once.
    let outputs = records_at_once(&lab, &home, RELEASE, &[&commit, &commit, &commit]);

    // Then: each exits 0, the ledger gains exactly one entry, the one cut
    // event, and the other two say the name is already recorded: each
    // record reads the ledger only once the one before it is done.
    let out: String = outputs.iter().map(text).collect();
    for output in &outputs {
        assert_eq!(output.status.code(), Some(0), "{out}");
    }
    assert_eq!(ledger_entries(&home).len(), entries.len() + 1, "{out}");
    let events = events_about(&home, RELEASE);
    assert_eq!(events.len(), 1, "{out}");
    assert_eq!(
        events[0].evidence.first().map(String::as_str),
        Some(commit.as_str()),
        "{out}"
    );
    let repeats = outputs
        .iter()
        .filter(|output| text(output).contains("is already recorded"))
        .count();
    assert_eq!(repeats, 2, "{out}");
}

#[test]
fn a_record_of_a_recorded_name_at_another_commit_is_refused_naming_the_recorded_one() {
    // Given: two releases merged by hand, which no ref names: one of two
    // branches, and one of those and a third.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work(["new", "-r", "feat/alpha", "-r", "feat/beta", "-m", "two"]);
    lab.jj_work(["new"]);
    let two = commit_of(&lab, "@-");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/gamma",
        "-m",
        "three",
    ]);
    lab.jj_work(["new"]);
    let three = commit_of(&lab, "@-");
    let (home, _consumer) = release_test_home(&lab);

    // When: each is recorded under one name, both at once.
    let outputs = records_at_once(&lab, &home, RELEASE, &[&two, &three]);

    // Then: the ledger records the name once, at the commit of the record
    // that ran first, which exits 0.
    let out: String = outputs.iter().map(text).collect();
    let events = events_about(&home, RELEASE);
    assert_eq!(events.len(), 1, "{out}");
    let recorded = events[0]
        .evidence
        .first()
        .cloned()
        .expect("a recorded commit");
    let (first, second) = if recorded == two.as_str() {
        (&outputs[0], &outputs[1])
    } else {
        assert_eq!(recorded, three.as_str(), "{out}");
        (&outputs[1], &outputs[0])
    };
    assert_eq!(first.status.code(), Some(0), "{out}");
    assert_eq!(commit_at(&lab, RELEASE).as_str(), recorded, "{out}");

    // And: the other is refused, exit 3, naming the recorded commit.
    assert_eq!(second.status.code(), Some(3), "{out}");
    assert!(
        text(second).contains(&format!(
            "the ledger already records {RELEASE}, newest as the recorded cut {}",
            CommitId::new(recorded.as_str()).short()
        )),
        "{out}"
    );
}

/// A lab whose upstream carries a second base, `old`, split from `main`.
fn two_base_lab() -> Lab {
    let lab = Lab::new();
    lab.upstream_branch("old", "old.txt", "old base\n");
    lab.advance_upstream("new base\n");
    lab
}

/// A branch on `base` whose one commit writes `content` to `file`, with its
/// bookmark on that commit.
fn branch_on(lab: &Lab, base: &str, name: &str, (file, content): (&str, &str)) {
    lab.jj_work(["new", "-r", base, "-m", name]);
    std::fs::write(lab.work_path().join(file), content).expect("write branch");
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new"]);
}

/// The release-test home with a series `old` on the upstream branch `old`.
fn series_home(lab: &Lab) -> tempfile::TempDir {
    let (home, _consumer) = release_test_home(lab);
    let registry = home.path().join("repos.toml");
    let mut registered = std::fs::read_to_string(&registry).expect("read registry");
    registered.push_str("\n[repos.demo.series.old]\nbase = \"old\"\n");
    std::fs::write(&registry, registered).expect("write registry");
    home
}

#[test]
fn a_series_hand_cut_is_recorded() {
    // Given: series `old`, and two branches on its base merged by hand as a
    // release of it with a version label, pushed to the publish remote.
    const SPEED: &str = "release/old/2026-08-04-speed-8.0.9";
    let lab = two_base_lab();
    branch_on(&lab, "old@upstream", "fix/a", ("a.txt", "fix/a\n"));
    branch_on(&lab, "old@upstream", "fix/b", ("b.txt", "fix/b\n"));
    lab.jj_work(["new", "-r", "fix/a", "-r", "fix/b", "-m", SPEED]);
    lab.jj_work(["bookmark", "create", SPEED, "-r", "@"]);
    lab.jj_work(["new"]);
    lab.push_branch(SPEED);
    let home = series_home(&lab);
    let commit = commit_at(&lab, SPEED);

    // When: the release is recorded in its series.
    let recorded = record_in_series(&lab, &home, SPEED, commit.as_str());

    // Then: it exits 0, and the cut event records the commit and its two
    // branches.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(out.contains(&recorded_line(SPEED, &commit)), "{out}");
    let event = newest_event(&home, SPEED);
    assert!(
        event.text.starts_with(&format!("cut {SPEED} as ")),
        "{event:?}"
    );
    let mut evidence = vec![commit.as_str().to_owned()];
    evidence.extend(["fix/a", "fix/b"].map(|branch| commit_at(&lab, branch).as_str().to_owned()));
    assert_eq!(event.evidence, evidence, "{event:?}");

    // And: adopt reads it as its recorded cut.
    let adopted = knives_release(&lab, &home, &["--series", "old", "adopt", SPEED]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    assert!(
        text(&adopted).contains("nothing to adopt"),
        "{}",
        text(&adopted)
    );
}

/// Series `old`: its first cut [`PREVIOUS`] of `fix/a` (which writes
/// `lines.txt`) and `fix/b`, pushed and marked published by a `record:
/// published` note.
fn previous_release_lab() -> (Lab, tempfile::TempDir) {
    let lab = two_base_lab();
    branch_on(
        &lab,
        "old@upstream",
        "fix/a",
        ("lines.txt", "1\n2\n3\n4\n5\n"),
    );
    branch_on(&lab, "old@upstream", "fix/b", ("b.txt", "fix/b\n"));
    let home = series_home(&lab);
    let cut = knives_release(&lab, &home, &["--series", "old", "cut", PREVIOUS]);
    assert!(cut.status.success(), "{}", text(&cut));
    lab.push_branch(PREVIOUS);
    lab.fetch_work();
    mark_published(&lab, &home, PREVIOUS);
    (lab, home)
}

/// Three branches on [`PREVIOUS`]: `m6` changes the first line of
/// `lines.txt`, `m5` its last line, and `m4` adds a file.
fn members_on_previous(lab: &Lab) {
    branch_on(lab, PREVIOUS, "m6", ("lines.txt", "1 m6\n2\n3\n4\n5\n"));
    branch_on(lab, PREVIOUS, "m5", ("lines.txt", "1\n2\n3\n4\n5 m5\n"));
    branch_on(lab, PREVIOUS, "m4", ("m4.txt", "m4\n"));
}

/// What `lines.txt` holds in [`chain_next`]: each member's line, and the
/// middle line its inner merge of `m5` changed by hand.
const RESOLVED: &str = "1 m6\n2\n3 by hand\n4\n5 m5\n";

/// [`NEXT`] made by hand as a compose script makes a release: the chain
/// `merge(merge(merge(PREVIOUS, m6), m5), m4)`, whose inner merge of `m5`
/// also changes the middle line of `lines.txt` by hand.
fn chain_next(lab: &Lab) {
    lab.jj_work(["new", "-r", PREVIOUS, "-r", "m6", "-m", "compose m6"]);
    lab.jj_work(["new", "-r", "@", "-r", "m5", "-m", "compose m5"]);
    std::fs::write(lab.work_path().join("lines.txt"), RESOLVED).expect("change a line by hand");
    lab.jj_work(["new", "-r", "@", "-r", "m4", "-m", NEXT]);
    lab.jj_work(["bookmark", "create", NEXT, "-r", "@"]);
    lab.jj_work(["new"]);
}

#[test]
fn a_chain_shaped_release_is_refused_as_not_a_flat_octopus_merge() {
    // Given: [`NEXT`] made by hand as the chain [`chain_next`] on
    // [`PREVIOUS`].
    let (lab, home) = previous_release_lab();
    members_on_previous(&lab);
    chain_next(&lab);
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: the chain is recorded.
    let recorded = record_in_series(&lab, &home, NEXT, NEXT);

    // Then: it is refused, saying that a release must be a flat octopus
    // merge of the trunk and its member branches, with no setting named, and
    // nothing is written.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(
            "a member above stacks on an earlier merge; a release must be a flat octopus merge \
             of the trunk and its member branches: rebase each member above off the trunk"
        ),
        "{out}"
    );
    assert!(!out.contains("stacked = true"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

/// A `record: published` note on release `name`, naming its commit, as the
/// release owner writes one.
fn mark_published(lab: &Lab, home: &tempfile::TempDir, name: &str) {
    let noted = lab::knives(
        lab,
        home,
        &[
            "notch",
            name,
            "-m",
            "record: published as v1.0.0",
            "--evidence",
            commit_at(lab, name).as_str(),
            "--repo",
            "demo",
        ],
    );
    assert!(noted.status.success(), "{}", text(&noted));
}

#[test]
fn a_record_that_lacks_a_member_only_the_previous_cut_recorded_names_that_cut() {
    // Given: RELEASE recorded at a hand merge of `feat/alpha` and
    // `feat/beta`; `feat/beta` dropped from it, an edit, pushed; and the
    // next release merged by hand of `feat/alpha` and `feat/gamma`.
    const NEWER: &str = "release/2026-08-05";
    let (lab, home) = hand_cut_lab();
    let recorded = record(&lab, &home, RELEASE, &commit_at(&lab, RELEASE));
    assert_eq!(recorded.status.code(), Some(0), "{}", text(&recorded));
    let dropped = knives_release(
        &lab,
        &home,
        &["drop", "feat/beta", "--why", "not this time"],
    );
    assert_eq!(dropped.status.code(), Some(0), "{}", text(&dropped));
    lab.push_branch(RELEASE);
    lab.fetch_work();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/gamma",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let beta = commit_at(&lab, "feat/beta");

    // When: it is recorded as the next release.
    let refused = record(&lab, &home, NEWER, &commit);

    // Then: it is refused, naming `feat/beta` with the previous cut, which
    // only that cut recorded; nothing is recorded.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record {NEWER} at {}: it does not carry 1 member(s) the previous \
             cut {RELEASE} recorded:\n    feat/beta@{}\n  nothing was recorded; record a commit \
             that carries each of them, or re-run with --allow-drop to state the drop is \
             intended\n",
            commit.short(),
            beta.short()
        )),
        "{out}"
    );

    // When: it is recorded again, the drop stated.
    let allowed = knives_release(
        &lab,
        &home,
        &[
            "cut",
            NEWER,
            "--at",
            commit.as_str(),
            "--allow-drop",
            beta.short(),
        ],
    );

    // Then: its event names each record as what it is: RELEASE's newest
    // write, the drop, first, then the member only the previous cut held.
    assert_eq!(allowed.status.code(), Some(0), "{}", text(&allowed));
    let event = newest_event(&home, NEWER);
    assert!(
        event.text.contains(&format!(
            "; {RELEASE}'s newest recorded write (an edit) holds 1 member(s); dropped from \
             previous cut {RELEASE}: feat/beta@{}",
            beta.short()
        )),
        "{event:?}"
    );
}

#[test]
fn a_record_that_lacks_a_member_both_records_hold_names_it_with_the_newest_write() {
    // Given: RELEASE recorded at a hand merge of `feat/alpha` and
    // `feat/beta`, whose record is both the previous cut and the newest
    // write; and the next release merged by hand of `feat/alpha` and
    // `feat/gamma`.
    const NEWER: &str = "release/2026-08-05";
    let (lab, home) = hand_cut_lab();
    let recorded = record(&lab, &home, RELEASE, &commit_at(&lab, RELEASE));
    assert_eq!(recorded.status.code(), Some(0), "{}", text(&recorded));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/gamma",
        "-m",
        "merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let beta = commit_at(&lab, "feat/beta");

    // When: it is recorded as the next release.
    let refused = record(&lab, &home, NEWER, &commit);

    // Then: it is refused, naming `feat/beta` with RELEASE, the newest
    // release that the ledger records.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record {NEWER} at {}: it does not carry 1 member(s) of {RELEASE}, \
             the newest release that the ledger records in the series:\n    feat/beta@{}\n",
            commit.short(),
            beta.short()
        )),
        "{out}"
    );

    // When: it is recorded again, the drop stated.
    let allowed = knives_release(
        &lab,
        &home,
        &[
            "cut",
            NEWER,
            "--at",
            commit.as_str(),
            "--allow-drop",
            beta.short(),
        ],
    );

    // Then: its event names RELEASE's newest write as what it is, a cut,
    // and the member dropped.
    assert_eq!(allowed.status.code(), Some(0), "{}", text(&allowed));
    let event = newest_event(&home, NEWER);
    assert!(
        event.text.contains(&format!(
            "; {RELEASE}'s newest recorded write (a cut) holds 2 member(s); dropped: feat/beta@{}",
            beta.short()
        )),
        "{event:?}"
    );
}

/// The forge repository the lab fork's upstream is reached by in the
/// two-machine test, so the ledger keeps the fork under [`FORK`].
const UPSTREAM: &str = "https://forge.invalid/acme/demo";
/// [`UPSTREAM`]'s `<owner>/<name>`: what the ledger keeps the lab fork under.
const FORK: &str = "acme/demo";
/// The repository each fork's registry entry says its ledger belongs to.
const LEDGER: &str = "acme/ledger";
/// [`LEDGER`] as each ledger root's `origin` spells it; git reaches it at a
/// bare remote through `insteadOf`.
const LEDGER_URL: &str = "https://forge.invalid/acme/ledger";

// From here to `sweep`, every helper but `with_lab_origin` is
// tests/ledger_sweep.rs's, copied: they are private to that file.

/// A config home whose registry calls the lab fork `demo`, with [`UPSTREAM`]
/// as its upstream and its ledger shared with [`LEDGER`], and the lab's work
/// checkout pointing there too.
fn shared_home(lab: &Lab) -> tempfile::TempDir {
    let (home, _consumer) = release_test_home(lab);
    lab.upstream_at_forge_url(UPSTREAM);
    let registry = home.path().join("repos.toml");
    let registered = std::fs::read_to_string(&registry).expect("read the registry");
    std::fs::write(
        &registry,
        format!(
            "{}ledger = \"{LEDGER}\"\n",
            registered.replace(&lab.upstream.display().to_string(), UPSTREAM)
        ),
    )
    .expect("write the registry");
    home
}

/// Point `home`'s registry origin at the lab's own origin: the audit reads
/// the publish remote's live refs from it.
fn with_lab_origin(lab: &Lab, home: &Path) {
    let registry = home.join("repos.toml");
    let registered = std::fs::read_to_string(&registry).expect("read the registry");
    std::fs::write(
        &registry,
        registered.replace(
            "origin = \"https://forge.invalid/acme/work.git\"",
            &format!("origin = \"{}\"", lab.temp_origin().display()),
        ),
    )
    .expect("point the registry at the lab's origin");
}

/// Make `home`'s ledger root a repository whose `origin` is [`LEDGER_URL`],
/// reached at `remote`, committing as `machine`.
fn share(home: &Path, machine: &str, remote: &Path) {
    let root = home.join("ledger");
    lab::git_repository(&root, &[("origin", LEDGER_URL)]);
    lab::git_output(
        &root,
        [
            "config",
            &format!("url.{}.insteadOf", remote.display()),
            LEDGER_URL,
        ],
    );
    lab::git_output(&root, ["config", "knives.machine", machine]);
}

/// A second machine's config home: the same registry, nothing else yet.
fn second_machine(first: &Path) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("second config home");
    std::fs::copy(first.join("repos.toml"), home.path().join("repos.toml"))
        .expect("copy the registry");
    home
}

/// `knives <args>` from `lab`'s work checkout, as the machine whose config
/// home is `home`.
fn knives_on(lab: &Lab, home: &Path, args: &[&str]) -> Output {
    lab::knives_command(lab.work_path(), home, lab.temp_path(), args)
        .env("KNIVES_OWNER", "ses_fff688")
        .output()
        .expect("run knives")
}

/// `knives ledger sweep` as the machine whose config home is `home`.
fn sweep(home: &Path) -> Output {
    lab::knives_command(home, home, home, &["--json", "ledger", "sweep"])
        .output()
        .expect("run knives ledger sweep")
}

/// `knives --json audit demo --no-github` as the machine whose config home
/// is `home`, parsed.
fn audit_on(lab: &Lab, home: &Path) -> serde_json::Value {
    let output = knives_on(lab, home, &["--json", "audit", "demo", "--no-github"]);
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("audit emits JSON ({error}): {}", text(&output)))
}

/// The audit's notes that mention `name`.
fn notes_naming(report: &serde_json::Value, name: &str) -> Vec<String> {
    report["notes"]
        .as_array()
        .map(|notes| {
            notes
                .iter()
                .filter_map(serde_json::Value::as_str)
                .filter(|note| note.contains(name))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn another_machine_reads_the_record_after_a_sweep() {
    // Given: two machines sharing one ledger remote, and a release merged by
    // hand and pushed to the publish remote, which no ledger records: the
    // second machine's audit says the publish remote's name has no recorded
    // cut.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(RELEASE, "feat/alpha", "feat/beta");
    lab.push_branch(RELEASE);
    let commit = commit_at(&lab, RELEASE);
    let alpha = shared_home(&lab);
    with_lab_origin(&lab, alpha.path());
    let beta = second_machine(alpha.path());
    let (_remote_dir, remote) = lab::bare_remote();
    share(alpha.path(), "alpha", &remote);
    share(beta.path(), "beta", &remote);
    let unrecorded = format!("publish remote {RELEASE} has no recorded cut or edit event");
    let before = audit_on(&lab, beta.path());
    assert!(
        notes_naming(&before, RELEASE).contains(&unrecorded),
        "{before}"
    );

    // When: the first machine records the release and sweeps its ledger.
    let recorded = knives_on(
        &lab,
        alpha.path(),
        &[
            "release",
            "--repo",
            "demo",
            "cut",
            RELEASE,
            "--at",
            commit.as_str(),
        ],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", text(&recorded));
    let swept = sweep(alpha.path());
    assert!(swept.status.success(), "{}", text(&swept));

    // Then: the second machine's audit read everything but pull heads, and
    // reads the name as recorded: no note that it has no record or was
    // written unchecked, and no release drift.
    let after = audit_on(&lab, beta.path());
    assert_eq!(
        after["problems"],
        serde_json::json!(["open pull-head reconciliation was skipped (--no-github)"]),
        "the audit must have read everything but pull heads: {after}"
    );
    let notes = notes_naming(&after, RELEASE);
    assert!(
        !notes
            .iter()
            .any(|note| note.contains("has no recorded cut or edit event")),
        "{after}"
    );
    assert!(
        !notes.iter().any(|note| note.contains("could not check")),
        "{after}"
    );
    let drift = after["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter(|finding| finding["kind"] == "release-drift")
        .any(|finding| finding.to_string().contains(RELEASE));
    assert!(!drift, "{after}");

    // And: its ledger names the cut event.
    let entries = Ledger::at(beta.path().join("ledger").join(FORK))
        .read()
        .expect("read the second machine's ledger")
        .entries;
    assert!(
        entries.iter().any(|entry| {
            entry.kind == Kind::Event
                && entry.subject.as_deref() == Some(RELEASE)
                && entry
                    .text
                    .starts_with(&format!("cut {RELEASE} as {} ", commit.short()))
        }),
        "{entries:?}"
    );
}

#[test]
fn a_record_held_at_its_pull_of_the_shared_ledger_holds_no_lock_of_the_fork() {
    // Given: a machine that shares its ledger, a release merged by hand and
    // pushed to the publish remote, and its record held at the pull of the
    // shared ledger, the first network call a release write makes.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(RELEASE, "feat/alpha", "feat/beta");
    lab.push_branch(RELEASE);
    let commit = commit_at(&lab, RELEASE);
    let home = shared_home(&lab);
    with_lab_origin(&lab, home.path());
    let (_remote_dir, remote) = lab::bare_remote();
    share(home.path(), "alpha", &remote);
    let holding = lab::Holding::git("*\" fetch \"*");
    let mut record = lab::knives_command(
        lab.work_path(),
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "release",
            "--repo",
            "demo",
            "cut",
            RELEASE,
            "--at",
            commit.as_str(),
        ],
    );
    record.env("KNIVES_OWNER", "ses_fff688");
    let mut held = holding
        .hold(&mut record)
        .unwrap_or_else(|output| panic!("the record never pulled the ledger: {}", text(&output)));

    // When: the fork's lock is tried while the record is held there.
    let fork_lock_free = lab::lock_is_free(&home.path().join("fork-locks/acme/demo.lock"));
    let still_held = held.try_wait().expect("poll the record").is_none();
    let recorded = holding.release(held);

    // Then: nobody held it, and the record then recorded the release.
    assert!(still_held, "the record was not held: {}", text(&recorded));
    assert!(
        fork_lock_free,
        "the record held the fork's lock while it pulled the ledger"
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", text(&recorded));
    assert!(
        text(&recorded).contains(&recorded_line(RELEASE, &commit)),
        "{}",
        text(&recorded)
    );
}

#[test]
fn a_record_that_lacks_a_fix_the_newest_release_adopted_is_refused() {
    // Given: RELEASE, a knives cut of `feat/alpha` and `feat/beta`, fixed by
    // hand in place and adopted, which the ledger records as its newest
    // write; and the next release merged by hand of the same two branches,
    // which lacks the fix.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "a fix by hand"]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    let adopt = commit_at(&lab, RELEASE);
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "the next release, merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded.
    let recorded = record(&lab, &home, "release/2026-08-05", &commit);

    // Then: it is refused, naming the adopt's commit, and nothing is
    // written: no recorded change leaves a release in silence.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(out.contains(adopt.short()), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

/// [`RELEASE`], a knives cut of `feat/alpha` and `feat/beta`, then `fix.txt`
/// added by hand in place and adopted, which the ledger records as its
/// newest write; and the next release merged by hand of the same two
/// branches, which lacks the fix. Returns the adopt's commit and the hand
/// merge's.
fn adopted_fix_and_hand_merge_lab() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "a fix by hand"]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    let adopt = commit_at(&lab, RELEASE);
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "the next release, merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    (lab, home, adopt, commit)
}

#[test]
fn a_record_without_a_fix_the_newest_release_adopted_is_recorded_under_allow_drop_and_says_so() {
    // Given: RELEASE's newest recorded write is an adopt of a fix by hand,
    // and the next release merged by hand lacks the fix.
    let (lab, home, adopt, commit) = adopted_fix_and_hand_merge_lab();

    // When: it is recorded, the drop of the fix's file stated.
    let allowed = knives_release(
        &lab,
        &home,
        &[
            "cut",
            "release/2026-08-05",
            "--at",
            commit.as_str(),
            "--allow-drop",
            "fix.txt",
        ],
    );

    // Then: it is recorded, and both its line and its event name the adopt,
    // its release and its commit.
    let out = text(&allowed);
    assert_eq!(allowed.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&format!(
            "demo: --allow-drop: recording release/2026-08-05 at {} without the fix by hand of \
             {RELEASE}'s adopt {}, in 1 file(s): fix.txt\n",
            commit.short(),
            adopt.short()
        )),
        "{out}"
    );
    let event = newest_event(&home, "release/2026-08-05");
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(commit.as_str()),
        "{event:?}"
    );
    assert!(
        event.text.contains(&format!(
            "; {RELEASE}'s newest recorded write (an edit) holds 2 member(s); all carried; \
             without the fix by hand of {RELEASE}'s adopt {}",
            adopt.short()
        )),
        "{event:?}"
    );
}

#[test]
fn a_record_that_carries_the_fix_the_newest_release_adopted_is_recorded() {
    // Given: RELEASE's newest recorded write is an adopt of a fix by hand,
    // and the next release merged by hand lacks the fix.
    let (lab, home, adopt, commit) = adopted_fix_and_hand_merge_lab();

    // When: it is recorded.
    let refused = record(&lab, &home, "release/2026-08-05", &commit);

    // Then: it is refused, naming the adopt and its file, and the refusal
    // says to record a commit that carries the fix, or to keep the new
    // content by an adopt of it.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record release/2026-08-05 at {}: it does not carry the fix by hand \
             of {RELEASE}'s adopt {}, in 1 file(s): fix.txt\n  nothing \
             was recorded; record a commit that carries that fix; to keep the new content of \
             those files, edit {RELEASE} by hand to hold it and run `knives release adopt \
             {RELEASE}`, or re-run with --allow-drop to state the drop is intended\n",
            commit.short(),
            adopt.short()
        )),
        "{out}"
    );

    // When: the fix is added to the hand merge in place, and that merge is
    // recorded.
    lab.jj_work(["new", "-r", commit.as_str()]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash"]);
    let fixed = commit_of(&lab, "@-");
    assert_ne!(fixed, commit, "the squash rewrote the hand merge");
    let recorded = record(&lab, &home, "release/2026-08-05", &fixed);

    // Then: it is recorded, carrying every record it is held against.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-05", &fixed)),
        "{out}"
    );
    let event = newest_event(&home, "release/2026-08-05");
    assert!(
        event.text.contains(&format!(
            "; {RELEASE}'s newest recorded write (an edit) holds 2 member(s); all carried; \
             recorded: composed outside knives"
        )),
        "{event:?}"
    );
}

#[test]
fn a_record_that_lacks_a_fix_adopted_before_an_include_is_refused_and_one_with_it_is_recorded() {
    // Given: RELEASE, a knives cut of `feat/alpha` and `feat/beta`, fixed by
    // hand in place and adopted; then `feat/gamma` included, an edit that is
    // RELEASE's newest recorded write; and the next release merged by hand
    // of the three branches, which lacks the fix.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "a fix by hand"]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    let adopt = commit_at(&lab, RELEASE);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert_eq!(included.status.code(), Some(0), "{}", text(&included));
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/gamma",
        "-m",
        "the next release, merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let entries = ledger_entries(&home);

    // When: it is recorded.
    let refused = record(&lab, &home, "release/2026-08-05", &commit);

    // Then: it is refused, naming the adopt, though the newest recorded
    // write is the include: that write keeps the fix, and so must the next
    // release. Nothing is written.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "it does not carry the fix by hand of {RELEASE}'s adopt {}, in 1 file(s): fix.txt\n",
            adopt.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");

    // When: the fix is added to the hand merge in place, and that merge is
    // recorded.
    lab.jj_work(["new", "-r", commit.as_str()]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash"]);
    let fixed = commit_of(&lab, "@-");
    let recorded = record(&lab, &home, "release/2026-08-05", &fixed);

    // Then: it is recorded.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-05", &fixed)),
        "{out}"
    );
}

/// [`RELEASE`], a knives cut of `feat/alpha` and `feat/beta`; then `fix.txt`
/// written by hand in place and adopted; then the same lines of `fix.txt`
/// changed by hand again and adopted again; and the next release merged by
/// hand of the two branches, with `fix.txt` as `fixed`. Returns the second
/// adopt's commit and the merge's.
fn twice_adopted_lab(fixed: &str) -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    for (content, why) in [
        ("first fix\n", "a fix by hand"),
        ("second fix\n", "the fix redone"),
    ] {
        lab.jj_work(["new", "-r", RELEASE]);
        std::fs::write(lab.work_path().join("fix.txt"), content).expect("write fix.txt");
        lab.jj_work(["squash", "--into", RELEASE]);
        lab.jj_work(["new", "-r", "main@origin"]);
        let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", why]);
        assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    }
    let adopt = commit_at(&lab, RELEASE);
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "the next release, merged by hand",
    ]);
    std::fs::write(lab.work_path().join("fix.txt"), fixed).expect("write fix.txt");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    (lab, home, adopt, commit)
}

#[test]
fn a_record_that_holds_the_newest_adopts_fix_carries_an_earlier_adopt_of_the_same_file() {
    // Given: RELEASE adopted twice, each a fix by hand of the same lines of
    // `fix.txt`; and the next release merged by hand, with `fix.txt` as the
    // second adopt left it. The first adopt's change does not replay empty
    // onto it: the second one changed those lines again.
    let (lab, home, _adopt, commit) = twice_adopted_lab("second fix\n");

    // When: it is recorded.
    let recorded = record(&lab, &home, "release/2026-08-05", &commit);

    // Then: it is recorded: at every file the first fix changed, it holds
    // what RELEASE's newest recorded write holds.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-05", &commit)),
        "{out}"
    );
}

#[test]
fn a_record_that_holds_only_the_first_adopts_fix_is_refused_naming_the_second_adopt() {
    // Given: RELEASE adopted twice, each a fix by hand of the same lines of
    // `fix.txt`; and the next release merged by hand, with `fix.txt` as the
    // first adopt left it.
    let (lab, home, adopt, commit) = twice_adopted_lab("first fix\n");
    let entries = ledger_entries(&home);

    // When: it is recorded.
    let refused = record(&lab, &home, "release/2026-08-05", &commit);

    // Then: it is refused, naming the second adopt, and nothing is written.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "it does not carry the fix by hand of {RELEASE}'s adopt {}, in 1 file(s): fix.txt\n",
            adopt.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

#[test]
fn a_record_that_lacks_a_fix_an_earlier_release_adopted_is_refused() {
    // Given: RELEASE, a knives cut of `feat/alpha` and `feat/beta`, fixed by
    // hand in place and adopted; then the next release, a knives cut that
    // carries the fix and records no adopt of its own; and the third release
    // merged by hand of the same two branches, which lacks the fix.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "a fix by hand"]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    assert_eq!(
        file_at_revision(&lab, "release/2026-08-05", "fix.txt"),
        "fixed by hand\n",
        "the next cut carries the fix"
    );
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "the third release, merged by hand",
    ]);
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let (entries, refs) = (ledger_entries(&home), bookmarks(&lab));

    // When: it is recorded.
    let recorded = record(&lab, &home, "release/2026-08-06", &commit);

    // Then: it is refused, naming the fix it does not carry, and nothing is
    // written: a fix an earlier release adopted, which the newest release
    // carries, leaves no release in silence either.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!("the fix by hand of {RELEASE}'s adopt")),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert_eq!(bookmarks(&lab), refs, "{out}");
}

/// [`RELEASE`], a knives cut of `feat/alpha` and `feat/beta`, then `fix.txt`
/// added by hand in place and adopted; and the next release, a knives cut
/// that carries the fix and records no adopt of its own. Returns the
/// adopt's commit.
fn adopted_then_cut_lab() -> (Lab, tempfile::TempDir, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "a fix by hand"]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    let adopt = commit_at(&lab, RELEASE);
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    assert_eq!(
        file_at_revision(&lab, "release/2026-08-05", "fix.txt"),
        "fixed by hand\n",
        "the next cut carries the fix"
    );
    (lab, home, adopt)
}

/// The third release, merged by hand of `feat/alpha` and `feat/beta`, with
/// `fix.txt` holding `fix` when there is one, and no ref on it. Returns its
/// commit.
fn third_hand_merge(lab: &Lab, fix: Option<&str>) -> CommitId {
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "the third release, merged by hand",
    ]);
    if let Some(fix) = fix {
        std::fs::write(lab.work_path().join("fix.txt"), fix).expect("write fix.txt");
    }
    lab.jj_work(["new"]);
    commit_of(lab, "@-")
}

#[test]
fn a_record_that_carries_a_fix_an_earlier_release_adopted_is_recorded() {
    // Given: RELEASE fixed by hand and adopted; the next release, a knives
    // cut that carries the fix; and the third release merged by hand of the
    // same two branches, with the fix.
    let (lab, home, _adopt) = adopted_then_cut_lab();
    let commit = third_hand_merge(&lab, Some("fixed by hand\n"));

    // When: it is recorded.
    let recorded = record(&lab, &home, "release/2026-08-06", &commit);

    // Then: it is recorded: it carries the fix that the series holds.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-06", &commit)),
        "{out}"
    );
}

#[test]
fn a_record_without_a_fix_that_a_later_adopt_removed_is_recorded() {
    // Given: RELEASE fixed by hand and adopted; the next release, a knives
    // cut that carries the fix, then the fix removed from it by hand in
    // place and adopted; and the third release merged by hand of the same
    // two branches, without the fix.
    let (lab, home, _adopt) = adopted_then_cut_lab();
    lab.jj_work(["new", "-r", "release/2026-08-05"]);
    std::fs::remove_file(lab.work_path().join("fix.txt")).expect("remove fix.txt");
    lab.jj_work(["squash", "--into", "release/2026-08-05"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let removed = knives_release(
        &lab,
        &home,
        &[
            "adopt",
            "release/2026-08-05",
            "--why",
            "the fix is not needed",
        ],
    );
    assert_eq!(removed.status.code(), Some(0), "{}", text(&removed));
    let commit = third_hand_merge(&lab, None);

    // When: it is recorded.
    let recorded = record(&lab, &home, "release/2026-08-06", &commit);

    // Then: it is recorded, and its event goes without no fix: the newest
    // recorded write no longer carries RELEASE's fix, so the series no
    // longer holds it.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-06", &commit)),
        "{out}"
    );
    let event = newest_event(&home, "release/2026-08-06");
    assert!(!event.text.contains("without the fix by hand"), "{event:?}");
}

#[test]
fn a_record_without_a_fix_an_earlier_release_adopted_is_recorded_under_allow_drop_naming_it() {
    // Given: RELEASE fixed by hand and adopted; the next release, a knives
    // cut that carries the fix; and the third release merged by hand of the
    // same two branches, without the fix.
    let (lab, home, adopt) = adopted_then_cut_lab();
    let commit = third_hand_merge(&lab, None);

    // When: it is recorded, the drop stated by the adopt and its file.
    let named = format!("{}:fix.txt", adopt.short());
    let allowed = knives_release(
        &lab,
        &home,
        &[
            "cut",
            "release/2026-08-06",
            "--at",
            commit.as_str(),
            "--allow-drop",
            &named,
        ],
    );

    // Then: it is recorded, and both its line and its event name RELEASE's
    // adopt, its release, its commit and the file it went without; the
    // drift check names no file of the fix.
    let out = text(&allowed);
    assert_eq!(allowed.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&format!(
            "demo: --allow-drop: recording release/2026-08-06 at {} without the fix by hand of \
             {RELEASE}'s adopt {}, in 1 file(s): fix.txt\n",
            commit.short(),
            adopt.short()
        )),
        "{out}"
    );
    assert!(!out.contains("!! fix.txt"), "{out}");
    let event = newest_event(&home, "release/2026-08-06");
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(commit.as_str()),
        "{event:?}"
    );
    assert!(
        event.text.contains(&format!(
            "; all carried; without the fix by hand of {RELEASE}'s adopt {}, in 1 file(s): \
             fix.txt",
            adopt.short()
        )),
        "{event:?}"
    );
}

#[test]
fn a_record_that_carries_a_fix_the_release_it_follows_lacks_is_recorded() {
    // Given: RELEASE, a knives cut of `feat/alpha` and `feat/beta`, fixed by
    // hand in place and adopted; RELEASE's bookmark back at its cut, as a
    // machine that never fetched the adopt has it; and the next release
    // merged by hand of the same two branches, with the fix. The release
    // the record follows here lacks the fix, and no member holds it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    let first = commit_at(&lab, RELEASE);
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "a fix by hand"]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    lab.jj_work([
        "bookmark",
        "set",
        RELEASE,
        "-r",
        first.as_str(),
        "--allow-backwards",
    ]);
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "the next release, merged by hand",
    ]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");

    // When: it is recorded.
    let recorded = record(&lab, &home, "release/2026-08-05", &commit);

    // Then: it is recorded: the file of a fix that the gate holds is the
    // gate's to judge, not the drift check's, and the gate finds the fix
    // carried.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-05", &commit)),
        "{out}"
    );
    assert!(!out.contains("!! fix.txt"), "{out}");
}

#[test]
fn a_record_in_a_clone_without_the_adopts_commit_or_its_fix_is_recorded_naming_the_adopt() {
    // Given: in the work checkout, RELEASE cut of `feat/alpha` and
    // `feat/beta`, fixed by hand in place and adopted, then the next release
    // cut on it, which carries the fix; the two branches and the next
    // release pushed to origin, the adopt's commit never; and a second clone
    // of origin that shares the ledger, which does not hold the adopt's
    // commit, with the third release merged by hand there of the two
    // branches, without the fix.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "a fix by hand"]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    let adopt = commit_at(&lab, RELEASE);
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    for branch in ["feat/alpha", "feat/beta", "release/2026-08-05"] {
        lab.push_branch(branch);
    }
    let upstream = lab.upstream.to_str().expect("utf-8 path").to_owned();
    lab.jj_at(&lab.second, ["git", "remote", "add", "upstream", &upstream]);
    lab.jj_at(&lab.second, ["git", "fetch", "--all-remotes"]);
    assert!(
        knives::jj::Repo::open(&lab.second)
            .expect("open the second clone")
            .resolve_commit(adopt.as_str())
            .is_err(),
        "the second clone does not hold the adopt's commit"
    );
    lab.jj_at(
        &lab.second,
        [
            "new",
            "-r",
            "feat/alpha@origin",
            "-r",
            "feat/beta@origin",
            "-m",
            "the third release, merged by hand",
        ],
    );
    lab.jj_at(&lab.second, ["new"]);
    let commit = CommitId::new(lab.revision(&lab.second, "@-", "commit_id").trim());
    let entries = ledger_entries(&home);

    // When: it is recorded in the second clone.
    let recorded = lab::knives_command(
        &lab.second,
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "release",
            "--repo",
            "demo",
            "cut",
            "release/2026-08-06",
            "--at",
            commit.as_str(),
        ],
    )
    .output()
    .expect("run knives in the second clone");

    // Then: it is recorded: the adopt this clone cannot read holds nothing,
    // so it counts neither for nor against the record, and the line names
    // it.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&holds_nothing_for(&adopt, "this record")),
        "{out}"
    );
    assert!(!out.contains("does not carry the fix by hand"), "{out}");
    assert_eq!(ledger_entries(&home).len(), entries.len() + 1, "{out}");
}

#[test]
fn a_record_in_a_clone_without_the_newest_write_is_refused() {
    // Given: in the work checkout, RELEASE cut of `feat/alpha` and
    // `feat/beta`, fixed by hand in place and adopted, then the next release
    // cut on it, which carries the fix; only the two branches pushed to
    // origin; and a second clone of origin that shares the ledger, which
    // holds neither the adopt's commit nor the next release's, with the third
    // release merged by hand there of the two branches, without the fix.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "a fix by hand"]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    let adopt = commit_at(&lab, RELEASE);
    let cut_next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(
        matches!(cut_next.status.code(), Some(0 | 1)),
        "{}",
        text(&cut_next)
    );
    let next = commit_at(&lab, "release/2026-08-05");
    for branch in ["feat/alpha", "feat/beta"] {
        lab.push_branch(branch);
    }
    let upstream = lab.upstream.to_str().expect("utf-8 path").to_owned();
    lab.jj_at(&lab.second, ["git", "remote", "add", "upstream", &upstream]);
    lab.jj_at(&lab.second, ["git", "fetch", "--all-remotes"]);
    let second = knives::jj::Repo::open(&lab.second).expect("open the second clone");
    assert!(
        second.resolve_commit(adopt.as_str()).is_err()
            && second.resolve_commit(next.as_str()).is_err(),
        "the second clone holds neither the adopt's commit nor the next release's"
    );
    lab.jj_at(
        &lab.second,
        [
            "new",
            "-r",
            "feat/alpha@origin",
            "-r",
            "feat/beta@origin",
            "-m",
            "the third release, merged by hand",
        ],
    );
    lab.jj_at(&lab.second, ["new"]);
    let commit = CommitId::new(lab.revision(&lab.second, "@-", "commit_id").trim());
    let entries = ledger_entries(&home);

    // When: it is recorded in the second clone.
    let recorded = lab::knives_command(
        &lab.second,
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "release",
            "--repo",
            "demo",
            "cut",
            "release/2026-08-06",
            "--at",
            commit.as_str(),
        ],
    )
    .output()
    .expect("run knives in the second clone");

    // Then: it is refused, naming a commit it cannot read, and nothing is
    // written: a clone that cannot read the newest write cannot know what
    // that write carries.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(next.short()) || out.contains(adopt.short()),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

/// Give the second clone of origin, which shares the ledger, the upstream
/// remote, then fetch everything both remotes hold now.
fn fetch_second_clone(lab: &Lab) {
    let upstream = lab.upstream.to_str().expect("utf-8 path").to_owned();
    lab.jj_at(&lab.second, ["git", "remote", "add", "upstream", &upstream]);
    lab.jj_at(&lab.second, ["git", "fetch", "--all-remotes"]);
}

/// Whether the second clone holds `commit`.
fn second_clone_holds(lab: &Lab, commit: &CommitId) -> bool {
    knives::jj::Repo::open(&lab.second)
        .expect("open the second clone")
        .resolve_commit(commit.as_str())
        .is_ok()
}

/// The third release merged by hand in the second clone of `feat/alpha`
/// and `feat/beta` as origin holds them, with `fix.txt` holding `fix` when
/// there is one, and no ref on it. Returns its commit.
fn hand_merge_in_second_clone(lab: &Lab, fix: Option<&str>) -> CommitId {
    lab.jj_at(
        &lab.second,
        [
            "new",
            "-r",
            "feat/alpha@origin",
            "-r",
            "feat/beta@origin",
            "-m",
            "the third release, merged by hand",
        ],
    );
    if let Some(fix) = fix {
        std::fs::write(lab.second.join("fix.txt"), fix).expect("write fix.txt");
    }
    lab.jj_at(&lab.second, ["new"]);
    CommitId::new(lab.revision(&lab.second, "@-", "commit_id").trim())
}

/// `knives release cut` in the second clone, then `args`, whatever its
/// exit.
fn cut_in_second_clone(lab: &Lab, home: &tempfile::TempDir, args: &[&str]) -> Output {
    let args: Vec<&str> = ["--text", "release", "--repo", "demo", "cut"]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
    lab::knives_command(&lab.second, home.path(), lab.temp_path(), &args)
        .output()
        .expect("run knives in the second clone")
}

/// [`adopted_then_cut_lab`] with the two branches and the next release
/// pushed, never the adopt's commit, and the second clone fetched: it holds
/// the newest recorded write, the next release's cut, which carries the
/// fix, and not the adopt's commit. Returns the adopt's commit and the next
/// release's.
fn adopt_unfetched_lab() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let (lab, home, adopt) = adopted_then_cut_lab();
    let next = commit_at(&lab, "release/2026-08-05");
    for branch in ["feat/alpha", "feat/beta", "release/2026-08-05"] {
        lab.push_branch(branch);
    }
    fetch_second_clone(&lab);
    assert!(
        !second_clone_holds(&lab, &adopt) && second_clone_holds(&lab, &next),
        "the second clone holds the next release and not the adopt's commit"
    );
    (lab, home, adopt, next)
}

#[test]
fn a_record_in_a_clone_without_the_adopts_commit_that_holds_its_fix_is_recorded_naming_it() {
    // Given: RELEASE fixed by hand and adopted, the next release cut on it
    // with the fix; a second clone that holds the next release and not the
    // adopt's commit; and the third release merged by hand there, with
    // `fix.txt` as the next release holds it.
    let (lab, home, adopt, _next) = adopt_unfetched_lab();
    let commit = hand_merge_in_second_clone(&lab, Some("fixed by hand\n"));

    // When: it is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-06", "--at", commit.as_str()],
    );

    // Then: it is recorded; the adopt it cannot read is named as holding
    // nothing, in its line and in its event.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-06", &commit)),
        "{out}"
    );
    assert!(
        out.contains(&holds_nothing_for(&adopt, "this record")),
        "{out}"
    );
    let event = newest_event(&home, "release/2026-08-06");
    assert!(
        event.text.contains(&format!(
            "; not held against 1 adopt(s) this repository does not hold: {}",
            adopt.short()
        )),
        "{event:?}"
    );
}

#[test]
fn a_record_in_a_clone_without_the_adopts_commit_that_changes_its_file_is_recorded_naming_it() {
    // Given: the same second clone, and the third release merged by hand
    // there with `fix.txt` changed from what the next release holds.
    let (lab, home, adopt, _next) = adopt_unfetched_lab();
    let commit = hand_merge_in_second_clone(&lab, Some("fixed another way\n"));

    // When: it is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-06", "--at", commit.as_str()],
    );

    // Then: it is recorded, naming the adopt that holds nothing here.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&holds_nothing_for(&adopt, "this record")),
        "{out}"
    );
}

#[test]
fn allow_drop_naming_a_file_of_an_adopt_a_clone_does_not_hold_names_no_drop_and_refuses() {
    // Given: the same second clone, and the third release merged by hand
    // there with `fix.txt` changed from what the next release holds.
    let (lab, home, _adopt, _next) = adopt_unfetched_lab();
    let commit = hand_merge_in_second_clone(&lab, Some("fixed another way\n"));
    let entries = ledger_entries(&home);

    // When: it is recorded in the second clone, `fix.txt` named.
    let named = cut_in_second_clone(
        &lab,
        &home,
        &[
            "release/2026-08-06",
            "--at",
            commit.as_str(),
            "--allow-drop",
            "fix.txt",
        ],
    );

    // Then: it is refused: the adopt holds nothing here, so `fix.txt` is no
    // drop, and a value that names no drop refuses; nothing is written.
    let out = text(&named);
    assert_eq!(named.status.code(), Some(3), "{out}");
    assert!(
        out.contains(
            "demo: refusing: --allow-drop fix.txt names no drop of this write; nothing was \
             written\n"
        ),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

/// [`RELEASE`], a knives cut of `feat/alpha` and `feat/beta`, pushed with
/// both branches and published by a note; then the next release, a knives
/// cut in the work checkout, never pushed: the newest recorded write; and
/// the second clone fetched, which does not hold that write. Returns the
/// next release's commit.
fn newest_write_unfetched_lab() -> (Lab, tempfile::TempDir, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    for branch in ["feat/alpha", "feat/beta", RELEASE] {
        lab.push_branch(branch);
    }
    mark_published(&lab, &home, RELEASE);
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    let newest = commit_at(&lab, "release/2026-08-05");
    fetch_second_clone(&lab);
    assert!(
        !second_clone_holds(&lab, &newest),
        "the second clone does not hold the newest write"
    );
    (lab, home, newest)
}

/// What the composition gate says of a subject, `subject` (`this cut` or
/// `it`), that it cannot hold against `newest`, the next release's cut,
/// which this clone does not hold.
fn not_held_against(subject: &str, newest: &CommitId) -> String {
    format!(
        "{subject} cannot be held against release/2026-08-05's newest recorded write (a cut) {}: \
         this repository does not hold that commit, so it cannot tell what that write carries\n",
        newest.short()
    )
}

#[test]
fn a_record_in_a_clone_without_the_newest_write_is_refused_naming_its_fetch() {
    // Given: a second clone that does not hold the newest recorded write,
    // the next release's cut, and a release merged by hand there of the
    // same two branches.
    let (lab, home, newest) = newest_write_unfetched_lab();
    let commit = hand_merge_in_second_clone(&lab, None);
    let entries = ledger_entries(&home);

    // When: it is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-06", "--at", commit.as_str()],
    );

    // Then: it is refused, naming that write, its release and its commit,
    // with `knives sync` and, where `knives sync` does not bring it, the
    // adopt of that release, and nothing is written: the clone cannot tell
    // what that write carries, so it holds the commit to nothing less.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record release/2026-08-06 at {}: {}",
            commit.short(),
            not_held_against("it", &newest)
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "  nothing was recorded; run `knives sync`, then record a commit that carries what \
             {next} carries; if `knives sync` does not bring {next}, `knives release adopt \
             release/2026-08-05` records the commit this repository holds as release/2026-08-05's \
             newest write, or re-run with --allow-drop to state the drop is intended\n  name \
             each drop: --allow-drop {next}\n",
            next = newest.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

#[test]
fn a_record_refused_while_it_asks_the_remotes_keeps_no_writer_of_its_fork_waiting() {
    // Given: [`unread_reference_lab`], whose record's refusal reads the
    // remotes for a branch or tag at the peer's edit, and that record held
    // at that read.
    let (lab, home, _second, commit) = unread_reference_lab();
    let holding = lab::Holding::git("*\" ls-remote \"*");
    let mut record = lab::knives_command(
        lab.work_path(),
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "release",
            "--repo",
            "demo",
            "cut",
            "release/2026-08-06",
            "--at",
            commit.as_str(),
        ],
    );
    let mut held = holding
        .hold(&mut record)
        .unwrap_or_else(|output| panic!("the record never asked the remotes: {}", text(&output)));

    // When: a statement about a branch of the fork is written, to its end.
    // Had it waited for the record, it would have given up the wait after a
    // minute, while the record is still held, and exited 3.
    let track = lab::knives(
        &lab,
        &home,
        &[
            "--text",
            "track",
            "feat/alpha",
            "--pr",
            "5",
            "--repo",
            "demo",
        ],
    );
    let still_held = held.try_wait().expect("poll the record").is_none();
    let fork_lock_free = lab::lock_is_free(&home.path().join("fork-locks/demo.lock"));
    let recorded = holding.release(held);

    // Then: it was written while the record was held, which had let the
    // fork's lock go; the record then refused as it does unheld.
    assert!(track.status.success(), "{}", text(&track));
    assert!(still_held, "the record was not held: {}", text(&recorded));
    assert!(
        fork_lock_free,
        "the record held the fork's lock while it asked the remotes"
    );
    assert_eq!(recorded.status.code(), Some(3), "{}", text(&recorded));
    assert!(
        text(&recorded).contains("nothing was recorded; record a commit that carries that fix"),
        "{}",
        text(&recorded)
    );
}

#[test]
fn a_record_in_a_clone_without_the_newest_write_goes_ahead_only_where_allow_drop_names_it() {
    // Given: the same second clone and hand merge.
    let (lab, home, newest) = newest_write_unfetched_lab();
    let commit = hand_merge_in_second_clone(&lab, None);
    let entries = ledger_entries(&home);
    let record = |drop: &str| {
        cut_in_second_clone(
            &lab,
            &home,
            &[
                "release/2026-08-06",
                "--at",
                commit.as_str(),
                "--allow-drop",
                drop,
            ],
        )
    };

    // When: it is recorded in the second clone, naming another commit.
    let other = record("0123456789ab");

    // Then: it is refused, as that names no drop, and nothing is written.
    let out = text(&other);
    assert_eq!(other.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record release/2026-08-06 at {}: {}",
            commit.short(),
            not_held_against("it", &newest)
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");

    // When: it is recorded naming that write.
    let named = record(newest.short());

    // Then: it is recorded, and its line and its event say it was not held
    // against that write.
    let out = text(&named);
    assert_eq!(named.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&format!(
            "demo: --allow-drop: recording release/2026-08-06 at {} without holding it against \
             release/2026-08-05's newest recorded write (a cut) {}, which this repository does \
             not hold\n",
            commit.short(),
            newest.short()
        )),
        "{out}"
    );
    let event = newest_event(&home, "release/2026-08-06");
    assert!(
        event.text.contains(&format!(
            "; not held against release/2026-08-05's newest recorded write (a cut) {}, which this \
             repository does not hold",
            newest.short()
        )),
        "{event:?}"
    );
}

#[test]
fn a_cut_in_a_clone_without_the_newest_write_is_refused_naming_its_fetch() {
    // Given: a second clone that does not hold the newest recorded write,
    // the next release's cut, and whose newest release is the published
    // RELEASE.
    let (lab, home, newest) = newest_write_unfetched_lab();
    let entries = ledger_entries(&home);

    // When: the third release is cut in the second clone.
    let cut = cut_in_second_clone(&lab, &home, &["release/2026-08-06"]);

    // Then: it is refused, naming that write, its release and its commit,
    // saying to run `knives sync`, then move that release to it, and where
    // `knives sync` does not bring it, to adopt the release; nothing is cut.
    let out = text(&cut);
    assert_eq!(cut.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut: {}",
            not_held_against("this cut", &newest)
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "  the candidate was discarded; run `knives sync`, then move release/2026-08-05 to \
             {next}, its newest recorded write: `jj bookmark set release/2026-08-05 -r {next} \
             --allow-backwards`; if `knives sync` does not bring {next}, `knives release adopt \
             release/2026-08-05` records the commit this repository holds as \
             release/2026-08-05's newest write, or re-run with --allow-drop to state the drop is \
             intended\n  name each drop: --allow-drop {next}\n",
            next = newest.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
    assert!(
        knives::jj::Repo::open(&lab.second)
            .expect("open the second clone")
            .resolve_commit("release/2026-08-06")
            .is_err(),
        "{out}"
    );
}

#[test]
fn a_record_in_a_clone_without_the_write_an_adopt_replaced_holds_the_file_it_names() {
    // Given: RELEASE fixed by hand in place and adopted, pushed, and fetched
    // by the second clone; then in the work checkout `feat/gamma` included
    // into it, an edit that carries the fix and is never pushed, the fix
    // removed from it by hand in place and adopted, and the release and the
    // branches pushed and fetched by the second clone. That clone holds both
    // adopts and not the edit the second one replaced, so it measures the
    // second adopt against an automerge, which no file of it changes.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "a fix by hand"]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    let first = commit_at(&lab, RELEASE);
    for branch in ["feat/alpha", "feat/beta", RELEASE] {
        lab.push_branch(branch);
    }
    fetch_second_clone(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert_eq!(included.status.code(), Some(0), "{}", text(&included));
    let edit = commit_at(&lab, RELEASE);
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::remove_file(lab.work_path().join("fix.txt")).expect("remove fix.txt");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let removed = knives_release(
        &lab,
        &home,
        &["adopt", RELEASE, "--why", "the fix is not needed"],
    );
    assert_eq!(removed.status.code(), Some(0), "{}", text(&removed));
    let second = commit_at(&lab, RELEASE);
    for branch in ["feat/gamma", RELEASE] {
        lab.push_branch(branch);
    }
    lab.jj_at(&lab.second, ["git", "fetch", "--all-remotes"]);
    assert!(
        second_clone_holds(&lab, &first)
            && second_clone_holds(&lab, &second)
            && !second_clone_holds(&lab, &edit),
        "the second clone holds both adopts and not the edit"
    );
    lab.jj_at(
        &lab.second,
        [
            "new",
            "-r",
            "feat/alpha@origin",
            "-r",
            "feat/beta@origin",
            "-r",
            "feat/gamma@origin",
            "-m",
            "the next release, merged by hand",
        ],
    );
    std::fs::write(lab.second.join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_at(&lab.second, ["new"]);
    let commit = CommitId::new(lab.revision(&lab.second, "@-", "commit_id").trim());
    let entries = ledger_entries(&home);

    // When: the next release, merged by hand with the fix the second adopt
    // removed, is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-05", "--at", commit.as_str()],
    );

    // Then: it is refused by the gate, naming the second adopt: the file
    // that adopt's event names and nothing here measures is held by its
    // content, and the commit does not hold there what that adopt holds.
    // Nothing is written, and the drift check leaves `fix.txt` to the gate.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record release/2026-08-05 at {}: it does not carry the fix by hand \
             of {RELEASE}'s adopt {}, in 1 file(s): fix.txt\n",
            commit.short(),
            second.short()
        )),
        "{out}"
    );
    assert!(!out.contains("!! fix.txt"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

/// RELEASE, a knives cut of `feat/alpha` and `feat/beta`, fixed by hand at
/// `first.txt` and adopted; with `first_fetched`, RELEASE pushed there and
/// the second clone fetched, so that clone holds the first adopt. Then, in
/// the work checkout, `feat/gamma` included, an edit that carries
/// `first.txt` and is never pushed; that edit fixed by hand at `second.txt`
/// and adopted, measured against the edit; the three branches and RELEASE
/// pushed, and the second clone fetched. That clone holds the second adopt
/// and not the edit it replaced, so it measures the second adopt's fix
/// against an automerge of its members, which also differs from the adopt
/// at `first.txt`: the first adopt's fix, which the edit carried. Returns
/// the first adopt's commit and the second's.
fn replaced_edit_unfetched_lab(
    first_fetched: bool,
) -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    let first = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("first.txt", Some("the first fix\n"))],
        "the first fix by hand",
    );
    if first_fetched {
        for branch in ["feat/alpha", "feat/beta", RELEASE] {
            lab.push_branch(branch);
        }
        fetch_second_clone(&lab);
    }
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert_eq!(included.status.code(), Some(0), "{}", text(&included));
    let edit = commit_at(&lab, RELEASE);
    assert_eq!(
        file_at_revision(&lab, RELEASE, "first.txt"),
        "the first fix\n",
        "the edit carries the first fix"
    );
    let second = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("second.txt", Some("the second fix\n"))],
        "the second fix by hand",
    );
    let measured = newest_event(&home, RELEASE);
    assert!(
        measured.text.contains(&format!(
            "measured against the recorded edit {}; changed beyond the baseline's conflicts: \
             second.txt (why:",
            edit.short()
        )),
        "the second adopt measured its fix, second.txt alone, against the edit: {measured:?}"
    );
    for branch in ["feat/alpha", "feat/beta", "feat/gamma", RELEASE] {
        lab.push_branch(branch);
    }
    if first_fetched {
        lab.jj_at(&lab.second, ["git", "fetch", "--all-remotes"]);
    } else {
        fetch_second_clone(&lab);
    }
    assert!(
        second_clone_holds(&lab, &second)
            && !second_clone_holds(&lab, &edit)
            && second_clone_holds(&lab, &first) == first_fetched,
        "the second clone holds the second adopt, not the edit it replaced, and the first adopt \
         only where it was fetched"
    );
    (lab, home, first, second)
}

/// The next release merged by hand in the second clone of `feat/alpha`,
/// `feat/beta` and `feat/gamma` as origin holds them, with `second.txt` as
/// the second adopt holds it and without `first.txt`, and no ref on it.
/// Returns its commit.
fn second_fix_only_merge_in_second_clone(lab: &Lab) -> CommitId {
    lab.jj_at(
        &lab.second,
        [
            "new",
            "-r",
            "feat/alpha@origin",
            "-r",
            "feat/beta@origin",
            "-r",
            "feat/gamma@origin",
            "-m",
            "the next release, merged by hand",
        ],
    );
    std::fs::write(lab.second.join("second.txt"), "the second fix\n").expect("write second.txt");
    lab.jj_at(&lab.second, ["new"]);
    CommitId::new(lab.revision(&lab.second, "@-", "commit_id").trim())
}

/// Whether `out` names RELEASE's adopt `adopt` as one whose fix by hand a
/// commit lacks or leaves undecided.
fn charges_adopt(out: &str, adopt: &CommitId) -> bool {
    out.contains(&format!(
        "the fix by hand of {RELEASE}'s adopt {}, in",
        adopt.short()
    ))
}

#[test]
fn a_clone_without_the_edit_an_adopt_replaced_holds_that_adopt_to_its_own_files_alone() {
    // Given: [`replaced_edit_unfetched_lab`], whose second clone holds
    // neither the first adopt nor the edit the second adopt replaced; and the
    // next release merged by hand there with the second adopt's fix and
    // without the first's.
    let (lab, home, first, second) = replaced_edit_unfetched_lab(false);
    let commit = second_fix_only_merge_in_second_clone(&lab);

    // When: it is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-05", "--at", commit.as_str()],
    );

    // Then: it is recorded. The second adopt's fix is `second.txt`, which the
    // record carries; `first.txt` is the first adopt's fix, and that adopt,
    // which the clone does not hold, holds nothing here and is named.
    let out = text(&recorded);
    assert!(!charges_adopt(&out, &second), "{out}");
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-05", &commit)),
        "{out}"
    );
    assert!(
        out.contains(&holds_nothing_for(&first, "this record")),
        "{out}"
    );
}

#[test]
fn a_clone_without_the_edit_an_adopt_replaced_charges_an_earlier_fix_to_the_adopt_that_made_it() {
    // Given: [`replaced_edit_unfetched_lab`], whose second clone holds the
    // first adopt and not the edit the second adopt replaced; and the next
    // release merged by hand there with the second adopt's fix and without
    // the first's.
    let (lab, home, first, second) = replaced_edit_unfetched_lab(true);
    let commit = second_fix_only_merge_in_second_clone(&lab);
    let entries = ledger_entries(&home);

    // When: it is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-05", "--at", commit.as_str()],
    );

    // Then: it is refused for `first.txt`, naming the first adopt, which made
    // that fix, and never the second, whose fix the record carries. Nothing
    // is written.
    let out = text(&recorded);
    assert!(!charges_adopt(&out, &second), "{out}");
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record release/2026-08-05 at {}: it does not carry the fix by hand \
             of {RELEASE}'s adopt {}, in 1 file(s): first.txt\n",
            commit.short(),
            first.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

#[test]
fn a_clone_without_the_replaced_write_refuses_a_text_adopts_fix_it_cannot_name() {
    // Given: RELEASE, a knives cut of `feat/alpha` and `feat/beta`; then
    // `feat/gamma` included, an edit that is never pushed; then that edit
    // fixed by hand at one file whose path joins 17 pieces with `, `, one
    // more than an older event's text is read for, and adopted, its event as
    // a knives from before the `fix_files` list writes it. The branches and
    // RELEASE are pushed and the second clone fetched, so it holds the adopt
    // and not the edit it replaced, and measures the adopt's fix against an
    // automerge whose text cannot name the 17-piece file.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert_eq!(included.status.code(), Some(0), "{}", text(&included));
    let edit = commit_at(&lab, RELEASE);
    let seventeen = (1..=17)
        .map(|piece| format!("p{piece:02}"))
        .collect::<Vec<_>>()
        .join(", ");
    let adopt = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[(seventeen.as_str(), Some("the fix\n"))],
        "a fix by hand of a wide path",
    );
    without_fix_files(&home, RELEASE);
    for branch in ["feat/alpha", "feat/beta", "feat/gamma", RELEASE] {
        lab.push_branch(branch);
    }
    fetch_second_clone(&lab);
    assert!(
        second_clone_holds(&lab, &adopt) && !second_clone_holds(&lab, &edit),
        "the second clone holds the adopt and not the edit it replaced"
    );
    // and: the next release merged by hand there, a plain merge of the three
    // branches with no file added beyond them, so the only fix it lacks is
    // the 17-piece file.
    lab.jj_at(
        &lab.second,
        [
            "new",
            "-r",
            "feat/alpha@origin",
            "-r",
            "feat/beta@origin",
            "-r",
            "feat/gamma@origin",
            "-m",
            "the next release, merged by hand",
        ],
    );
    lab.jj_at(&lab.second, ["new"]);
    let commit = CommitId::new(lab.revision(&lab.second, "@-", "commit_id").trim());
    let entries = ledger_entries(&home);

    // When: it is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-05", "--at", commit.as_str()],
    );

    // Then: it is refused, naming the adopt and its 17-piece file. The text
    // cannot name that file whole, so the clone does not drop it: it keeps
    // the whole change and refuses. Nothing is written.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "it does not carry the fix by hand of {RELEASE}'s adopt {}, in 1 file(s): {seventeen}\n",
            adopt.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

#[test]
fn a_clone_without_the_replaced_write_charges_a_text_adopt_only_its_own_named_file() {
    // Given: [`replaced_edit_unfetched_lab`], whose second clone holds
    // neither the first adopt nor the edit the second adopt replaced; both
    // adopt events rewritten as a knives from before the `fix_files` list
    // writes them, so each names its file in its text alone; and the next
    // release merged by hand there with the second adopt's fix `second.txt`
    // and without the first's `first.txt`.
    let (lab, home, first, second) = replaced_edit_unfetched_lab(false);
    without_fix_files(&home, RELEASE);
    let commit = second_fix_only_merge_in_second_clone(&lab);

    // When: it is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-05", "--at", commit.as_str()],
    );

    // Then: it is recorded. The second adopt's text names only `second.txt`,
    // which the record carries, so the record does not charge it for the
    // first adopt's `first.txt`; the first adopt, which the clone cannot
    // read, holds nothing here and is named.
    let out = text(&recorded);
    assert!(!charges_adopt(&out, &second), "{out}");
    assert!(!out.contains("first.txt"), "{out}");
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-05", &commit)),
        "{out}"
    );
    assert!(
        out.contains(&holds_nothing_for(&first, "this record")),
        "{out}"
    );
}

#[test]
fn a_clone_without_the_replaced_write_refuses_a_text_adopts_fix_whose_name_holds_a_marker() {
    // Given: RELEASE cut; `feat/gamma` included, an edit never pushed; that
    // edit fixed by hand at one file whose path holds `; why: `, a part the
    // event's text ends a list at, and adopted, its event as a knives from
    // before the `fix_files` list writes it; the branches and RELEASE pushed
    // and the second clone fetched, so it holds the adopt and not the edit it
    // replaced.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert_eq!(included.status.code(), Some(0), "{}", text(&included));
    let edit = commit_at(&lab, RELEASE);
    let marked = "repair; why: keep.txt";
    let adopt = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[(marked, Some("the fix\n"))],
        "a fix by hand of a path that holds a marker",
    );
    without_fix_files(&home, RELEASE);
    for branch in ["feat/alpha", "feat/beta", "feat/gamma", RELEASE] {
        lab.push_branch(branch);
    }
    fetch_second_clone(&lab);
    assert!(
        second_clone_holds(&lab, &adopt) && !second_clone_holds(&lab, &edit),
        "the second clone holds the adopt and not the edit it replaced"
    );
    // and: the next release merged by hand there, a plain merge of the three
    // branches, so the only fix it lacks is the marker file.
    lab.jj_at(
        &lab.second,
        [
            "new",
            "-r",
            "feat/alpha@origin",
            "-r",
            "feat/beta@origin",
            "-r",
            "feat/gamma@origin",
            "-m",
            "the next release, merged by hand",
        ],
    );
    lab.jj_at(&lab.second, ["new"]);
    let commit = CommitId::new(lab.revision(&lab.second, "@-", "commit_id").trim());
    let entries = ledger_entries(&home);

    // When: it is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-05", "--at", commit.as_str()],
    );

    // Then: it is refused, naming the adopt and its marker file. The event's
    // text ends a list at `; why: `, so a reader of its lists would miss the
    // file; the whole-text match reads it whole, so the clone keeps it and
    // refuses rather than record a release that lacks it.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "it does not carry the fix by hand of {RELEASE}'s adopt {}, in 1 file(s): {marked}\n",
            adopt.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

/// Each file of the fork's ledger that holds an `adopt` event of `name`:
/// its path, its frontmatter and its text.
fn adopt_event_files(
    home: &tempfile::TempDir,
    name: &str,
) -> Vec<(std::path::PathBuf, toml::Table, String)> {
    let mut files = Vec::new();
    let ledger = home.path().join("ledger").join("demo");
    for dirent in std::fs::read_dir(&ledger).expect("read the ledger directory") {
        let path = dirent.expect("read a ledger file").path();
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some((frontmatter, text)) = contents
            .strip_prefix("+++\n")
            .and_then(|rest| rest.split_once("+++\n"))
        else {
            continue;
        };
        if text.starts_with(&format!("edited {name} as ")) && text.contains(" parent(s): adopted: ")
        {
            let frontmatter: toml::Table = frontmatter
                .parse()
                .expect("parse an adopt event's frontmatter");
            files.push((path, frontmatter, text.to_owned()));
        }
    }
    files
}

/// Remove the `fix_files` list from each `adopt` event of `name`, so the
/// event reads as a knives from before that list writes it: its text alone
/// names the files of its fix.
fn without_fix_files(home: &tempfile::TempDir, name: &str) {
    let events = adopt_event_files(home, name);
    assert!(!events.is_empty(), "no adopt event of {name}");
    for (path, mut frontmatter, text) in events {
        frontmatter.remove("fix_files");
        let frontmatter = toml::to_string(&frontmatter).expect("write the frontmatter");
        std::fs::write(
            &path,
            format!("+++\n{}\n+++\n{text}", frontmatter.trim_end()),
        )
        .expect("rewrite the adopt event");
    }
}

/// The third release merged by hand in the second clone of `feat/alpha`
/// and `feat/beta` as origin holds them, with the fix at `file`, and no ref
/// on it. Returns its commit.
fn fixed_merge_in_second_clone(lab: &Lab, file: &str) -> CommitId {
    lab.jj_at(
        &lab.second,
        [
            "new",
            "-r",
            "feat/alpha@origin",
            "-r",
            "feat/beta@origin",
            "-m",
            "the third release, merged by hand",
        ],
    );
    std::fs::write(lab.second.join(file), "fixed by hand\n").expect("write the fix");
    lab.jj_at(&lab.second, ["new"]);
    CommitId::new(lab.revision(&lab.second, "@-", "commit_id").trim())
}

#[test]
fn an_adopt_event_that_lists_its_files_reads_in_a_knives_that_does_not_know_the_list() {
    // Given: a ledger whose one file is an adopt event as this knives writes
    // it, with its `fix_files` list, and one more list a later knives may
    // add. Built against an older knives's library, this test is that
    // knives reading the event.
    let home = tempfile::tempdir().expect("a config home");
    let ledger = home.path().join("ledger").join("demo");
    std::fs::create_dir_all(&ledger).expect("create the ledger directory");
    let said = "edited release/2026-08-04 as 0123456789ab (change kkkkkkkkkkkk) with 2 \
                parent(s): adopted: replaces the recorded cut 1123456789ab; measured against \
                the recorded cut 1123456789ab; changed beyond the baseline's conflicts: x, \
                y.txt (why: a fix by hand); parents: feat/alpha@2123456789ab, \
                feat/beta@3123456789ab";
    std::fs::write(
        ledger.join("20260815T221403.000000000Z-0000.md"),
        format!(
            "+++\nts = \"2026-08-15T22:14:03Z\"\nowner = \"ses_fff688\"\n\
             subject = \"release/2026-08-04\"\nkind = \"event\"\n\
             evidence = [\"0123456789ab\", \"2123456789ab\", \"3123456789ab\"]\n\
             [[parents]]\ncommit = \"2123456789ab\"\nbranches = [\"feat/alpha\"]\n\
             [[parents]]\ncommit = \"3123456789ab\"\nbranches = [\"feat/beta\"]\n\
             [[fix_files]]\npath = \"x, y.txt\"\nchange = \"beyond\"\n\
             [[later_list]]\npath = \"w.txt\"\n+++\n{said}\n"
        ),
    )
    .expect("write the adopt event");

    // When: the ledger is read.
    let read = Ledger::at(ledger).read().expect("read the ledger");

    // Then: the event reads, with its subject, its text and its parents,
    // and no problem is named.
    assert!(read.problems.is_empty(), "{:?}", read.problems);
    assert_eq!(read.entries.len(), 1, "{:?}", read.entries);
    let event = &read.entries[0];
    assert_eq!(event.subject.as_deref(), Some("release/2026-08-04"));
    assert_eq!(event.text, said);
    assert_eq!(
        event.parents,
        [
            RecordedParent {
                commit: "2123456789ab".to_owned(),
                branches: vec!["feat/alpha".to_owned()],
            },
            RecordedParent {
                commit: "3123456789ab".to_owned(),
                branches: vec!["feat/beta".to_owned()],
            },
        ]
    );
}

/// Change `files` by hand on `release` in place (`jj squash` into it, which
/// keeps its change id): each written with its content, or removed where it
/// has none; then adopt it with `why`. Returns the adopt's commit.
fn fix_by_hand(
    (lab, home): (&Lab, &tempfile::TempDir),
    release: &str,
    files: &[(&str, Option<&str>)],
    why: &str,
) -> CommitId {
    lab.jj_work(["new", "-r", release]);
    for (file, content) in files {
        let path = lab.work_path().join(file);
        match content {
            Some(content) => std::fs::write(&path, content).expect("write a file by hand"),
            None => std::fs::remove_file(&path).expect("remove a file by hand"),
        }
    }
    lab.jj_work(["squash", "--into", release]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(lab, home, &["adopt", release, "--why", why]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    commit_at(lab, release)
}

/// The next release merged by hand of `feat/alpha` and `feat/beta` in the
/// work checkout, with each of `files` written with its content, and no ref
/// on it. Returns its commit.
fn merged_with(lab: &Lab, files: &[(&str, &str)]) -> CommitId {
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "the next release, merged by hand",
    ]);
    for (file, content) in files {
        std::fs::write(lab.work_path().join(file), content).expect("write a file of the merge");
    }
    lab.jj_work(["new"]);
    commit_of(lab, "@-")
}

#[test]
fn a_record_whose_own_merge_changes_or_deletes_a_fixed_file_is_refused_naming_it() {
    for fixed in [None, Some("fixed another way\n")] {
        // Given: RELEASE fixed by hand at `fix.txt` and adopted; the next
        // release, a knives cut that carries the fix; and the third release
        // merged by hand of the same two branches, whose resolution leaves
        // out `fix.txt` or changes it.
        let (lab, home, adopt) = adopted_then_cut_lab();
        let commit = third_hand_merge(&lab, fixed);
        let entries = ledger_entries(&home);

        // When: it is recorded.
        let refused = record(&lab, &home, "release/2026-08-06", &commit);

        // Then: it is refused, naming the adopt and the file, and nothing
        // is written.
        let out = text(&refused);
        assert_eq!(refused.status.code(), Some(3), "{fixed:?}: {out}");
        assert!(
            out.contains(&format!(
                "demo: refusing to record release/2026-08-06 at {}: it does not carry the fix by \
                 hand of {RELEASE}'s adopt {}, in 1 file(s): fix.txt\n",
                commit.short(),
                adopt.short()
            )),
            "{fixed:?}: {out}"
        );
        assert!(!out.contains("!! fix.txt"), "{fixed:?}: {out}");
        assert_eq!(ledger_entries(&home), entries, "{fixed:?}: {out}");
    }
}

#[test]
fn a_record_without_one_file_of_a_fix_is_refused_for_that_file_alone() {
    // Given: RELEASE, a knives cut of `feat/alpha` and `feat/beta`, fixed by
    // hand in place at `x.txt` and `y.txt` and adopted; then `x.txt` changed
    // by hand again and adopted again, which ends the first adopt's hold on
    // `x.txt` alone; and the next release merged by hand of the two
    // branches, with `x.txt` as the second adopt left it and without
    // `y.txt`.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    let first = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("x.txt", Some("x fixed\n")), ("y.txt", Some("y fixed\n"))],
        "a fix by hand",
    );
    let second = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("x.txt", Some("x refined\n"))],
        "the fix refined",
    );
    let without = merged_with(&lab, &[("x.txt", "x refined\n")]);
    let entries = ledger_entries(&home);

    // When: it is recorded.
    let refused = record(&lab, &home, "release/2026-08-05", &without);

    // Then: it is refused, naming the first adopt and `y.txt` alone, and
    // nothing is written: it carries the second adopt's fix, and the drift
    // check leaves `y.txt` to the gate.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record release/2026-08-05 at {}: it does not carry the fix by hand \
             of {RELEASE}'s adopt {}, in 1 file(s): y.txt\n",
            without.short(),
            first.short()
        )),
        "{out}"
    );
    assert!(!out.contains(&format!("adopt {}", second.short())), "{out}");
    assert!(!out.contains("!! y.txt"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");

    // When: the merge with `y.txt` too is recorded.
    let with = merged_with(&lab, &[("x.txt", "x refined\n"), ("y.txt", "y fixed\n")]);
    let recorded = record(&lab, &home, "release/2026-08-05", &with);

    // Then: it is recorded.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-05", &with)),
        "{out}"
    );
}

#[test]
fn a_listed_fix_file_that_names_no_repository_path_ends_its_hold() {
    // Given: RELEASE, a knives cut of `feat/alpha` and `feat/beta`, fixed by
    // hand in place at `fix.txt` and adopted; then its adopt event's
    // `fix_files` list given two strings that are no repository path, as a
    // peer's ledger may carry.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("fix.txt", Some("fixed by hand\n"))],
        "a fix by hand",
    );
    let events = adopt_event_files(&home, RELEASE);
    assert!(!events.is_empty(), "no adopt event of {RELEASE}");
    for (path, mut frontmatter, text) in events {
        let listed = frontmatter
            .get_mut("fix_files")
            .and_then(toml::Value::as_array_mut)
            .expect("the adopt event lists its files");
        for named in ["a//b", "/x"] {
            let mut file = toml::Table::new();
            file.insert("path".to_owned(), toml::Value::String(named.to_owned()));
            file.insert(
                "change".to_owned(),
                toml::Value::String("beyond".to_owned()),
            );
            listed.push(toml::Value::Table(file));
        }
        let frontmatter = toml::to_string(&frontmatter).expect("write the frontmatter");
        std::fs::write(
            &path,
            format!("+++\n{}\n+++\n{text}", frontmatter.trim_end()),
        )
        .expect("rewrite the adopt event");
    }

    // When: the next release is cut.
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it is cut with the fix: nothing holds a string that is no
    // repository path, so its hold ends, and it is no error.
    let out = text(&next);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{out}");
    assert!(out.contains("cut release/2026-08-05 as"), "{out}");
    assert_eq!(
        file_at_revision(&lab, "release/2026-08-05", "fix.txt"),
        "fixed by hand\n",
        "{out}"
    );
}

#[test]
fn a_record_that_resolves_an_advance_conflict_against_an_adopted_fix_is_refused() {
    // Given: shared.txt on the trunk; RELEASE cut of `feat/alpha` and
    // `feat/beta`, which changes its line 5; RELEASE fixed by hand in place on
    // line 2 and adopted; the next release cut on it, which carries the fix;
    // then `feat/beta` changes line 2 as well, and `advance` writes the
    // release in hand with that line conflicted; and the third release merged
    // by hand of the two branches, which resolves line 2 to `feat/beta`'s
    // line, without the fix.
    let lab = Lab::new();
    lab.upstream_trunk_file("shared.txt", "l1\nl2\nl3\nl4\nl5\n");
    lab.mirror_upstream_trunk_to_origin();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "l1\nl2\nl3\nl4\nl5-beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    lab.jj_work(["new", "-r", RELEASE]);
    std::fs::write(
        lab.work_path().join("shared.txt"),
        "l1\nl2-fixed\nl3\nl4\nl5-beta\n",
    )
    .expect("write the fix");
    lab.jj_work(["squash", "--into", RELEASE]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE, "--why", "a fix by hand"]);
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    let adopt = commit_at(&lab, RELEASE);
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    lab::extend_branch(
        &lab,
        "feat/beta",
        "shared.txt",
        "l1\nl2-beta\nl3\nl4\nl5-beta\n",
    );
    let advanced = knives_release(&lab, &home, &["advance", "feat/beta"]);
    assert!(
        matches!(advanced.status.code(), Some(0 | 1)),
        "{}",
        text(&advanced)
    );
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "the third release, merged by hand",
    ]);
    std::fs::write(
        lab.work_path().join("shared.txt"),
        "l1\nl2-beta\nl3\nl4\nl5-beta\n",
    )
    .expect("resolve line 2 to feat/beta's");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");
    let entries = ledger_entries(&home);

    // When: it is recorded.
    let recorded = knives_release(
        &lab,
        &home,
        &["cut", "release/2026-08-06", "--at", commit.as_str()],
    );

    // Then: it is refused, naming the adopt whose fix it drops, and nothing
    // is written: a write that left the fixed line conflicted did not remove
    // the fix, so the hold on it stands until an adopt states otherwise.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    assert!(out.contains(adopt.short()), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

/// shared.txt on the trunk; RELEASE cut of `feat/alpha` and `feat/beta`,
/// which changes its line 5; RELEASE fixed by hand in place on line 2 and
/// adopted; the next release cut on it, which carries the fix; then
/// `feat/beta` changes line 2 as well, and `advance` writes the next release
/// with that line conflicted. Returns the adopt's commit.
fn advance_conflict_lab() -> (Lab, tempfile::TempDir, CommitId) {
    let lab = Lab::new();
    lab.upstream_trunk_file("shared.txt", "l1\nl2\nl3\nl4\nl5\n");
    lab.mirror_upstream_trunk_to_origin();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "l1\nl2\nl3\nl4\nl5-beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    let adopt = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("shared.txt", Some("l1\nl2-fixed\nl3\nl4\nl5-beta\n"))],
        "a fix by hand",
    );
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    lab::extend_branch(
        &lab,
        "feat/beta",
        "shared.txt",
        "l1\nl2-beta\nl3\nl4\nl5-beta\n",
    );
    let advanced = knives_release(&lab, &home, &["advance", "feat/beta"]);
    assert!(
        matches!(advanced.status.code(), Some(0 | 1)),
        "{}",
        text(&advanced)
    );
    (lab, home, adopt)
}

/// The line a cut prints for RELEASE's fix by hand of `adopt` at
/// shared.txt, which the cut leaves conflicted.
fn inconclusive_fix_line(adopt: &CommitId) -> String {
    format!(
        "  the fix by hand of {RELEASE}'s adopt {}, in 1 file(s): shared.txt: carry check \
         inconclusive (the cut leaves those files conflicted; resolve them in place, then run \
         `knives release adopt`)\n",
        adopt.short()
    )
}

#[test]
fn a_conflicted_cut_keeps_an_adopted_fix_held_and_a_record_without_it_is_refused() {
    // Given: the next release, which `advance` wrote with the fixed line
    // conflicted.
    let (lab, home, adopt) = advance_conflict_lab();

    // When: the third release is cut.
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: it is cut with the conflict for the person to resolve, exit 1,
    // and names the fix as inconclusive at shared.txt, not dropped.
    let out = text(&cut);
    assert_eq!(cut.status.code(), Some(1), "{out}");
    assert!(out.contains(&inconclusive_fix_line(&adopt)), "{out}");
    assert!(!out.contains("does not carry the fix by hand"), "{out}");

    // When: the fourth release, merged by hand of the two branches with line
    // 2 as `feat/beta` has it, is recorded.
    let commit = merged_with(&lab, &[("shared.txt", "l1\nl2-beta\nl3\nl4\nl5-beta\n")]);
    let entries = ledger_entries(&home);
    let recorded = record(&lab, &home, "release/2026-08-07", &commit);

    // Then: it is refused as undecided, naming the adopt, and nothing is
    // written: neither conflicted write is the reference of shared.txt, so
    // the next release's cut is, and it holds the fix; no order of the
    // members' changes is clean from it, and `feat/beta` changes `l2`, the
    // fix's line, so the fix is not shown undone and `--allow-drop` does not
    // settle it.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(3), "{out}");
    for expected in [
        "conflict in every order",
        "shared.txt",
        "--allow-drop does not settle this",
        adopt.short(),
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    assert!(!out.contains("does not carry the fix by hand"), "{out}");
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

#[test]
fn a_conflicted_cut_resolved_in_place_with_the_fix_and_adopted_is_cut_again_cleanly() {
    // Given: the next release, which `advance` wrote with the fixed line
    // conflicted, and the third release cut on it with that conflict.
    let (lab, home, adopt) = advance_conflict_lab();
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);
    assert_eq!(cut.status.code(), Some(1), "{}", text(&cut));
    assert!(
        text(&cut).contains(&inconclusive_fix_line(&adopt)),
        "{}",
        text(&cut)
    );

    // When: the conflict is resolved in place, keeping the fix on line 2 and
    // `feat/beta`'s line 5, the third release is adopted, and the fourth
    // release is cut.
    let fixed = "l1\nl2-fixed\nl3\nl4\nl5-beta\n";
    fix_by_hand(
        (&lab, &home),
        "release/2026-08-06",
        &[("shared.txt", Some(fixed))],
        "the conflict resolved, keeping the fix",
    );
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-07"]);

    // Then: it is cut, carrying the fix, with no fix named as dropped or
    // inconclusive.
    let out = text(&next);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{out}");
    assert!(out.contains("cut release/2026-08-07 as"), "{out}");
    assert!(!out.contains("the fix by hand of"), "{out}");
    assert_eq!(
        file_at_revision(&lab, "release/2026-08-07", "shared.txt"),
        fixed,
        "{out}"
    );
}

#[test]
fn a_measured_older_adopt_holds_no_piece_of_its_text_that_its_own_tree_lacks() {
    // Given: RELEASE fixed by hand with the new file `x, y.txt` and adopted,
    // its event as a knives from before the `fix_files` list writes it, so
    // its text may name `x`, `x, y.txt` and `y.txt`; the next release cut on
    // it; `feat/gamma`, which adds `y.txt`; and the third release merged by
    // hand of the three branches, with the fix.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("x, y.txt", Some("fixed by hand\n"))],
        "a fix by hand",
    );
    without_fix_files(&home, RELEASE);
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    lab.branch("feat/gamma", "y.txt", "gamma\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/gamma",
        "-m",
        "the third release, merged by hand",
    ]);
    std::fs::write(lab.work_path().join("x, y.txt"), "fixed by hand\n").expect("write the fix");
    lab.jj_work(["new"]);
    let commit = commit_of(&lab, "@-");

    // When: it is recorded.
    let recorded = record(&lab, &home, "release/2026-08-06", &commit);

    // Then: it is recorded: this clone measures the adopt, whose change
    // gives its real file, `x, y.txt`, and its own tree holds no `y.txt`, so
    // `feat/gamma`'s `y.txt` is no file of the fix.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-06", &commit)),
        "{out}"
    );
    assert!(!out.contains("the fix by hand of"), "{out}");
}

#[test]
fn a_record_that_holds_a_file_an_adopt_deleted_is_refused_until_a_later_write_holds_it_again() {
    // Given: keep.txt on the trunk; RELEASE cut of `feat/alpha` and
    // `feat/beta`, fixed by hand in place by deleting keep.txt, and adopted;
    // the next release cut on it, which carries the fix; and the third
    // release merged by hand of the two branches, which holds keep.txt.
    let lab = Lab::new();
    lab.upstream_trunk_file("keep.txt", "keep\n");
    lab.mirror_upstream_trunk_to_origin();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    let adopt = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("keep.txt", None)],
        "keep.txt is not needed",
    );
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    let held = merged_with(&lab, &[]);
    let entries = ledger_entries(&home);

    // When: it is recorded.
    let refused = record(&lab, &home, "release/2026-08-06", &held);

    // Then: it is refused, naming the adopt and keep.txt, and nothing is
    // written: the file's absence is the fix.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to record release/2026-08-06 at {}: it does not carry the fix by hand \
             of {RELEASE}'s adopt {}, in 1 file(s): keep.txt\n",
            held.short(),
            adopt.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");

    // When: it is recorded under `--allow-drop`, so the newest recorded
    // write holds keep.txt again; and the fourth release, merged by hand of
    // the same branches, is recorded next.
    let allowed = knives_release(
        &lab,
        &home,
        &[
            "cut",
            "release/2026-08-06",
            "--at",
            held.as_str(),
            "--allow-drop",
            "keep.txt",
        ],
    );
    let out = text(&allowed);
    assert_eq!(allowed.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&format!(
            "demo: --allow-drop: recording release/2026-08-06 at {} without the fix by hand of \
             {RELEASE}'s adopt {}, in 1 file(s): keep.txt\n",
            held.short(),
            adopt.short()
        )),
        "{out}"
    );
    let again = merged_with(&lab, &[]);
    let recorded = record(&lab, &home, "release/2026-08-07", &again);

    // Then: it is recorded: the hold on keep.txt ended where a recorded
    // write holds the file again.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-07", &again)),
        "{out}"
    );
    assert!(!out.contains("the fix by hand of"), "{out}");
}

/// The changelog that [`resolved_changelog_lab`]'s fix by hand writes: each
/// member's block, `feat/beta`'s with its final newline first, then
/// `feat/alpha`'s, which has none, at the end of the file.
const BOTH_BLOCKS: &str = "# Changelog\n## b\n- b\n## a\n- a";

/// `CHANGELOG.md` on the trunk; RELEASE cut of `feat/alpha`, which appends
/// a block with no final newline to it, and `feat/beta`, which appends one
/// with a final newline, so the cut leaves the changelog conflicted: the
/// union never writes a block with no final newline above another. The
/// conflict resolved by hand in place to [`BOTH_BLOCKS`] and adopted with
/// `--why`, its event as a knives from before the `fix_files` list writes
/// it, so its text follows its list of files resolved by hand with
/// `; why: `; then the next release cut on it, which carries the fix; the
/// two branches and the next release pushed, the adopt's commit never; and
/// the second clone fetched. Returns the adopt's commit.
fn resolved_changelog_lab() -> (Lab, tempfile::TempDir, CommitId) {
    let lab = Lab::new();
    lab.upstream_trunk_file("CHANGELOG.md", "# Changelog\n");
    lab.mirror_upstream_trunk_to_origin();
    lab.branch("feat/alpha", "CHANGELOG.md", "# Changelog\n## a\n- a");
    lab.branch("feat/beta", "CHANGELOG.md", "# Changelog\n## b\n- b\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(matches!(cut.status.code(), Some(0 | 1)), "{}", text(&cut));
    assert_eq!(
        knives::jj::conflicted_files(lab.work_path(), RELEASE).expect("list conflicts"),
        ["CHANGELOG.md"],
        "{}",
        text(&cut)
    );
    let adopt = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("CHANGELOG.md", Some(BOTH_BLOCKS))],
        "kept both blocks",
    );
    let event = newest_event(&home, RELEASE);
    assert!(
        event
            .text
            .contains("; resolved by hand: CHANGELOG.md; why: kept both blocks"),
        "{}",
        event.text
    );
    without_fix_files(&home, RELEASE);
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    let next = commit_at(&lab, "release/2026-08-05");
    for branch in ["feat/alpha", "feat/beta", "release/2026-08-05"] {
        lab.push_branch(branch);
    }
    fetch_second_clone(&lab);
    assert!(
        !second_clone_holds(&lab, &adopt) && second_clone_holds(&lab, &next),
        "the second clone holds the next release and not the adopt's commit"
    );
    (lab, home, adopt)
}

#[test]
fn an_older_adopt_whose_resolved_list_a_reason_follows_holds_nothing_where_its_commit_is_absent() {
    // Given: RELEASE's changelog conflict resolved by hand and adopted with
    // `--why`, its event as a knives from before the `fix_files` list writes
    // it, `…; resolved by hand: CHANGELOG.md; why: kept both blocks`, which
    // also reads as one file `CHANGELOG.md; why: kept both blocks`; the next
    // release cut on it; a second clone that holds the next release and not
    // the adopt's commit; and the third release merged by hand there, which
    // holds the fix.
    let (lab, home, adopt) = resolved_changelog_lab();
    lab.jj_at(
        &lab.second,
        [
            "new",
            "-r",
            "feat/alpha@origin",
            "-r",
            "feat/beta@origin",
            "-m",
            "the third release, merged by hand",
        ],
    );
    std::fs::write(lab.second.join("CHANGELOG.md"), BOTH_BLOCKS).expect("resolve the changelog");
    lab.jj_at(&lab.second, ["new"]);
    let commit = CommitId::new(lab.revision(&lab.second, "@-", "commit_id").trim());

    // When: it is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-06", "--at", commit.as_str()],
    );

    // Then: it is recorded: the adopt that the clone does not hold holds
    // nothing, however its text reads, and is named in the line and the
    // event.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-06", &commit)),
        "{out}"
    );
    assert!(
        out.contains(&holds_nothing_for(&adopt, "this record")),
        "{out}"
    );
    let event = newest_event(&home, "release/2026-08-06");
    assert!(
        event.text.contains(&format!(
            "; not held against 1 adopt(s) this repository does not hold: {}",
            adopt.short()
        )),
        "{event:?}"
    );

    // When: in a lab built the same way, the third release is merged by hand
    // in the work checkout, which holds the adopt's commit, and recorded
    // there.
    let (lab, home, _adopt) = resolved_changelog_lab();
    let commit = merged_with(&lab, &[("CHANGELOG.md", BOTH_BLOCKS)]);
    let measured = record(&lab, &home, "release/2026-08-06", &commit);

    // Then: it measures the fix from the adopt's change, as it always did,
    // and records the commit, which carries it.
    let out = text(&measured);
    assert_eq!(measured.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-06", &commit)),
        "{out}"
    );
    assert!(!out.contains("cannot be held against"), "{out}");
}

/// A commit that no repository here holds: a write that a peer recorded and
/// never pushed.
const UNPUSHED: &str = "0123456789abcdef0123456789abcdef01234567";

/// Record an edit of `name` that a peer wrote just before `write`, the
/// newest recorded write of `name`, and never pushed, at `commit`: a copy of
/// `write`'s event that names `commit`, filed to sort just before it, as a
/// ledger pulled from that peer holds it.
fn unpushed_edit_before(home: &tempfile::TempDir, name: &str, (write, commit): (&CommitId, &str)) {
    let ledger = home.path().join("ledger").join("demo");
    let said = format!("edited {name} as {} ", write.short());
    for dirent in std::fs::read_dir(&ledger).expect("read the ledger directory") {
        let path = dirent.expect("read a ledger file").path();
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !contents.contains(&said) {
            continue;
        }
        let file = path
            .file_name()
            .and_then(|file| file.to_str())
            .expect("a ledger file name");
        let (stamp, rest) = file.split_once('Z').expect("an entry file name");
        let (seconds, nanoseconds) = stamp.split_once('.').expect("an entry file stamp");
        let nanoseconds: u32 = nanoseconds.parse().expect("the stamp's nanoseconds");
        assert!(nanoseconds > 0, "no stamp sorts just before {file}");
        let earlier = format!("{seconds}.{:09}Z{rest}", nanoseconds - 1);
        let copied = contents
            .replace(write.as_str(), commit)
            .replace(write.short(), &commit[..12]);
        std::fs::write(ledger.join(earlier), copied).expect("write the peer's edit");
        return;
    }
    panic!("no event records {name} at {write}");
}

/// shared.txt on the trunk; RELEASE cut of `feat/alpha` and `feat/beta`,
/// which changes its line 5; RELEASE fixed by hand in place on line 2 and
/// adopted; RELEASE fixed by hand again with the new file `x, shared.txt`
/// and adopted, both adopt events as a knives from before the `fix_files`
/// list writes them, so the second one's text may name `x`, `x, shared.txt`
/// and `shared.txt`; the next release cut on it; then `feat/beta` changes
/// line 2 as well, and `advance` writes the next release with that line
/// conflicted; a peer's edit of the next release recorded just before that
/// write, whose commit no remote holds; and the third release merged by hand
/// in the work checkout with `x, shared.txt` and with line 2 of `shared.txt`
/// as `feat/beta` has it. So the second adopt's own tree holds `shared.txt`,
/// a file its change leaves out, and the walk for that file's reference
/// passes the conflicted newest write and stops at the peer's edit, which
/// this repository does not hold. Returns the second adopt's commit and the
/// hand merge's.
fn unread_reference_lab() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.upstream_trunk_file("shared.txt", "l1\nl2\nl3\nl4\nl5\n");
    lab.mirror_upstream_trunk_to_origin();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "l1\nl2\nl3\nl4\nl5-beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("shared.txt", Some("l1\nl2-fixed\nl3\nl4\nl5-beta\n"))],
        "a fix by hand",
    );
    let second = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[("x, shared.txt", Some("fixed by hand\n"))],
        "a second fix by hand",
    );
    without_fix_files(&home, RELEASE);
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    lab::extend_branch(
        &lab,
        "feat/beta",
        "shared.txt",
        "l1\nl2-beta\nl3\nl4\nl5-beta\n",
    );
    let advanced = knives_release(&lab, &home, &["advance", "feat/beta"]);
    assert!(
        matches!(advanced.status.code(), Some(0 | 1)),
        "{}",
        text(&advanced)
    );
    let newest = commit_at(&lab, "release/2026-08-05");
    unpushed_edit_before(&home, "release/2026-08-05", (&newest, UNPUSHED));
    with_lab_origin(&lab, home.path());
    let commit = merged_with(&lab, &[("x, shared.txt", "fixed by hand\n")]);
    (lab, home, second, commit)
}

#[test]
fn a_record_that_lacks_a_named_file_whose_reference_write_no_remote_holds_keeps_the_adopt_remedy() {
    // Given: [`unread_reference_lab`].
    let (lab, home, second, commit) = unread_reference_lab();
    let entries = ledger_entries(&home);

    // When: the third release, merged by hand with `x, shared.txt` and with
    // line 2 of `shared.txt` as `feat/beta` has it, is recorded.
    let refused = record(&lab, &home, "release/2026-08-06", &commit);

    // Then: it is refused, naming the second adopt at `shared.txt`, which
    // no commit carries here: the walk for its reference stopped at the
    // peer's edit, which no remote has a branch or tag at, so no fetch is
    // named; the remedy keeps the commit for the first adopt's fix, which a
    // commit carries, and the adopt that keeps the new content; and nothing
    // is written.
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "it does not carry the fix by hand of {RELEASE}'s adopt {}, in 1 file(s): \
             shared.txt\n",
            second.short()
        )),
        "{out}"
    );
    assert!(
        out.contains(
            "\n  nothing was recorded; record a commit that carries that fix; to keep the new \
             content of those files, edit release/2026-08-05 by hand to hold it and run `knives \
             release adopt release/2026-08-05`, or re-run with --allow-drop to state the drop is \
             intended\n"
        ),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), entries, "{out}");
}

/// RELEASE fixed by hand with one new file whose path joins 17 pieces with
/// `, `, one more than an older event's text is read for, and adopted, its
/// event as a knives from before the `fix_files` list writes it; the next
/// release cut on it, which holds the file; the two branches and the next
/// release pushed, the adopt's commit never; and a second clone that holds
/// the next release and not the adopt's commit. With `published`, the next
/// release is published by a note, so a cut that starts identical to it is
/// the composition to edit. Returns the adopt's commit, the next release's
/// and the file.
fn unread_adopt_lab(published: bool) -> (Lab, tempfile::TempDir, CommitId, CommitId, String) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert_eq!(cut.status.code(), Some(0), "{}", text(&cut));
    let seventeen = (1..=17)
        .map(|piece| format!("p{piece:02}"))
        .collect::<Vec<_>>()
        .join(", ");
    let adopt = fix_by_hand(
        (&lab, &home),
        RELEASE,
        &[(seventeen.as_str(), Some("fixed by hand\n"))],
        "a fix by hand",
    );
    without_fix_files(&home, RELEASE);
    let next = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(matches!(next.status.code(), Some(0 | 1)), "{}", text(&next));
    let next = commit_at(&lab, "release/2026-08-05");
    for branch in ["feat/alpha", "feat/beta", "release/2026-08-05"] {
        lab.push_branch(branch);
    }
    if published {
        mark_published(&lab, &home, "release/2026-08-05");
    }
    fetch_second_clone(&lab);
    assert!(
        !second_clone_holds(&lab, &adopt) && second_clone_holds(&lab, &next),
        "the second clone holds the next release and not the adopt's commit"
    );
    (lab, home, adopt, next, seventeen)
}

/// The line that says RELEASE's adopt `adopt`, which the clone does not
/// hold, holds nothing for `subject`, `this record` or `this cut`.
fn holds_nothing_for(adopt: &CommitId, subject: &str) -> String {
    format!(
        "demo: the fix by hand of {RELEASE}'s adopt {adopt} holds nothing here: this repository \
         does not hold {adopt}, so nothing here can tell what it changed; fetch it with `knives \
         sync` to hold {subject} against it\n",
        adopt = adopt.short()
    )
}

#[test]
fn an_older_adopt_a_clone_cannot_read_holds_nothing_and_the_record_goes_ahead_naming_it() {
    // Given: [`unread_adopt_lab`], and the third release merged by hand in
    // the second clone with the file the next release holds.
    let (lab, home, adopt, _next, file) = unread_adopt_lab(false);
    let commit = fixed_merge_in_second_clone(&lab, &file);

    // When: it is recorded in the second clone.
    let recorded = cut_in_second_clone(
        &lab,
        &home,
        &["release/2026-08-06", "--at", commit.as_str()],
    );

    // Then: it is recorded; the adopt the clone cannot read is named as
    // holding nothing, in its line and its event; it counts neither for nor
    // against the record.
    let out = text(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(
        out.contains(&recorded_line("release/2026-08-06", &commit)),
        "{out}"
    );
    assert!(
        out.contains(&holds_nothing_for(&adopt, "this record")),
        "{out}"
    );
    assert!(!out.contains("cannot be held against"), "{out}");
    let event = newest_event(&home, "release/2026-08-06");
    assert!(
        event.text.contains(&format!(
            "; not held against 1 adopt(s) this repository does not hold: {}",
            adopt.short()
        )),
        "{event:?}"
    );
}

#[test]
fn a_cut_in_a_clone_that_cannot_read_an_older_adopt_goes_ahead_naming_it() {
    // Given: [`unread_adopt_lab`] with the next release published, so the
    // third release cut in the second clone starts identical to it and goes
    // on to the gate.
    let (lab, home, adopt, _next, _file) = unread_adopt_lab(true);

    // When: the third release is cut in the second clone, with no `--at`.
    let cut = cut_in_second_clone(&lab, &home, &["release/2026-08-06"]);

    // Then: it is cut, naming the adopt the clone cannot read as holding
    // nothing, in its line and in its event.
    let out = text(&cut);
    assert_ne!(cut.status.code(), Some(3), "{out}");
    assert!(out.contains("cut release/2026-08-06 as"), "{out}");
    assert!(
        out.contains(&holds_nothing_for(&adopt, "this cut")),
        "{out}"
    );
    assert!(!out.contains("cannot be held against"), "{out}");
    let event = newest_event(&home, "release/2026-08-06");
    assert!(
        event.text.contains(&format!(
            "; not held against 1 adopt(s) this repository does not hold: {}",
            adopt.short()
        )),
        "{event:?}"
    );
}
