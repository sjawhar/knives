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
    Lab, ReleaseOutput, adopt, commit_at, home_after_first_cut, knives_release, release_command,
    release_test_home, stdout, text,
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
