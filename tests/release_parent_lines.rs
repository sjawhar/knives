//! `knives release members --verify` reads the release commit's parent block:
//! the lines after `release: <name>` and an empty line, each
//! `parent <full commit id> from <source>`. A line whose id is no parent of
//! the commit is false, and `--verify` names it, says that `knives release
//! adopt` writes the lines again where the release is not published, and
//! exits 1, as it does where a member was rewritten in place after a knives
//! write and jj rewrote the release on the member's new commit with the old
//! message, pushed and adopted or not. A parent with no line is no finding.
//! A release with one parent on top of its cut is read with the merge below
//! it, each commit's block against its own parents, and no commit between
//! them is read; one with no merge below it is read alone. Bare `members`
//! reads no block, and its JSON report's list of false lines is empty.
//!
//! `knives release adopt` writes the block again where it is not true and
//! the release is unpublished: in that same shape, jj having written the
//! release again over a member rewritten in place or squashed into, it
//! records a copy of the release with the same tree, parents and change,
//! whose block names each parent, the member by its new commit, and
//! `--verify` passes it. Where the release is published it records the
//! release as it is, with the event it writes without a false line, and
//! names the false line on stderr once.
//!
//! This file uses only what `tests/common/lab.rs` and the library have before
//! the reader: it runs on a checkout from before the fix too.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::ids::CommitId;
use lab::{
    Lab, ReleaseOutput, adopt, commit_at, home_after_first_cut, is_visible, knives_release,
    release_command, release_test_home, stdout, text,
};

const RELEASE: &str = "release/2026-08-04";

/// Alpha and beta on files of their own, cut as the release.
fn two_branch_cut() -> (Lab, tempfile::TempDir) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    (lab, home)
}

/// Rewrite alpha in place, as `hand_edit_over_a_rewritten_member` in
/// `tests/release_adopt.rs` does: jj rewrites the release on alpha's new
/// commit and keeps its message. Returns alpha's commit before the rewrite.
fn rewrite_alpha_in_place(lab: &Lab) -> CommitId {
    let (alpha, cut) = (commit_at(lab, "feat/alpha"), commit_at(lab, RELEASE));
    lab.jj_work(["edit", "feat/alpha"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha, rewritten\n").expect("rewrite alpha");
    lab.jj_work(["new"]);
    assert_ne!(commit_at(lab, "feat/alpha"), alpha, "jj rewrote alpha");
    assert_ne!(commit_at(lab, RELEASE), cut, "jj rewrote the release");
    alpha
}

/// A one-parent commit on the release, writing a file, described `message`,
/// with the release bookmark moved onto it.
fn edit_on_top_of_the_release(lab: &Lab, message: &str) {
    lab.jj_work(["new", "-r", RELEASE, "-m", message]);
    std::fs::write(lab.work.join("notes.txt"), "by hand\n").expect("write a note");
    lab.jj_work(["bookmark", "set", RELEASE, "-r", "@"]);
    lab.jj_work(["new"]);
}

/// `knives release members <args>` with `output`, whatever its exit.
fn members(
    lab: &Lab,
    home: &tempfile::TempDir,
    output: ReleaseOutput,
    args: &[&str],
) -> std::process::Output {
    let mut command = vec!["members", RELEASE];
    command.extend_from_slice(args);
    release_command(lab, home, output, &command)
        .output()
        .expect("run knives release members")
}

/// `knives --json release members <args>`'s report, parsed.
fn members_json(
    lab: &Lab,
    home: &tempfile::TempDir,
    args: &[&str],
) -> (std::process::Output, serde_json::Value) {
    let output = members(lab, home, ReleaseOutput::Json, args);
    let report = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("members emits JSON ({error}): {}", text(&output)));
    (output, report)
}

/// Print what a failing assertion needs: each of `revisions`' parent lines
/// beside its parents as jj reads them, then the command's output.
fn show(lab: &Lab, revisions: &[&str], output: &std::process::Output) {
    let repo = knives::jj::Repo::open(&lab.work).expect("open the work checkout");
    for revision in revisions {
        let message = repo.description_of(revision).expect("read the message");
        let parents = repo.parent_commits(revision).expect("read the parents");
        println!(
            "{revision} at {}: parents {}",
            commit_at(lab, revision).as_str(),
            parents
                .iter()
                .map(CommitId::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        );
        for line in message.lines().filter(|line| line.starts_with("parent")) {
            println!("  {line}");
        }
    }
    println!("{}", text(output));
}

/// The `members --verify` row of the false line `line` in `commit`'s message.
fn false_line_row(commit: &CommitId, line: &str) -> String {
    format!(
        "!! the message of {} holds `{line}`, which names none of its parents as \
         `parent <full commit id> from <source>`",
        commit.short()
    )
}

/// The `members --verify` line after the false rows where the release
/// commit `release` holds one.
fn adopt_row(release: &CommitId) -> String {
    format!(
        "  `knives release adopt` writes the parent lines of {} again where the release is \
         not published",
        release.short()
    )
}

/// Every row in `out` that names a false parent line or what `adopt` does
/// with one.
fn false_line_rows(out: &str) -> Vec<&str> {
    out.lines()
        .filter(|line| {
            line.starts_with("!! the message of ") || line.starts_with("  `knives release adopt`")
        })
        .collect()
}

#[test]
fn verify_names_the_line_of_a_member_rewritten_in_place_and_exits_with_findings() {
    // Given: the cut, then alpha rewritten in place, so the release's message
    // names alpha's old commit, which is no parent of it.
    let (lab, home) = two_branch_cut();
    let old_alpha = rewrite_alpha_in_place(&lab);
    let release = commit_at(&lab, RELEASE);
    let line = format!("parent {} from feat/alpha", old_alpha.as_str());

    // When
    let output = members(&lab, &home, ReleaseOutput::Text, &["--verify"]);
    show(&lab, &[RELEASE], &output);

    // Then: one row names that line and the release commit, the next says
    // what `adopt` does, and the command exits with findings.
    let out = stdout(&output);
    assert_eq!(
        false_line_rows(&out),
        [false_line_row(&release, &line), adopt_row(&release)],
        "{out}"
    );
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));

    // And: the JSON report carries the line and its commit, and exits 1.
    let (output, report) = members_json(&lab, &home, &["--verify"]);
    show(&lab, &[RELEASE], &output);
    assert_eq!(
        report["false_parent_lines"],
        serde_json::json!([{ "commit": release.as_str(), "line": line }]),
        "{report}"
    );
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
}

#[test]
fn verify_names_the_line_of_a_rewritten_release_pushed_and_adopted() {
    // Given: alpha rewritten in place, the release jj wrote again pushed to
    // the publish remote, then adopted.
    let (lab, home) = two_branch_cut();
    let old_alpha = rewrite_alpha_in_place(&lab);
    lab.push_branch(RELEASE);
    let release = commit_at(&lab, RELEASE);
    let line = format!("parent {} from feat/alpha", old_alpha.as_str());
    adopt(&lab, &home, RELEASE, "alpha was rewritten in place");
    assert_eq!(commit_at(&lab, RELEASE), release, "adopt kept the commit");

    // When
    let output = members(&lab, &home, ReleaseOutput::Text, &["--verify"]);
    show(&lab, &[RELEASE], &output);

    // Then: the line is named, and the command exits with findings.
    let out = stdout(&output);
    assert_eq!(
        false_line_rows(&out),
        [false_line_row(&release, &line), adopt_row(&release)],
        "{out}"
    );
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
}

#[test]
fn verify_passes_a_cut_whose_block_is_true() {
    // Given: the cut, nothing rewritten.
    let (lab, home) = two_branch_cut();

    // When
    let output = members(&lab, &home, ReleaseOutput::Text, &["--verify"]);
    show(&lab, &[RELEASE], &output);

    // Then: no row names a false line, and the command exits 0.
    let out = stdout(&output);
    assert_eq!(false_line_rows(&out), Vec::<&str>::new(), "{out}");
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
}

#[test]
fn the_members_report_always_carries_its_list_of_false_lines() {
    // Given: the cut, nothing rewritten.
    let (lab, home) = two_branch_cut();

    // When: `--verify` reads its block, which is true.
    let (output, report) = members_json(&lab, &home, &["--verify"]);
    show(&lab, &[RELEASE], &output);

    // Then: the JSON report holds the list, and it is empty.
    assert_eq!(
        report["false_parent_lines"],
        serde_json::json!([]),
        "{report}"
    );
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));

    // When: alpha is rewritten in place, so the block holds a false line,
    // and bare `members` reads no block.
    rewrite_alpha_in_place(&lab);
    let (output, report) = members_json(&lab, &home, &[]);
    show(&lab, &[RELEASE], &output);

    // Then: the list is there, and empty.
    assert_eq!(
        report["false_parent_lines"],
        serde_json::json!([]),
        "{report}"
    );
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
}

#[test]
fn verify_passes_a_release_whose_block_lacks_a_line_for_a_parent() {
    // Given: the cut, its message written again by hand with no line for
    // alpha.
    let (lab, home) = two_branch_cut();
    let beta = commit_at(&lab, "feat/beta");
    let message = format!(
        "release: {RELEASE}\n\nparent {} from feat/beta",
        beta.as_str()
    );
    lab.jj_work(["describe", "-r", RELEASE, "-m", &message]);

    // When
    let output = members(&lab, &home, ReleaseOutput::Text, &["--verify"]);
    show(&lab, &[RELEASE], &output);

    // Then: a parent with no line is no finding.
    let out = stdout(&output);
    assert_eq!(false_line_rows(&out), Vec::<&str>::new(), "{out}");
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
}

#[test]
fn verify_names_a_false_line_of_a_one_parent_release_on_its_cut_with_that_commit() {
    // Given: a one-parent commit on the cut, the release, whose message
    // names its one parent and alpha, which is a parent of the cut and not
    // of it.
    let (lab, home) = two_branch_cut();
    let (cut, alpha) = (commit_at(&lab, RELEASE), commit_at(&lab, "feat/alpha"));
    let line = format!("parent {} from feat/alpha", alpha.as_str());
    edit_on_top_of_the_release(
        &lab,
        &format!(
            "release: {RELEASE}\n\nparent {} from {RELEASE}\n{line}",
            cut.as_str()
        ),
    );
    let release = commit_at(&lab, RELEASE);

    // When
    let output = members(&lab, &home, ReleaseOutput::Text, &["--verify"]);
    show(&lab, &[RELEASE, cut.as_str()], &output);

    // Then: read against its one parent, alpha's line is false; the cut's
    // own block is true.
    let out = stdout(&output);
    assert!(
        out.contains("has one parent; --verify reads the members of the merge below it"),
        "{out}"
    );
    assert_eq!(
        false_line_rows(&out),
        [false_line_row(&release, &line), adopt_row(&release)],
        "{out}"
    );
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));

    // When (control): the same edit, its message naming only its parent.
    let (lab, home) = two_branch_cut();
    let cut = commit_at(&lab, RELEASE);
    edit_on_top_of_the_release(
        &lab,
        &format!(
            "release: {RELEASE}\n\nparent {} from {RELEASE}",
            cut.as_str()
        ),
    );
    let output = members(&lab, &home, ReleaseOutput::Text, &["--verify"]);
    show(&lab, &[RELEASE, cut.as_str()], &output);

    // Then: it passes.
    let out = stdout(&output);
    assert_eq!(false_line_rows(&out), Vec::<&str>::new(), "{out}");
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
}

#[test]
fn verify_names_a_false_line_of_the_merge_below_a_one_parent_release_with_the_merge() {
    // Given: alpha rewritten in place, so the cut's message names alpha's
    // old commit; then a one-parent commit on it, the release, whose message
    // is no release message.
    let (lab, home) = two_branch_cut();
    let old_alpha = rewrite_alpha_in_place(&lab);
    let merge = commit_at(&lab, RELEASE);
    let line = format!("parent {} from feat/alpha", old_alpha.as_str());
    edit_on_top_of_the_release(&lab, "a later edit");

    // When
    let output = members(&lab, &home, ReleaseOutput::Text, &["--verify"]);
    show(&lab, &[RELEASE, merge.as_str()], &output);

    // Then: the merge's block, read against the merge's parents, holds the
    // false line, and the row names the merge; `adopt` writes no line of
    // the merge, so no row says it does.
    let out = stdout(&output);
    assert_eq!(
        false_line_rows(&out),
        [false_line_row(&merge, &line)],
        "{out}"
    );
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
}

#[test]
fn verify_reads_no_commit_between_a_one_parent_release_and_the_merge_below_it() {
    // Given: a one-parent commit on the cut whose message names alpha, no
    // parent of it; then a one-parent commit on that one, the release, whose
    // block names its one parent.
    let (lab, home) = two_branch_cut();
    let (cut, alpha) = (commit_at(&lab, RELEASE), commit_at(&lab, "feat/alpha"));
    edit_on_top_of_the_release(
        &lab,
        &format!(
            "release: {RELEASE}\n\nparent {} from feat/alpha",
            alpha.as_str()
        ),
    );
    let between = commit_at(&lab, RELEASE);
    edit_on_top_of_the_release(
        &lab,
        &format!(
            "release: {RELEASE}\n\nparent {} from {RELEASE}",
            between.as_str()
        ),
    );

    // When
    let output = members(&lab, &home, ReleaseOutput::Text, &["--verify"]);
    show(&lab, &[RELEASE, between.as_str(), cut.as_str()], &output);

    // Then: the release's block and the cut's are true, and the commit
    // between them is not read.
    let out = stdout(&output);
    assert!(
        out.contains("has one parent; --verify reads the members of the merge below it"),
        "{out}"
    );
    assert_eq!(false_line_rows(&out), Vec::<&str>::new(), "{out}");
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
}

#[test]
fn verify_reads_only_the_block_of_a_one_parent_release_with_no_merge_below_it() {
    // Given: alpha's commit described with a block that names beta, no
    // parent of it; then a one-parent commit on alpha, the release, whose
    // block names alpha and beta, and beta is no parent of it either.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let beta = commit_at(&lab, "feat/beta");
    lab.jj_work([
        "describe",
        "-r",
        "feat/alpha",
        "-m",
        &format!(
            "release: release/2026-08-01\n\nparent {} from feat/beta-below",
            beta.as_str()
        ),
    ]);
    let alpha = commit_at(&lab, "feat/alpha");
    let line = format!("parent {} from feat/beta", beta.as_str());
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-m",
        &format!(
            "release: {RELEASE}\n\nparent {} from feat/alpha\n{line}",
            alpha.as_str()
        ),
    ]);
    lab.jj_work(["bookmark", "create", RELEASE, "-r", "@"]);
    lab.jj_work(["new"]);
    let release = commit_at(&lab, RELEASE);

    // When
    let output = members(&lab, &home, ReleaseOutput::Text, &["--verify"]);
    show(&lab, &[RELEASE, "feat/alpha"], &output);

    // Then: the release's own block is read against its one parent, and
    // alpha's is not read.
    let out = stdout(&output);
    assert!(
        !out.contains("has one parent; --verify reads the members of the merge below it"),
        "{out}"
    );
    assert_eq!(
        false_line_rows(&out),
        [false_line_row(&release, &line), adopt_row(&release)],
        "{out}"
    );
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
}

#[test]
fn verify_names_a_false_line_beside_a_problem_and_exits_incomplete() {
    // Given: alpha rewritten in place, then the trunk's bookmarks forgotten,
    // so the upstream trunk does not resolve: a problem.
    let (lab, home) = two_branch_cut();
    let old_alpha = rewrite_alpha_in_place(&lab);
    let release = commit_at(&lab, RELEASE);
    let line = format!("parent {} from feat/alpha", old_alpha.as_str());
    lab.jj_work(["bookmark", "forget", "--include-remotes", "main"]);

    // When
    let output = members(&lab, &home, ReleaseOutput::Text, &["--verify"]);
    show(&lab, &[RELEASE], &output);

    // Then: the row still names the line, and the problem makes the exit
    // incomplete.
    let out = stdout(&output);
    assert!(
        out.contains("!! cannot resolve upstream trunk main@upstream"),
        "{out}"
    );
    assert_eq!(
        false_line_rows(&out),
        [false_line_row(&release, &line), adopt_row(&release)],
        "{out}"
    );
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
}

#[test]
fn verify_of_a_reference_that_does_not_resolve_exits_incomplete() {
    // Given: the cut; a dated name no bookmark holds.
    let (lab, home) = two_branch_cut();

    // When
    let output = knives_release(&lab, &home, &["members", "release/2026-08-05", "--verify"]);
    show(&lab, &[RELEASE], &output);

    // Then
    assert_eq!(
        false_line_rows(&stdout(&output)),
        Vec::<&str>::new(),
        "{}",
        text(&output)
    );
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
}

#[test]
fn bare_members_reads_no_parent_block() {
    // Given: alpha rewritten in place, so the release's message holds a
    // false line.
    let (lab, home) = two_branch_cut();
    let old_alpha = rewrite_alpha_in_place(&lab);

    // When
    let output = knives_release(&lab, &home, &["members", RELEASE]);
    show(&lab, &[RELEASE], &output);

    // Then: as before the reader: no row names the line, and it exits 0.
    let out = stdout(&output);
    assert_eq!(false_line_rows(&out), Vec::<&str>::new(), "{out}");
    assert!(!out.contains(old_alpha.as_str()), "{out}");
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
}

/// The newest event the ledger records about the release.
fn newest_event(home: &tempfile::TempDir) -> knives::ledger::Entry {
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read the ledger")
        .entries;
    entries
        .iter()
        .rev()
        .find(|entry| {
            entry.kind == knives::ledger::Kind::Event && entry.subject.as_deref() == Some(RELEASE)
        })
        .cloned()
        .unwrap_or_else(|| panic!("no event about {RELEASE}: {entries:?}"))
}

/// The cut, then `feat/gamma` included, then a fix squashed into gamma's
/// commit, as a635833c's member was: jj writes gamma and the release again,
/// and keeps the release's message, which names gamma's old commit. Returns
/// the lab, its home, the include's commit and gamma's commit before the
/// squash.
fn squash_into_an_included_member() -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let (lab, home) = two_branch_cut();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert_eq!(included.status.code(), Some(0), "{}", text(&included));
    let (write, gamma) = (commit_at(&lab, RELEASE), commit_at(&lab, "feat/gamma"));
    lab.jj_work(["new", "feat/gamma"]);
    std::fs::write(lab.work.join("gamma-fix.txt"), "fix\n").expect("write the fix");
    lab.jj_work(["squash", "--use-destination-message"]);
    assert_ne!(commit_at(&lab, "feat/gamma"), gamma, "jj rewrote gamma");
    assert_ne!(commit_at(&lab, RELEASE), write, "jj rewrote the release");
    (lab, home, write, gamma)
}

/// Assert that `--verify` names `old`, the false line of the release in
/// hand, and exits 1; that `adopt` then exits 0, recording a copy of the
/// release, with its tree, parents and change, whose message is the old one
/// with `new`, the line of the parent `old` stood for, in its place, so that
/// it names each parent once, and reports both lines; that the bookmark is
/// on the copy, the newest event's evidence starts with it, and the release
/// adopt found is hidden; that `--verify` then passes; and that a second
/// adopt has nothing to adopt.
fn assert_adopt_writes_the_line_again(
    lab: &Lab,
    home: &tempfile::TempDir,
    (old, new): (&str, &str),
) {
    let held = commit_at(lab, RELEASE);
    let verified = members(lab, home, ReleaseOutput::Text, &["--verify"]);
    show(lab, &[RELEASE], &verified);
    assert_eq!(
        false_line_rows(&stdout(&verified)),
        [false_line_row(&held, old), adopt_row(&held)],
        "{}",
        text(&verified)
    );
    assert_eq!(verified.status.code(), Some(1), "{}", text(&verified));
    let repo = knives::jj::Repo::open(&lab.work).expect("open the work checkout");
    let message = repo
        .description_of(held.as_str())
        .expect("read the message");

    // When
    let adopted = knives_release(lab, home, &["adopt", RELEASE]);
    show(lab, &[RELEASE], &adopted);

    // Then
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    let written = commit_at(lab, RELEASE);
    assert_ne!(written, held, "{}", text(&adopted));
    let repo = knives::jj::Repo::open(&lab.work).expect("open the work checkout");
    let rewritten = repo
        .description_of(written.as_str())
        .expect("read the message");
    assert_eq!(rewritten, message.replacen(old, new, 1));
    let named: Vec<&str> = rewritten
        .lines()
        .filter_map(|line| line.strip_prefix("parent "))
        .filter_map(|line| line.split(' ').next())
        .collect();
    let parents = repo.parent_commits(written.as_str()).expect("read parents");
    assert_eq!(
        named,
        parents.iter().map(CommitId::as_str).collect::<Vec<_>>()
    );
    assert!(
        repo.is_metadata_rewrite(held.as_str(), written.as_str())
            .expect("compare the commits"),
        "the copy must hold the release's change, parents and tree"
    );
    assert!(
        !is_visible(lab, &held),
        "the release adopt found is visible"
    );
    let out = stdout(&adopted);
    assert!(
        out.contains(&format!(
            "demo: adopted {} as the newest write of {RELEASE}, replacing ",
            written.short()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "  parent lines of {} written again from its parents as {} (same change, parents \
             and tree):\n    dropped `{old}`\n    added `{new}`\n  baseline: ",
            held.short(),
            written.short()
        )),
        "{out}"
    );
    assert_eq!(
        newest_event(home).evidence.first().map(String::as_str),
        Some(written.as_str())
    );

    // And: `--verify` passes the copy.
    let verified = members(lab, home, ReleaseOutput::Text, &["--verify"]);
    show(lab, &[RELEASE], &verified);
    assert_eq!(
        false_line_rows(&stdout(&verified)),
        Vec::<&str>::new(),
        "{}",
        text(&verified)
    );
    assert_eq!(verified.status.code(), Some(0), "{}", text(&verified));

    // And: a second adopt has nothing to adopt.
    let again = knives_release(lab, home, &["adopt", RELEASE]);
    show(lab, &[RELEASE], &again);
    assert_eq!(again.status.code(), Some(0), "{}", text(&again));
    assert!(
        stdout(&again).contains(&format!(
            "demo: {RELEASE} is at {0}, the recorded edit {0}; nothing to adopt\n",
            written.short()
        )),
        "{}",
        text(&again)
    );
}

#[test]
fn adopt_writes_the_line_of_a_member_squashed_into_after_an_include() {
    // Given: a635833c's shape: gamma, included, then squashed into, so the
    // release jj wrote again names gamma's old commit.
    let (lab, home, _write, old_gamma) = squash_into_an_included_member();
    let new_gamma = commit_at(&lab, "feat/gamma");

    // When/Then: adopt writes gamma's line with its new commit.
    assert_adopt_writes_the_line_again(
        &lab,
        &home,
        (
            &format!("parent {} from feat/gamma", old_gamma.as_str()),
            &format!("parent {} from feat/gamma", new_gamma.as_str()),
        ),
    );
}

#[test]
fn adopt_writes_the_line_of_a_member_rewritten_in_place() {
    // Given: the cut, then alpha rewritten in place, so the release jj wrote
    // again names alpha's old commit.
    let (lab, home) = two_branch_cut();
    let old_alpha = rewrite_alpha_in_place(&lab);
    let new_alpha = commit_at(&lab, "feat/alpha");

    // When/Then: adopt writes alpha's line with its new commit.
    assert_adopt_writes_the_line_again(
        &lab,
        &home,
        (
            &format!("parent {} from feat/alpha", old_alpha.as_str()),
            &format!("parent {} from feat/alpha", new_alpha.as_str()),
        ),
    );
}

#[test]
fn adopt_records_a_published_release_as_it_is_and_names_its_false_line_once() {
    // Given: a635833c's shape, pushed to the publish remote by hand.
    let (lab, home, write, old_gamma) = squash_into_an_included_member();
    lab.push_branch(RELEASE);
    lab.fetch_work();
    let held = commit_at(&lab, RELEASE);
    assert_eq!(
        commit_at(&lab, &format!("{RELEASE}@origin")),
        held,
        "fixture: publish"
    );
    let old = format!("parent {} from feat/gamma", old_gamma.as_str());
    let include = newest_event(&home);

    // When
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);
    show(&lab, &[RELEASE], &adopted);

    // Then: it exits 0, the release where it was, its false line named on
    // stderr once, and no line written.
    assert_eq!(adopted.status.code(), Some(0), "{}", text(&adopted));
    assert_eq!(commit_at(&lab, RELEASE), held, "{}", text(&adopted));
    let stderr = String::from_utf8_lossy(&adopted.stderr);
    let named: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains(" holds `parent "))
        .collect();
    assert_eq!(
        named,
        [format!(
            "demo: the message of {} holds `{old}`, which names none of its parents as `parent \
             <full commit id> from <source>`; {RELEASE} is published, so its parent lines are not \
             written again",
            held.short()
        )],
        "{}",
        text(&adopted)
    );
    assert!(
        !stdout(&adopted).contains("parent lines of"),
        "{}",
        text(&adopted)
    );

    // And: the event records the release, its text, evidence, parents and
    // fix files those an adopt of it writes with no false line:
    // `edit_event_text`'s text, the release then each parent, the include's
    // recorded parents, and no file fixed by hand.
    let change = knives::jj::Repo::open(&lab.work)
        .expect("open the work checkout")
        .change_id_of(held.as_str())
        .expect("read the change");
    let members = ["feat/alpha", "feat/beta", "feat/gamma"].map(|branch| commit_at(&lab, branch));
    let event = newest_event(&home);
    assert_eq!(
        event.evidence,
        std::iter::once(&held)
            .chain(&members)
            .map(|commit| commit.as_str().to_owned())
            .collect::<Vec<_>>()
    );
    assert_eq!(event.parents, include.parents);
    assert!(event.fix_files.is_empty(), "{event:?}");
    let parents: Vec<String> = ["feat/alpha", "feat/beta", "feat/gamma"]
        .iter()
        .zip(&members)
        .map(|(branch, commit)| format!("{branch}@{}", commit.short()))
        .collect();
    let (at, change, write) = (held.short(), change.short(), write.short());
    let parents = parents.join(", ");
    assert_eq!(
        event.text,
        format!(
            "edited {RELEASE} as {at} (change {change}) with 3 parent(s): adopted: replaces the \
             recorded edit {write}; measured against the recorded edit {write} rebuilt on its 3 \
             member parent(s); parents: {parents}"
        )
    );
}

/// An id no commit of a lab has, in full and lower case.
const NO_COMMIT: &str = "1111111111111111111111111111111111111111";

/// Alpha and beta, writing `alpha` and `beta` (a file and its content)
/// each, with no release cut, and [`RELEASE`] composed by hand as a merge
/// of the trunk, alpha and beta, its message what `message` gives for the
/// lab, as a person or a script composes one; the working copy is moved off
/// it. Returns the lab, its home and the merge.
fn composed_by_hand(
    (alpha, beta): ((&str, &str), (&str, &str)),
    message: impl FnOnce(&Lab) -> String,
) -> (Lab, tempfile::TempDir, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", alpha.0, alpha.1);
    lab.branch("feat/beta", beta.0, beta.1);
    let (home, _consumer) = release_test_home(&lab);
    let message = message(&lab);
    lab.jj_work([
        "new",
        "-r",
        "main@origin",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        message.as_str(),
    ]);
    // The working copy is a workspace's symbol, which only jj's command line
    // resolves.
    let merge = CommitId::new(lab.revision(&lab.work, "@", "commit_id").trim());
    lab.jj_work(["new", "-r", "main@origin"]);
    assert!(is_visible(&lab, &merge), "fixture: the merge stays");
    (lab, home, merge)
}

/// `text` with each id of `lab`'s trunk, members and `merge` (the merge
/// recorded, and its change) replaced by a name, so two labs' event texts
/// compare.
fn without_ids(lab: &Lab, merge: &CommitId, text: &str) -> String {
    let repo = knives::jj::Repo::open(&lab.work).expect("open the work checkout");
    let change = repo
        .change_id_of(merge.as_str())
        .expect("read the change")
        .short()
        .to_owned();
    let mut ids: Vec<(String, &str)> = vec![(change, "<change>")];
    for (revision, name) in [
        ("main@origin", "<trunk>"),
        ("feat/alpha", "<alpha>"),
        ("feat/beta", "<beta>"),
    ] {
        let commit = commit_at(lab, revision);
        ids.push((commit.as_str().to_owned(), name));
        ids.push((commit.short().to_owned(), name));
    }
    ids.push((merge.as_str().to_owned(), "<merge>"));
    ids.push((merge.short().to_owned(), "<merge>"));
    ids.into_iter()
        .fold(text.to_owned(), |text, (id, name)| text.replace(&id, name))
}

/// Each stderr line of `output` that names a false parent line.
fn false_lines_named(output: &std::process::Output) -> Vec<String> {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| line.contains(" holds `parent "))
        .map(ToOwned::to_owned)
        .collect()
}

#[test]
fn cut_at_records_a_hand_composed_release_as_it_is_and_names_its_false_line_on_stderr() {
    // Given: in a series with no earlier release, a release composed by hand
    // whose message's one parent line names no parent (k3, case 3); and
    // (control) one whose block names alpha and beta but not the trunk.
    let files = (("alpha.txt", "alpha\n"), ("beta.txt", "beta\n"));
    let false_line = format!("parent {NO_COMMIT} from feat/gone");
    let (lab, home, merge) =
        composed_by_hand(files, |_| format!("release: {RELEASE}\n\n{false_line}"));
    let (control_lab, control_home, control_merge) = composed_by_hand(files, |lab| {
        format!(
            "release: {RELEASE}\n\nparent {} from feat/alpha\nparent {} from feat/beta",
            commit_at(lab, "feat/alpha").as_str(),
            commit_at(lab, "feat/beta").as_str()
        )
    });

    // When: each is recorded with `cut NAME --at`.
    let recorded = knives_release(&lab, &home, &["cut", RELEASE, "--at", merge.as_str()]);
    let control = knives_release(
        &control_lab,
        &control_home,
        &["cut", RELEASE, "--at", control_merge.as_str()],
    );
    show(&lab, &[merge.as_str()], &recorded);

    // Then: the false line is named on stderr once; the release is recorded
    // as it is, exit 0, no commit made, the bookmark on the merge, the event
    // the control's but for the ids; the control names no line.
    assert_eq!(recorded.status.code(), Some(0), "{}", text(&recorded));
    assert_eq!(
        false_lines_named(&recorded),
        [format!(
            "demo: the message of {} holds `{false_line}`, which names none of its parents as \
             `parent <full commit id> from <source>`; the cut records the commit as it is and \
             writes none",
            merge.short()
        )],
        "{}",
        text(&recorded)
    );
    assert_eq!(control.status.code(), Some(0), "{}", text(&control));
    assert_eq!(
        false_lines_named(&control),
        Vec::<String>::new(),
        "{}",
        text(&control)
    );
    assert_eq!(commit_at(&lab, RELEASE), merge, "{}", text(&recorded));
    let (event, control_event) = (newest_event(&home), newest_event(&control_home));
    assert_eq!(
        event.evidence.first(),
        Some(&merge.as_str().to_owned()),
        "{event:?}"
    );
    assert_eq!(
        without_ids(&lab, &merge, &event.text),
        without_ids(&control_lab, &control_merge, &control_event.text)
    );
    assert_eq!(event.parents.len(), control_event.parents.len());
}

#[test]
fn cut_at_of_a_commit_a_gate_refuses_names_no_false_line() {
    // Given: a release composed by hand whose members write one file each
    // their own way, left conflicted, and whose one parent line names no
    // parent.
    let false_line = format!("parent {NO_COMMIT} from feat/gone");
    let (lab, home, merge) = composed_by_hand(
        (("shared.txt", "alpha\n"), ("shared.txt", "beta\n")),
        |_| format!("release: {RELEASE}\n\n{false_line}"),
    );

    // When: it is recorded.
    let refused = knives_release(&lab, &home, &["cut", RELEASE, "--at", merge.as_str()]);

    // Then: it is refused for its conflict, as before, and its block is
    // never read.
    assert_eq!(refused.status.code(), Some(3), "{}", text(&refused));
    assert!(
        stdout(&refused).contains(&format!(
            "demo: {RELEASE} at {} still has 1 conflicted file(s)",
            merge.short()
        )),
        "{}",
        text(&refused)
    );
    assert_eq!(
        false_lines_named(&refused),
        Vec::<String>::new(),
        "{}",
        text(&refused)
    );
}

#[test]
fn cut_at_of_a_commit_the_audit_refuses_names_no_false_line() {
    // Given: a release composed by hand whose one parent line names no
    // parent, then edited to drop alpha's file, so it lacks alpha's line.
    let false_line = format!("parent {NO_COMMIT} from feat/gone");
    let (lab, home, merge) =
        composed_by_hand((("alpha.txt", "alpha\n"), ("beta.txt", "beta\n")), |_| {
            format!("release: {RELEASE}\n\n{false_line}")
        });
    lab.jj_work(["edit", merge.as_str()]);
    std::fs::remove_file(lab.work.join("alpha.txt")).expect("drop alpha's file");
    lab.jj_work(["new", "-r", "main@origin"]);
    let merge = CommitId::new(lab.revision(&lab.work, "merges()", "commit_id").trim());

    // When: it is recorded.
    let refused = knives_release(&lab, &home, &["cut", RELEASE, "--at", merge.as_str()]);

    // Then: the audit refuses it, as before, and its block is never read.
    assert_eq!(refused.status.code(), Some(3), "{}", text(&refused));
    assert!(
        stdout(&refused).contains("feat/alpha"),
        "the refusal names alpha: {}",
        text(&refused)
    );
    assert_eq!(
        false_lines_named(&refused),
        Vec::<String>::new(),
        "{}",
        text(&refused)
    );
}
