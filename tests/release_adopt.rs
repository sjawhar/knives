//! `knives release adopt`: a release finished by hand recorded as its newest
//! knives write.
//!
//! A hand resolution of a conflict, a renumbered release log or a repair on the
//! release commit is adopted as one edit event. Audit then reads the release as
//! knives' own: no drift, no anonymous head. The event's parent records keep
//! Git's actual order and the replaced write's branch labels, with each earlier
//! write a fast-forward push added labelled a carrier. Refused: a plan with
//! problems, another series' name, an upstream trunk that does not resolve, a
//! divergent or absent release, a name with no recorded write, members that
//! match no recorded write (a child of the release included), conflicts, a
//! working copy on the commit, a hand edit of a published release the publish
//! remote does not hold, and a change beyond the conflicts with no reason. The
//! newest write itself is nothing to adopt. That write re-signed or
//! metaedited while it is unpublished, or an older one, is recorded as the
//! newest (`tests/release_resign.rs` has the rest of the re-signed case). The
//! resolution is measured against the replaced write rebuilt on its members
//! (D7), so a member rewritten in place is no change beyond the conflicts. A
//! member's lost lines are counted against the baseline (D8): exit 1 for any
//! line lost from a plain file the baseline left without a conflict, or
//! every line lost from a conflicted file or a release log.
//!
//! A parent block that is not true of the commit's parents is written again
//! where the commit is unpublished, on a copy of it with its tree, conflicts
//! included, its parents and its change, which is recorded: false lines
//! dropped, a line from each missing parent's source added (a branch, a
//! carrier's label, the trunk, its own id), every other line and paragraph
//! kept; the newest write itself is adopted that way too, and then a second
//! adopt has nothing to adopt. Refused, writing nothing: a working copy on a
//! descendant of the commit. Where the commit is published (the publish
//! remote holds it, alone too, or a tag is on it, a fixed release's too) or
//! jj's default rule holds it immutable, it is recorded as it is, or is
//! nothing to adopt, and each false line is named on stderr.
//! `tests/release_parent_lines.rs` has the shapes of a member squashed into
//! or rewritten in place.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::ids::CommitId;
use knives::ledger::{Entry, Kind};
use lab::{
    Lab, ReleaseOutput, commit_at, conflicts_of, extend_branch, false_lines_named,
    file_at_revision, home_after_first_cut, kept_false_line, knives_release, operation_ids,
    release_command, release_parents, release_test_home, rewrite_alpha_in_place,
    written_again_rows,
};

const RELEASE: &str = "release/2026-08-04";

const BASE_LOG: &str = include_str!("fixtures/changelog_union/ygo/base/CHANGELOG.md");
const BASE_NOTES: &str = include_str!("fixtures/changelog_union/ygo/base/RELEASE_NOTES.md");
const SAMI11_LOG: &str = include_str!("fixtures/changelog_union/ygo/sami11/CHANGELOG.md");
const SAMI11_NOTES: &str = include_str!("fixtures/changelog_union/ygo/sami11/RELEASE_NOTES.md");
const SPLIT_LOG: &str = include_str!("fixtures/changelog_union/ygo/split-from-store/CHANGELOG.md");
const SPLIT_NOTES: &str =
    include_str!("fixtures/changelog_union/ygo/split-from-store/RELEASE_NOTES.md");
const CLIENT_LOG: &str = include_str!("fixtures/changelog_union/ygo/client-count/CHANGELOG.md");
const CLIENT_NOTES: &str =
    include_str!("fixtures/changelog_union/ygo/client-count/RELEASE_NOTES.md");
const SPLIT_ONE_PATH_LOG: &str =
    include_str!("fixtures/changelog_union/ygo/split-one-path/CHANGELOG.md");
const SPLIT_ONE_PATH_NOTES: &str =
    include_str!("fixtures/changelog_union/ygo/split-one-path/RELEASE_NOTES.md");

const SPLIT: &str = "rel/split-from-store";
const SAMI11: &str = "sami11";
const CLIENT: &str = "rel/client-count";

/// `knives release adopt <args>` from the work checkout, whatever its exit.
fn adopt(lab: &Lab, home: &tempfile::TempDir, args: &[&str]) -> std::process::Output {
    let mut command = vec!["adopt"];
    command.extend_from_slice(args);
    knives_release(lab, home, &command)
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Both streams, for an assertion's message.
fn text(output: &std::process::Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Run a release verb that must succeed; its stdout.
fn release_ok(lab: &Lab, home: &tempfile::TempDir, args: &[&str]) -> String {
    let output = knives_release(lab, home, args);
    assert!(
        output.status.success(),
        "{args:?} failed: {}",
        text(&output)
    );
    stdout(&output)
}

/// The fork's ledger entries.
fn ledger_entries(home: &tempfile::TempDir) -> Vec<Entry> {
    knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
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

/// Assert that `written`, the release in the checkout at `checkout` after an
/// adopt, is a copy of `held`, the commit the adopt found, with its change,
/// parents and tree, whose parent block is true of its parents, and that
/// `held` is hidden.
fn assert_written_again(checkout: &std::path::Path, (held, written): (&CommitId, &CommitId)) {
    let repo = knives::jj::Repo::open(checkout).expect("open the checkout");
    assert_ne!(written, held, "adopt wrote no copy");
    assert!(
        repo.is_metadata_rewrite(held.as_str(), written.as_str())
            .expect("compare the commits"),
        "{written} is not {held} with another message"
    );
    let message = repo
        .description_of(written.as_str())
        .expect("read the message");
    let parents = repo
        .parent_commits(written.as_str())
        .expect("read the parents");
    assert!(
        knives::commands::release::read_parent_block(&message, &parents).is_true(),
        "{message}"
    );
    assert!(
        !repo.is_visible(held).expect("read visibility"),
        "{held} is still visible"
    );
}

/// The message of `revision` in the work checkout.
fn message_of(lab: &Lab, revision: &str) -> String {
    knives::jj::Repo::open(&lab.work)
        .expect("open the work checkout")
        .description_of(revision)
        .expect("read the message")
}

/// The stderr line adopt writes for `line`, a false line of `commit`'s
/// parent block, where the release `name` is published.
fn published_false_line(name: &str, commit: &CommitId, line: &str) -> String {
    kept_false_line(commit, line, &format!("{name} is published"))
}

/// The stderr line adopt writes for `line`, a false line of `commit`'s
/// parent block, where [`pin_by_a_tagged_child`] makes jj hold the release
/// immutable.
fn pinned_false_line(commit: &CommitId, line: &str) -> String {
    kept_false_line(
        commit,
        line,
        &format!(
            "jj's default rule holds {RELEASE} at {} immutable, pinned by tag keep/pinned",
            commit.short()
        ),
    )
}

/// Make jj hold the release immutable: a child of it with the tag
/// `keep/pinned` on it, then the working copy moved off both.
fn pin_by_a_tagged_child(lab: &Lab) {
    lab.jj_work(["new", RELEASE, "-m", "pinned"]);
    lab.jj_work(["tag", "set", "keep/pinned", "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
}

/// `knives --json audit demo --no-github`, parsed. The release homes name an
/// unreachable origin so consumer pins match it; the audit reads live remote
/// refs, so it runs against the lab's own origin, with the same ledger. The
/// registry is put back afterwards, so the release verbs that follow plan as
/// they did before.
fn audit_report(lab: &Lab, home: &tempfile::TempDir) -> serde_json::Value {
    let registry = home.path().join("repos.toml");
    let configured = std::fs::read_to_string(&registry).expect("read registry");
    std::fs::write(
        &registry,
        configured.replace(
            "origin = \"https://forge.invalid/acme/work.git\"",
            &format!("origin = \"{}\"", lab.temp_origin().display()),
        ),
    )
    .expect("point the registry at the lab's origin");
    let output = lab::knives(lab, home, &["--json", "audit", "demo", "--no-github"]);
    std::fs::write(&registry, configured).expect("restore the registry");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("audit emits JSON ({error}): {}", text(&output)));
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

/// Edit the release in place, as a person resolving it does: `jj edit`, the
/// files written, `jj new`. The commit keeps the release's change id.
fn finish_in_place(lab: &Lab, files: &[(&str, &str)]) {
    lab.jj_work(["edit", RELEASE]);
    for (file, content) in files {
        std::fs::write(lab.work.join(file), content).expect("write the resolution");
    }
    lab.jj_work(["new"]);
}

/// Alpha and beta, each writing `shared.txt` its own way, cut as the release:
/// the cut leaves `shared.txt` conflicted.
fn conflicted_cut() -> (Lab, tempfile::TempDir) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "shared.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(
        stdout(&cut).contains(&format!("cut {RELEASE} as")),
        "the first cut was refused: {}",
        text(&cut)
    );
    assert_eq!(
        knives::jj::conflicted_files(&lab.work, RELEASE).expect("list conflicts"),
        ["shared.txt"]
    );
    (lab, home)
}

/// Alpha and beta on files of their own, cut as the release.
fn two_branch_cut() -> (Lab, tempfile::TempDir, std::path::PathBuf) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, consumer) = home_after_first_cut(&lab);
    (lab, home, consumer)
}

#[test]
fn a_shared_file_conflict_resolved_by_hand_is_adopted_and_audits_clean() {
    // Given: a cut that left shared.txt conflicted, resolved by hand on the
    // release commit, which audit reads as drift from the cut.
    let (lab, home) = conflicted_cut();
    let cut = commit_at(&lab, RELEASE);
    finish_in_place(&lab, &[("shared.txt", "alpha\nbeta\n")]);
    let resolved = commit_at(&lab, RELEASE);
    let before = audit_report(&lab, &home);
    assert_eq!(findings(&before, "release-drift").len(), 1, "{before}");

    // When: the release is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: it is recorded against the cut, naming the file resolved by hand
    // and each member's added line as held.
    let out = stdout(&output);
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        out.contains(&format!(
            "demo: adopted {} as the newest write of {RELEASE}, replacing the recorded cut {}\n  \
             baseline: the recorded cut {}\n  1 file(s) resolved by hand:\n    shared.txt\n",
            resolved.short(),
            cut.short(),
            cut.short()
        )),
        "{out}"
    );
    for member in ["feat/alpha", "feat/beta"] {
        assert!(
            out.contains(&format!(
                "  {member}: 0 of 1 added line(s) of shared.txt absent from the resolution\n"
            )),
            "{out}"
        );
    }
    let event = newest_event(&home, RELEASE);
    let change = knives::jj::Repo::open(&lab.work)
        .expect("open")
        .change_id_of(resolved.as_str())
        .expect("change id");
    assert!(
        event.text.starts_with(&format!(
            "edited {RELEASE} as {} (change {}) with 2 parent(s): adopted: replaces the recorded \
             cut {}; measured against the recorded cut {}; resolved by hand: shared.txt",
            resolved.short(),
            change.short(),
            cut.short(),
            cut.short()
        )),
        "{}",
        event.text
    );
    let mut evidence = vec![resolved.as_str().to_owned()];
    evidence.extend(
        release_parents(&lab, RELEASE)
            .iter()
            .map(|parent| parent.as_str().to_owned()),
    );
    assert_eq!(event.evidence, evidence);

    // And: the audit reads the release as knives' own.
    let report = audit_report(&lab, &home);
    assert!(findings(&report, "release-drift").is_empty(), "{report}");
    assert!(findings(&report, "orphan-commit").is_empty(), "{report}");
}

#[test]
fn a_resolution_that_drops_every_line_a_member_added_is_recorded_with_findings() {
    // Given: shared.txt resolved to alpha's side, so beta's file is back at
    // the base: none of the lines beta added is held.
    let (lab, home) = conflicted_cut();
    finish_in_place(&lab, &[("shared.txt", "alpha\n")]);
    let resolved = commit_at(&lab, RELEASE);

    // When: the release is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: it is recorded, and beta's count is printed, flagged, and makes
    // the exit findings; alpha's lines are all held.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert!(
        out.contains(
            "  !! feat/beta: 1 of 1 added line(s) of shared.txt absent from the resolution: \
             every line it added is gone\n"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "  feat/alpha: 0 of 1 added line(s) of shared.txt absent from the resolution\n"
        ),
        "{out}"
    );
    let event = newest_event(&home, RELEASE);
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(resolved.as_str())
    );
    assert!(
        event.text.contains(
            "added lines absent: feat/alpha 0 of 1 in shared.txt, feat/beta 1 of 1 in shared.txt"
        ),
        "{}",
        event.text
    );
}

#[test]
fn adopting_the_recorded_write_itself_writes_nothing() {
    // Given: a release at the cut knives recorded.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, RELEASE);
    let before = ledger_entries(&home);

    // When: it is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: there is nothing to adopt, and the ledger is unchanged.
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        stdout(&output).contains(&format!(
            "demo: {RELEASE} is at {}, the recorded cut {}; nothing to adopt",
            cut.short(),
            cut.short()
        )),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);

    // And when: the release is re-signed: a new commit id, the same change,
    // parents and tree.
    lab.jj_work([
        "metaedit",
        "--force-rewrite",
        "--ignore-immutable",
        "-r",
        RELEASE,
    ]);
    let rewritten = commit_at(&lab, RELEASE);
    assert_ne!(rewritten, cut, "the metaedit made no new commit");
    let output = adopt(&lab, &home, &[]);

    // Then: the cut is unpublished, so the re-signed commit is recorded as
    // the newest write, in one event that names it and holds no file as a
    // fix by hand.
    let out = stdout(&output);
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        out.contains(&format!(
            "demo: adopted {0} as the newest write of {RELEASE}, replacing the recorded cut {1}\n  \
             {0} is {1} re-signed or metaedited (same change, parents and tree): no content \
             changed\n  baseline: the recorded cut {1}\n  no file resolved by hand\n",
            rewritten.short(),
            cut.short()
        )),
        "{out}"
    );
    let after = ledger_entries(&home);
    assert_eq!(after.len(), before.len() + 1, "{after:?}");
    let event = newest_event(&home, RELEASE);
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(rewritten.as_str()),
        "{event:?}"
    );
    assert!(
        event.text.contains(&format!(
            " parent(s): adopted: replaces the recorded cut {0}; measured against the recorded \
             cut {0}; parents: ",
            cut.short()
        )),
        "{event:?}"
    );
    assert!(event.fix_files.is_empty(), "{event:?}");
    assert!(
        !event.text.contains("resolved by hand:") && !event.text.contains("changed beyond"),
        "{event:?}"
    );
}

#[test]
fn adopt_refuses_when_the_plan_has_problems() {
    // Given: a hand-repaired release, and a consumer path that is not there.
    let (lab, home, consumer) = two_branch_cut();
    finish_in_place(&lab, &[("alpha.txt", "alpha, repaired\n")]);
    std::fs::write(
        home.path().join("local-consumer"),
        consumer
            .with_file_name("consumer-that-was-never-cloned")
            .display()
            .to_string(),
    )
    .expect("point the release helpers at a missing consumer");
    let before = ledger_entries(&home);

    // When: it is adopted with a reason.
    let output = adopt(&lab, &home, &["--why", "a repair"]);

    // Then: refused before anything else, and nothing is recorded.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains("demo: adopt not applied; the plan could not answer:"),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopting_another_series_release_is_a_usage_error_naming_that_series() {
    // Given: a fork with a series `old` on its own base beside the default
    // series.
    let lab = Lab::new();
    lab.upstream_branch("old", "old.txt", "old base\n");
    lab.advance_upstream("new base\n");
    let (home, _consumer) = release_test_home(&lab);
    let registry = home.path().join("repos.toml");
    let mut config = std::fs::read_to_string(&registry).expect("read registry");
    config.push_str("\n[repos.demo.series.old]\nbase = \"old\"\n");
    std::fs::write(&registry, config).expect("write registry");

    // When: the default series is asked to adopt series old's cut.
    let output = adopt(&lab, &home, &["release/old/2026-08-04"]);

    // Then: a usage error that names the series owning the name.
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(
            "demo: release/old/2026-08-04 is a release of the series old (base old@upstream), \
             not of the default series (base main@upstream); adopt it with --series old"
        ),
        "{}",
        text(&output)
    );
}

#[test]
fn adopt_refuses_a_divergent_release() {
    // Given: the release rewritten in two clones, so its local bookmark has
    // two targets after a fetch.
    let (lab, home, _consumer) = two_branch_cut();
    lab.rewrite_in_both_clones(RELEASE);
    let before = ledger_entries(&home);

    // When: it is adopted.
    let output = adopt(&lab, &home, &[RELEASE]);

    // Then: refused: there is no one commit to adopt.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains(&format!(
            "demo: {RELEASE} is divergent (2 targets), so there is no one commit to adopt; \
             resolve its divergence first"
        )),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopt_refuses_a_name_with_no_bookmark_here_or_on_the_publish_remote() {
    // Given: a cut never pushed, whose local bookmark is gone.
    let (lab, home, _consumer) = two_branch_cut();
    lab.jj_work(["bookmark", "forget", RELEASE]);
    let before = ledger_entries(&home);

    // When: it is adopted by name.
    let output = adopt(&lab, &home, &[RELEASE]);

    // Then: refused: nothing holds the name, even after a fetch.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains(&format!(
            "demo: {RELEASE} has no local bookmark, and origin holds no {RELEASE} after a \
             fetch; there is no commit to adopt"
        )),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopt_refuses_a_release_with_no_recorded_write() {
    // Given: a release merged by hand, which no cut or edit recorded.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus(RELEASE, "feat/alpha", "feat/beta");
    let (home, _consumer) = release_test_home(&lab);
    let before = ledger_entries(&home);

    // When: it is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: refused: there is no write for it to replace, and the refusal
    // names the command that records a release cut outside knives.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains(&format!(
            "demo: the ledger records no cut or edit of {RELEASE}, so there is no write for {} \
             to replace; cut the release first, or, for a release cut outside knives, \
             `knives release cut <name> --at <commit>`",
            commit_at(&lab, RELEASE).short()
        )),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopt_refuses_an_extra_parent_as_a_membership_change_and_names_the_knives_verbs() {
    // Given: the cut given one more parent by hand, a branch no write of the
    // name ever had: its members match no recorded write (T5 (s)).
    let (lab, home, _consumer) = two_branch_cut();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let gamma = commit_at(&lab, "feat/gamma");
    lab.jj_work([
        "rebase",
        "-r",
        RELEASE,
        "-d",
        "parents(release/2026-08-04) | feat/gamma",
    ]);
    assert!(release_parents(&lab, RELEASE).contains(&gamma));
    let before = ledger_entries(&home);

    // When: it is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: refused as a membership change made outside knives, which
    // belongs in the verbs that record a composition, and nothing is
    // recorded.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        out.contains(&format!(
            "demo: {RELEASE}'s members differ from every recorded write; make the change with \
             `knives release include`, `drop` or `advance` (a member added by hand: drop it, then \
             include it); that write records the new composition, marked unchecked\n"
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopt_refuses_a_resolution_made_as_a_child_of_the_release() {
    // Given: the conflict resolved in a new commit on top of the cut, the
    // release name moved onto it: its only parent is an earlier write of the
    // release, so its members match no recorded write (T5 (s)).
    let (lab, home) = conflicted_cut();
    let cut = commit_at(&lab, RELEASE);
    lab.jj_work(["new", RELEASE, "-m", "resolve shared.txt"]);
    std::fs::write(lab.work.join("shared.txt"), "alpha\nbeta\n").expect("resolve");
    lab.jj_work(["bookmark", "set", RELEASE, "-r", "@"]);
    lab.jj_work(["new"]);
    let child = commit_at(&lab, RELEASE);
    let before = ledger_entries(&home);

    // When: it is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: refused, saying to squash the resolution into the release commit
    // and adopt that.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        out.contains(&format!(
            "demo: every parent of {RELEASE} is an earlier write: squash the resolution into the \
             release commit (`jj squash --from {} --into {} --use-destination-message`), then \
             adopt\n",
            child.short(),
            cut.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopt_refuses_a_release_that_still_has_conflicts_and_names_them() {
    // Given: the conflicted cut changed by hand elsewhere, shared.txt still
    // conflicted.
    let (lab, home) = conflicted_cut();
    finish_in_place(&lab, &[("notes.txt", "unrelated\n")]);
    let before = ledger_entries(&home);

    // When: it is adopted.
    let output = adopt(&lab, &home, &["--why", "a note"]);

    // Then: refused, naming the conflicted file.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains(
            "still has 1 conflicted file(s), so it is not resolved yet; resolve them, then \
             adopt:\n    shared.txt\n"
        ),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopt_refuses_a_conflicted_file_whose_path_has_a_space_naming_it_whole() {
    // Given: a cut that left `shared file.txt` conflicted, changed by hand
    // elsewhere.
    let lab = Lab::new();
    lab.branch("feat/alpha", "shared file.txt", "alpha\n");
    lab.branch("feat/beta", "shared file.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(
        stdout(&cut).contains(&format!("cut {RELEASE} as")),
        "the first cut was refused: {}",
        text(&cut)
    );
    finish_in_place(&lab, &[("notes.txt", "unrelated\n")]);
    let before = ledger_entries(&home);

    // When: it is adopted.
    let output = adopt(&lab, &home, &["--why", "a note"]);

    // Then: refused, naming the conflicted file by its whole path.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains(
            "still has 1 conflicted file(s), so it is not resolved yet; resolve them, then \
             adopt:\n    shared file.txt\n"
        ),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopt_refuses_a_release_a_working_copy_has_checked_out() {
    // Given: the conflict resolved in the working copy, which is still the
    // release commit.
    let (lab, home) = conflicted_cut();
    lab.jj_work(["edit", RELEASE]);
    std::fs::write(lab.work.join("shared.txt"), "alpha\nbeta\n").expect("resolve");
    lab.jj_work(["status"]);
    let before = ledger_entries(&home);

    // When: it is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: refused, saying to run `jj new 'trunk()'` there first.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains(&format!(
            "demo: {RELEASE} at {} is the working copy of workspace default; run `jj new \
             'trunk()'` there first",
            commit_at(&lab, RELEASE).short()
        )),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopt_after_the_checked_out_refusals_jj_new_writes_the_parent_lines_again() {
    // Given: the cut, alpha rewritten in place, so the release's block is
    // false; then the release checked out in the work checkout.
    let (lab, home, _consumer) = two_branch_cut();
    let old_alpha = rewrite_alpha_in_place(&lab);
    let held = commit_at(&lab, RELEASE);
    lab.jj_work(["edit", RELEASE]);
    let before = ledger_entries(&home);

    // When: it is adopted.
    let refused = adopt(&lab, &home, &[]);

    // Then: refused, saying to run `jj new 'trunk()'` there first, and
    // nothing is written.
    assert_eq!(refused.status.code(), Some(3), "{}", text(&refused));
    assert!(
        stdout(&refused).contains(&format!(
            "demo: {RELEASE} at {} is the working copy of workspace default; run `jj new \
             'trunk()'` there first",
            held.short()
        )),
        "{}",
        text(&refused)
    );
    assert_eq!(commit_at(&lab, RELEASE), held);
    assert_eq!(ledger_entries(&home), before);

    // When: that command is run in the work checkout, and the release
    // adopted again.
    lab.jj_work(["new", "trunk()"]);
    let output = adopt(&lab, &home, &[]);

    // Then: a copy of it is recorded with its parent lines written again,
    // its block read true of its parents (`assert_written_again`), alpha's
    // new commit with its line, and the newest event names the copy.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let written = commit_at(&lab, RELEASE);
    assert_written_again(&lab.work, (&held, &written));
    let (old, new) = (
        format!("parent {} from feat/alpha", old_alpha.as_str()),
        format!(
            "parent {} from feat/alpha",
            commit_at(&lab, "feat/alpha").as_str()
        ),
    );
    let message = message_of(&lab, RELEASE);
    assert!(message.lines().any(|line| line == new), "{message:?}");
    assert!(
        stdout(&output).contains(&written_again_rows(
            (&held, &written),
            (&[&old], &[&new], &[])
        )),
        "{}",
        text(&output)
    );
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(written.as_str())
    );
}

#[test]
fn an_adopt_whose_held_commit_gains_a_bookmark_during_its_push_writes_nothing() {
    // Given: the cut, alpha rewritten in place, so the release's parent block
    // is false and adopt writes it again on a copy; and a hook that, before
    // the publish remote takes the copy's ref, makes a bookmark at the held
    // commit, as another writer of the fork would.
    let (lab, home, _consumer) = two_branch_cut();
    rewrite_alpha_in_place(&lab);
    lab.jj_work(["new", "trunk()"]);
    let held = commit_at(&lab, RELEASE);
    let before = ledger_entries(&home);
    let marker = lab.temp_path().join("hook-kept-the-held-commit");
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("bookmark create keep/held -r {held}"),
        ),
    );

    // When: it is adopted, and the copy's push succeeds after that bookmark
    // was made.
    let output = adopt(&lab, &home, &[]);

    // Then: neither the release nor the new bookmark moved, no event is
    // appended, the pushed copy is no visible commit, and the refusal names
    // the new bookmark.
    let out = text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert_eq!(commit_at(&lab, RELEASE), held, "{out}");
    assert_eq!(commit_at(&lab, "keep/held"), held, "{out}");
    assert_eq!(ledger_entries(&home), before, "{out}");
    let reference = lab::git_output(
        &lab.temp_origin(),
        ["for-each-ref", "--format=%(refname)", "refs/knives/adopts/"],
    );
    let written = CommitId::new(
        reference
            .strip_prefix("refs/knives/adopts/")
            .expect("the copy was published"),
    );
    assert_ne!(written, held);
    assert!(!lab::is_visible(&lab, &written), "{out}");
    for expected in [
        format!(
            "keep/held names {} now, where it named no commit before the push",
            held.short()
        ),
        "the fork changed while".to_owned(),
        "moved no bookmark and appended no event".to_owned(),
        "the same command can run again".to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }
}

#[test]
fn adopt_refuses_over_a_published_write_the_publish_remote_does_not_hold() {
    // Given: a pushed cut marked published by a `record: published` note,
    // then repaired by hand and not pushed.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, RELEASE);
    lab.push_branch(RELEASE);
    let noted = lab::knives(
        &lab,
        &home,
        &[
            "notch",
            RELEASE,
            "-m",
            "record: published as v1.0.0",
            "--evidence",
            cut.as_str(),
            "--repo",
            "demo",
        ],
    );
    assert!(noted.status.success(), "{}", text(&noted));
    finish_in_place(&lab, &[("alpha.txt", "alpha, repaired\n")]);
    let repaired = commit_at(&lab, RELEASE);
    let before = ledger_entries(&home);

    // When: it is adopted, with a reason for the repair.
    let output = adopt(&lab, &home, &["--why", "a repair"]);

    // Then: refused with the one published remedy: consumers were given the
    // cut, and origin still holds it; the repair is redone on a new dated
    // name, then abandoned, as nothing else rests on it.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains(&format!(
            "demo: {RELEASE} is published (a record: published note names {}), so a hand edit \
             cannot be recorded under it: move {RELEASE} back to its published commit \
             ({RELEASE}@origin, {}) (`jj bookmark set {RELEASE} -r {} --allow-backwards`), then \
             if the working copy is on {} or on an empty commit on it, `jj new 'trunk()'`, then \
             cut a new dated name, \
             then `jj restore --from {} --into <new name>`, then adopt the new name, then `jj \
             abandon {}`, then `jj bookmark forget {RELEASE}` (never `jj bookmark delete`, \
             which a push would carry to the remote)\n",
            cut.short(),
            cut.short(),
            cut.short(),
            repaired.short(),
            repaired.short(),
            repaired.short()
        )),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopt_refuses_a_change_beyond_the_conflicts_without_a_why() {
    // Given: a cut with no conflict, repaired by hand.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, RELEASE);
    finish_in_place(&lab, &[("alpha.txt", "alpha, repaired\n")]);
    let before = ledger_entries(&home);

    // When: it is adopted with no reason.
    let output = adopt(&lab, &home, &[]);

    // Then: refused, naming the file.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains(&format!(
            "changes 1 file(s) the recorded cut {} left without a conflict, which is a repair or \
             a renumber rather than a resolution; say why with --why, which the record keeps:\n    \
             alpha.txt\n",
            cut.short()
        )),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
}

#[test]
fn adopt_refuses_a_why_that_holds_no_reason_and_writes_nothing() {
    // Given: a cut with no conflict, a note added on it by hand: a change
    // beyond the conflicts, which needs a reason.
    let (lab, home, _consumer) = two_branch_cut();
    finish_in_place(&lab, &[("notes.txt", "by hand\n")]);
    let noted = commit_at(&lab, RELEASE);
    let parents = release_parents(&lab, RELEASE);
    let entries = ledger_entries(&home);
    let operations = operation_ids(&lab.work);

    for blank in ["", "   "] {
        // When: it is adopted with a why that is empty or only whitespace.
        let output = adopt(&lab, &home, &["--why", blank]);

        // Then: a usage error that names --why, and nothing is written: the
        // ledger, the release and the operation log are as they were.
        assert_eq!(
            output.status.code(),
            Some(2),
            "{blank:?}: {}",
            text(&output)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--why")
                && stderr.contains("a why must hold a reason, not be empty or only whitespace"),
            "{blank:?}: {stderr}"
        );
        assert_eq!(ledger_entries(&home), entries, "{blank:?}");
        assert_eq!(commit_at(&lab, RELEASE), noted, "{blank:?}");
        assert_eq!(release_parents(&lab, RELEASE), parents, "{blank:?}");
        assert_eq!(operation_ids(&lab.work), operations, "{blank:?}");
    }

    // When (control): the same command with a reason.
    let output = adopt(&lab, &home, &["--why", "a note"]);

    // Then: it is recorded, the reason kept beside the changed file.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert!(
        stdout(&output).contains(
            "  1 file(s) changed beyond the baseline's conflicts, because: a note\n    \
             notes.txt\n"
        ),
        "{}",
        text(&output)
    );
    let event = newest_event(&home, RELEASE);
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(noted.as_str())
    );
    assert!(
        event
            .text
            .contains("changed beyond the baseline's conflicts: notes.txt (why: a note)"),
        "{}",
        event.text
    );
}

#[test]
fn a_restore_beyond_the_conflicts_that_drops_a_members_line_is_recorded_with_findings() {
    // Given: a cut with no conflict, then alpha's file restored from the
    // trunk on the release by hand: a file the cut left without a conflict,
    // every line alpha added to it gone.
    let (lab, home, _consumer) = two_branch_cut();
    lab.jj_work([
        "restore",
        "--from",
        "main@origin",
        "--into",
        RELEASE,
        "alpha.txt",
    ]);
    let restored = commit_at(&lab, RELEASE);

    // When: it is adopted, with a reason for the change.
    let output = adopt(&lab, &home, &["--why", "a restore"]);

    // Then: it is recorded, and alpha's count in the file changed beyond the
    // conflicts is printed, flagged, and makes the exit findings.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert!(
        out.contains(
            "  1 file(s) changed beyond the baseline's conflicts, because: a restore\n    \
             alpha.txt\n"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "  !! feat/alpha: 1 of 1 added line(s) of alpha.txt absent from the resolution: \
             every line it added is gone\n"
        ),
        "{out}"
    );
    let event = newest_event(&home, RELEASE);
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(restored.as_str())
    );
    assert!(
        event
            .text
            .contains("added lines absent: feat/alpha 1 of 1 in alpha.txt"),
        "{}",
        event.text
    );
}

/// The two-branch cut, then alpha rewritten in place to write `alpha.txt`
/// anew, which makes jj rebase the release over it, then the release edited
/// by hand to write `files`, the working copy moved off it to the trunk: the
/// release's message still names alpha's old commit, so adopt writes its
/// parent lines again, which it refuses while a working copy rests on the
/// release. Returns the lab, its home and the cut.
fn hand_edit_over_a_rewritten_member(
    files: &[(&str, &str)],
) -> (Lab, tempfile::TempDir, knives::ids::CommitId) {
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, RELEASE);
    rewrite_alpha_in_place(&lab);
    lab::edit_by_hand(&lab, RELEASE, files);
    (lab, home, cut)
}

#[test]
fn a_member_rewritten_in_place_is_no_change_beyond_the_conflicts_and_a_hand_edit_is() {
    // Given: the cut, alpha rewritten in place (jj rebased the release over
    // it), then a note added on the release by hand.
    let (lab, home, cut) = hand_edit_over_a_rewritten_member(&[("notes.txt", "by hand\n")]);

    // When: it is adopted with a reason.
    let output = adopt(&lab, &home, &["--why", "a note"]);

    // Then: measured against the cut rebuilt on the rewritten member, only
    // the note is a change beyond the conflicts.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert!(
        out.contains(&format!(
            "  baseline: the recorded cut {} rebuilt on its 2 member parent(s)\n  no file \
             resolved by hand\n  1 file(s) changed beyond the baseline's conflicts, because: a \
             note\n    notes.txt\n",
            cut.short()
        )),
        "{out}"
    );

    // When (control): the same state, with the rewritten member's own file
    // edited by hand on the release too.
    let (lab, home, _cut) = hand_edit_over_a_rewritten_member(&[
        ("notes.txt", "by hand\n"),
        ("alpha.txt", "alpha, rewritten\nby hand\n"),
    ]);
    let output = adopt(&lab, &home, &["--why", "a note"]);

    // Then: that file is a change beyond the conflicts too.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert!(
        out.contains(
            "  2 file(s) changed beyond the baseline's conflicts, because: a note\n    \
             alpha.txt\n    notes.txt\n"
        ),
        "{out}"
    );
}

/// The base release log split where every ygo member inserts its own block:
/// above the first `## ` section.
fn ygo_preamble_and_sections() -> (&'static str, &'static str) {
    let at = BASE_LOG
        .find("\n## ")
        .map_or(BASE_LOG.len(), |newline| newline + 1);
    BASE_LOG.split_at(at)
}

/// The block a ygo member's `log` inserts above the base's sections.
fn block(log: &str) -> &str {
    let (preamble, sections) = ygo_preamble_and_sections();
    &log[preamble.len()..log.len() - sections.len()]
}

/// A lab whose trunk, upstream and on the fork, holds both ygo release logs.
fn ygo_lab() -> Lab {
    let lab = Lab::new();
    lab.upstream_trunk_file("CHANGELOG.md", BASE_LOG);
    lab.upstream_trunk_file("RELEASE_NOTES.md", BASE_NOTES);
    lab.mirror_upstream_trunk_to_origin();
    lab
}

/// A ygo member forked from the fork's trunk writing both release logs.
fn ygo_member(lab: &Lab, name: &str, (log, notes): (&str, &str)) {
    lab.jj_work(["new", "-r", "main@origin", "-m", name]);
    std::fs::write(lab.work.join("CHANGELOG.md"), log).expect("write the log");
    std::fs::write(lab.work.join("RELEASE_NOTES.md"), notes).expect("write the notes");
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new"]);
}

/// A commit on `branch` writing `files`, the bookmark moved onto it.
fn grow(lab: &Lab, branch: &str, files: &[(&str, &str)]) {
    lab.jj_work(["new", branch, "-m", "follow-up"]);
    for (file, content) in files {
        std::fs::write(lab.work.join(file), content).expect("write a member's file");
    }
    lab.jj_work(["bookmark", "set", branch, "-r", "@"]);
    lab.jj_work(["new"]);
}

/// The first cut of split-from-store and sami11, both logs unioned.
fn unioned_first_cut() -> (Lab, tempfile::TempDir) {
    let lab = ygo_lab();
    ygo_member(&lab, SPLIT, (SPLIT_LOG, SPLIT_NOTES));
    ygo_member(&lab, SAMI11, (SAMI11_LOG, SAMI11_NOTES));
    let (home, _consumer) = release_test_home(&lab);
    release_ok(&lab, &home, &["cut", RELEASE]);
    assert_eq!(
        knives::jj::conflicted_files(&lab.work, RELEASE).expect("list conflicts"),
        Vec::<String>::new()
    );
    (lab, home)
}

#[test]
fn a_renumber_by_hand_is_adopted_only_with_a_why_and_keeps_the_recorded_parents() {
    // Given: the unioned cut, then sami11's bookmark moved on past the
    // release's parent, then the release renumbered by hand as a commit of
    // its own on the same parents, the name moved onto it.
    let (lab, home) = unioned_first_cut();
    let cut = commit_at(&lab, RELEASE);
    let cut_event = newest_event(&home, RELEASE);
    extend_branch(&lab, SAMI11, "sami11.txt", "follow-up\n");
    let parents = release_parents(&lab, RELEASE);
    let renumbered = file_at_revision(&lab, RELEASE, "CHANGELOG.md").replacen(
        "## [1.55.1-sami.11] — 2026-11-13",
        "## [1.55.1-sami.12] — 2026-11-13",
        1,
    );
    lab.jj_work([
        "new",
        parents[0].as_str(),
        parents[1].as_str(),
        "-m",
        "release/2026-08-04, renumbered",
    ]);
    lab.jj_work(["restore", "--from", RELEASE]);
    std::fs::write(lab.work.join("CHANGELOG.md"), &renumbered).expect("renumber");
    lab.jj_work(["bookmark", "set", RELEASE, "-r", "@", "--allow-backwards"]);
    // The working copy moves off the release: its message is a person's, so
    // adopt writes its parent lines again, which it refuses while a working
    // copy rests on it.
    lab.jj_work(["new", "main@origin"]);
    let adopted = commit_at(&lab, RELEASE);
    let before = audit_report(&lab, &home);
    assert_eq!(findings(&before, "release-drift").len(), 1, "{before}");
    assert_eq!(findings(&before, "orphan-commit").len(), 1, "{before}");
    let entries = ledger_entries(&home);

    // When: it is adopted with no reason.
    let refused = adopt(&lab, &home, &[]);

    // Then: refused, naming the renumbered log, and nothing is recorded.
    assert_eq!(refused.status.code(), Some(3), "{}", text(&refused));
    assert!(
        stdout(&refused).contains(&format!(
            "changes 1 file(s) the recorded cut {} left without a conflict, which is a repair or \
             a renumber rather than a resolution; say why with --why, which the record keeps:\n    \
             CHANGELOG.md\n",
            cut.short()
        )),
        "{}",
        text(&refused)
    );
    assert_eq!(ledger_entries(&home), entries);

    // When: it is adopted with the reason.
    let output = adopt(&lab, &home, &["--why", "renumbered sami11's section"]);

    // Then: recorded with the reason, the cut it replaced abandoned.
    let out = stdout(&output);
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        out.contains(
            "  no file resolved by hand\n  1 file(s) changed beyond the baseline's conflicts, \
             because: renumbered sami11's section\n    CHANGELOG.md\n"
        ),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "demo: abandoned {}, an earlier {RELEASE} commit nothing rests on any more",
            cut.short()
        )),
        "{out}"
    );
    // Its message is a person's, so the commit recorded is a copy of it with
    // its parent lines written again.
    let recorded = commit_at(&lab, RELEASE);
    assert_written_again(&lab.work, (&adopted, &recorded));
    let event = newest_event(&home, RELEASE);
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(recorded.as_str())
    );
    assert!(
        event.text.contains(
            "changed beyond the baseline's conflicts: CHANGELOG.md (why: renumbered sami11's \
             section)"
        ),
        "{}",
        event.text
    );

    // And: its parent set is the cut's as the cut recorded it, sami11's
    // branch name included though the bookmark has moved on.
    assert_eq!(event.parents, cut_event.parents);
    assert!(
        event
            .parents
            .iter()
            .any(|parent| parent.branches.contains(&SAMI11.to_owned())),
        "{:?}",
        event.parents
    );

    // And: the audit finds neither drift nor an anonymous head.
    let report = audit_report(&lab, &home);
    assert!(findings(&report, "release-drift").is_empty(), "{report}");
    assert!(findings(&report, "orphan-commit").is_empty(), "{report}");
}

/// The block a ygo member's `notes` insert above the base's notes.
fn notes_block(notes: &str) -> &str {
    notes
        .strip_suffix(BASE_NOTES)
        .expect("a member's notes end with the base's")
}

#[test]
fn the_ygo_rewritten_member_conflict_resolved_by_hand_is_adopted() {
    // Given: the ygo history's shape: the unioned cut, client-count included,
    // then split-from-store grown into split-one-path, which rewrote its
    // block. Its advance would lose client-count's notes heading, so it is
    // refused, and then run with `--allow-loss`: CHANGELOG.md is left
    // conflicted for a person, and client-count's heading is named as lost.
    let (lab, home) = unioned_first_cut();
    ygo_member(&lab, CLIENT, (CLIENT_LOG, CLIENT_NOTES));
    release_ok(&lab, &home, &["include", CLIENT]);
    grow(
        &lab,
        SPLIT,
        &[
            ("CHANGELOG.md", SPLIT_ONE_PATH_LOG),
            ("RELEASE_NOTES.md", SPLIT_ONE_PATH_NOTES),
        ],
    );
    let refused = knives_release(&lab, &home, &["advance", SPLIT]);
    assert_eq!(refused.status.code(), Some(3), "{}", text(&refused));
    assert!(
        stdout(&refused).contains(&format!(
            "refusing to write {RELEASE}: RELEASE_NOTES.md would lose {CLIENT}'s lines"
        )),
        "{}",
        text(&refused)
    );
    let allowed = release_ok(
        &lab,
        &home,
        &[
            "advance",
            SPLIT,
            "--allow-loss",
            "jj pairs the rewritten heading with client-count's",
        ],
    );
    assert!(
        allowed.contains(&format!(
            "demo: RELEASE_NOTES.md: {CLIENT}'s lines lost by this write (--allow-loss)\n"
        )),
        "{allowed}"
    );
    assert_eq!(
        knives::jj::conflicted_files(&lab.work, RELEASE).expect("list conflicts"),
        ["CHANGELOG.md"]
    );
    let advanced = commit_at(&lab, RELEASE);

    // When: a person resolves CHANGELOG.md with every member's block, the
    // rewritten one in place of the block it replaced, puts client-count's
    // heading back in RELEASE_NOTES.md with every member's block, and adopts
    // the release with `--why`.
    let (preamble, sections) = ygo_preamble_and_sections();
    let resolution = format!(
        "{preamble}{}{}{}{sections}",
        block(CLIENT_LOG),
        block(SPLIT_ONE_PATH_LOG),
        block(SAMI11_LOG)
    );
    let notes = format!(
        "{}{}{}{BASE_NOTES}",
        notes_block(CLIENT_NOTES),
        notes_block(SPLIT_ONE_PATH_NOTES),
        notes_block(SAMI11_NOTES)
    );
    finish_in_place(
        &lab,
        &[("CHANGELOG.md", &resolution), ("RELEASE_NOTES.md", &notes)],
    );
    let output = adopt(&lab, &home, &["--why", "put client-count's heading back"]);

    // Then: recorded against the advance, CHANGELOG.md resolved by hand,
    // RELEASE_NOTES.md changed beyond the baseline's conflicts, and every
    // member's added lines held.
    let out = stdout(&output);
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        out.contains(&format!(
            "  baseline: the recorded edit {}\n  1 file(s) resolved by hand:\n    CHANGELOG.md\n",
            advanced.short()
        )),
        "{out}"
    );
    assert!(
        out.contains(
            "  1 file(s) changed beyond the baseline's conflicts, because: put client-count's \
             heading back\n    RELEASE_NOTES.md\n"
        ),
        "{out}"
    );
    for member in [SPLIT, SAMI11, CLIENT] {
        assert!(
            out.contains(&format!("  {member}: 0 of ")),
            "{member} is not counted as held: {out}"
        );
    }
    assert!(!out.contains("!!"), "{out}");

    // And: the audit reads the release as knives' own.
    let report = audit_report(&lab, &home);
    assert!(findings(&report, "release-drift").is_empty(), "{report}");
    assert!(findings(&report, "orphan-commit").is_empty(), "{report}");
}

#[test]
fn adopting_a_superseded_name_only_the_publish_remote_holds_clears_its_drift() {
    // Given: a conflicted cut superseded by a cut of the same composition
    // under a newer name, whose reap forgot the old name here; then the old
    // name resolved by hand from the members, pushed and marked published,
    // and forgotten here again, so only the publish remote holds it, at the
    // resolution no event records.
    let (lab, home) = conflicted_cut();
    // The working copy steps off the release, or the reap keeps it for that.
    lab.jj_work(["new", "main@origin"]);
    let newer = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(
        stdout(&newer).contains("cut release/2026-08-05 as"),
        "{}",
        text(&newer)
    );
    // The newer cut carries the conflict, so its reap keeps the old name as
    // the record of its last resolution; it is forgotten here by hand.
    lab.jj_work(["bookmark", "forget", RELEASE]);
    lab.jj_work(["new", "feat/alpha", "feat/beta", "-m", RELEASE]);
    std::fs::write(lab.work.join("shared.txt"), "alpha\nbeta\n").expect("resolve");
    lab.jj_work(["bookmark", "create", RELEASE, "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    let resolved = commit_at(&lab, RELEASE);
    lab.push_branch(RELEASE);
    let noted = lab::knives(
        &lab,
        &home,
        &[
            "notch",
            RELEASE,
            "-m",
            "record: published as v1.0.0",
            "--evidence",
            resolved.as_str(),
            "--repo",
            "demo",
        ],
    );
    assert!(noted.status.success(), "{}", text(&noted));
    lab.jj_work(["bookmark", "forget", RELEASE]);
    lab.fetch_work();
    assert_eq!(commit_at(&lab, &format!("{RELEASE}@origin")), resolved);
    let before = audit_report(&lab, &home);
    assert!(
        findings(&before, "release-drift")
            .iter()
            .any(|finding| finding["detail"]
                .as_str()
                .is_some_and(|detail| detail.starts_with(&format!("publish remote {RELEASE}")))),
        "{before}"
    );

    // When: the old name is adopted.
    let output = adopt(&lab, &home, &[RELEASE]);

    // Then: the publish remote's commit is recorded as its newest write.
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(resolved.as_str())
    );

    // And: the audit finds no drift for the publish remote's copy.
    let report = audit_report(&lab, &home);
    assert!(findings(&report, "release-drift").is_empty(), "{report}");
}

/// A conflicted cut made in the work checkout and never pushed, and the same
/// composition resolved by hand in the second clone, pushed from there when
/// `push` says so. The second clone never held the cut; it is given the
/// upstream remote, so it is the fork's checkout as the work checkout is.
/// Its working copy is moved off the resolution, whose message is a
/// person's: adopt writes the parent lines of an unpushed one again, which
/// it refuses while a working copy rests on it. Returns the lab, its home,
/// the cut and the resolution.
fn resolved_in_second_clone(
    push: bool,
) -> (
    Lab,
    tempfile::TempDir,
    knives::ids::CommitId,
    knives::ids::CommitId,
) {
    let (lab, home) = conflicted_cut();
    let cut = commit_at(&lab, RELEASE);
    lab.push_branch("feat/alpha");
    lab.push_branch("feat/beta");
    let second = lab.second.clone();
    let upstream = lab.upstream.display().to_string();
    lab.jj_at(
        &second,
        ["git", "remote", "add", "upstream", upstream.as_str()],
    );
    lab.jj_at(&second, ["git", "fetch", "--all-remotes"]);
    lab.jj_at(
        &second,
        [
            "new",
            "feat/alpha@origin",
            "feat/beta@origin",
            "-m",
            "release/2026-08-04",
        ],
    );
    std::fs::write(second.join("shared.txt"), "alpha\nbeta\n").expect("resolve");
    lab.jj_at(&second, ["bookmark", "create", RELEASE, "-r", "@"]);
    lab.jj_at(&second, ["new", "main@origin"]);
    if push {
        lab.jj_at(
            &second,
            ["git", "push", "--remote", "origin", "--bookmark", RELEASE],
        );
    }
    let opened = knives::jj::Repo::open(&second).expect("open the second clone");
    let resolved = opened.resolve_commit(RELEASE).expect("the resolution");
    assert!(
        opened.resolve_commit(cut.as_str()).is_err(),
        "the cut is here"
    );
    (lab, home, cut, resolved)
}

/// `knives release adopt` run in the second clone, whatever its exit.
fn adopt_in_second_clone(lab: &Lab, home: &tempfile::TempDir) -> std::process::Output {
    release_command(lab, home, ReleaseOutput::Text, &["adopt"])
        .current_dir(&lab.second)
        .output()
        .expect("run knives release adopt")
}

#[test]
fn adopting_where_the_recorded_write_is_missing_measures_against_an_automerge() {
    // Given: a cut the work checkout made and never pushed, resolved by hand
    // in the second clone and pushed from there.
    let (lab, home, cut, resolved) = resolved_in_second_clone(true);

    // When: the release is adopted in the second clone.
    let output = adopt_in_second_clone(&lab, &home);

    // Then: it is measured against a fresh automerge of its parents, which
    // the output names, and recorded.
    let out = stdout(&output);
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        out.contains(&format!(
            "  baseline: an automerge of its 2 member parent(s) with the release-log union, \
             because this repository does not hold the recorded cut {}\n  1 file(s) resolved by \
             hand:\n    shared.txt\n",
            cut.short()
        )),
        "{out}"
    );
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(resolved.as_str())
    );
}

#[test]
fn adopt_records_a_hand_edit_whose_only_published_mark_names_a_write_never_held_here() {
    // Given: a cut the work checkout made and never pushed, which a `record:
    // published` note names, resolved by hand in the second clone and not
    // pushed. Published is read as the edit verbs read it, over the release
    // and the publish remote's commit: the note names neither, since origin
    // holds no commit of the name.
    let (lab, home, cut, resolved) = resolved_in_second_clone(false);
    let noted = lab::knives(
        &lab,
        &home,
        &[
            "notch",
            RELEASE,
            "-m",
            "record: published as v1.0.0",
            "--evidence",
            cut.as_str(),
            "--repo",
            "demo",
        ],
    );
    assert!(noted.status.success(), "{}", text(&noted));

    // When: the release is adopted in the second clone, which never held the
    // cut.
    let output = adopt_in_second_clone(&lab, &home);

    // Then: it is recorded against an automerge of its members, with no
    // published remedy. Its message is a person's, so the commit recorded is
    // a copy of it with its parent lines written again.
    let out = stdout(&output);
    assert!(output.status.success(), "{}", text(&output));
    assert!(!out.contains("is published"), "{out}");
    assert!(
        out.contains(&format!(
            "  baseline: an automerge of its 2 member parent(s) with the release-log union, \
             because this repository does not hold the recorded cut {}\n",
            cut.short()
        )),
        "{out}"
    );
    let recorded = knives::jj::Repo::open(&lab.second)
        .expect("open the second clone")
        .resolve_commit(RELEASE)
        .expect("the release");
    assert_written_again(&lab.second, (&resolved, &recorded));
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(recorded.as_str())
    );
}

#[test]
fn adopt_refuses_when_the_upstream_trunk_does_not_resolve() {
    // Given: a conflict resolved by hand on the release, and a registry whose
    // base names a branch upstream does not have: no member has a fork point
    // to count its lost lines from.
    let (lab, home) = conflicted_cut();
    finish_in_place(&lab, &[("shared.txt", "alpha\nbeta\n")]);
    let registry = home.path().join("repos.toml");
    let mut config = std::fs::read_to_string(&registry).expect("read registry");
    config.push_str("base = \"missing\"\n");
    std::fs::write(&registry, config).expect("write broken-trunk registry");
    let before = ledger_entries(&home);

    // When: it is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: refused as every release edit refuses it, and nothing recorded.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains(
            "demo: cannot resolve missing@upstream; release edits classify parents against the \
             upstream trunk, so fetch upstream first"
        ),
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
}

/// A registry home whose entry releases on the fixed branch `integration`,
/// with an empty local consumer.
fn fixed_home(lab: &Lab) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\n\
             release_branch = \"integration\"\n",
            lab.upstream.display(),
        ),
    )
    .expect("write fixed-scheme registry");
    let consumer = home.path().join("consumer");
    std::fs::create_dir_all(&consumer).expect("create local consumer");
    std::fs::write(
        home.path().join("local-consumer"),
        consumer.display().to_string(),
    )
    .expect("write local consumer fixture path");
    home
}

#[test]
fn a_fast_forward_carrier_is_adopted_and_labelled_as_no_member() {
    // Given: a fixed release cut and pushed, then edited, then made a
    // fast-forward of the pushed position by hand: rebased onto its parents
    // and the publish remote's commit, its tree put back.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_home(&lab);
    release_ok(&lab, &home, &["cut"]);
    let published = commit_at(&lab, "integration");
    lab.push_branch("integration");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    release_ok(&lab, &home, &["include", "feat/gamma"]);
    let edited = commit_at(&lab, "integration");
    let edit_event = newest_event(&home, "integration");
    lab.jj_work([
        "rebase",
        "-r",
        "integration",
        "-d",
        "parents(integration) | integration@origin",
    ]);
    lab.jj_work([
        "restore",
        "--from",
        edited.as_str(),
        "--into",
        "integration",
    ]);
    assert!(release_parents(&lab, "integration").contains(&published));
    let held = commit_at(&lab, "integration");

    // When: the release is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: recorded, the pushed position named as a carrier.
    let out = stdout(&output);
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        out.contains(&format!(
            "  carrier {}: integration earlier write (carrier, not a member)\n",
            published.short()
        )),
        "{out}"
    );

    // And: the include's message names no carrier, so adopt wrote its
    // parent lines again, the carrier's from its label, and recorded the
    // copy.
    let carrier_line = format!(
        "parent {} from integration earlier write (carrier, not a member)",
        published.as_str()
    );
    let written = commit_at(&lab, "integration");
    assert_written_again(&lab.work, (&held, &written));
    assert!(
        out.contains(&written_again_rows(
            (&held, &written),
            (&[], &[&carrier_line], &[])
        )),
        "{out}"
    );
    assert!(
        message_of(&lab, "integration")
            .lines()
            .any(|line| line == carrier_line),
        "{out}"
    );

    // And: records follow the resulting Git parents exactly, while retaining
    // every member's recorded labels and the carrier's separate label.
    let event = newest_event(&home, "integration");
    let actual = lab::git_output(&lab.work, ["show", "-s", "--format=%P", written.as_str()]);
    assert_eq!(
        event
            .parents
            .iter()
            .map(|parent| parent.commit.as_str())
            .collect::<Vec<_>>(),
        actual.split_whitespace().collect::<Vec<_>>()
    );
    assert_eq!(event.parents.len(), edit_event.parents.len() + 1);
    for parent in &edit_event.parents {
        assert_eq!(
            event
                .parents
                .iter()
                .find(|recorded| recorded.commit == parent.commit),
            Some(parent)
        );
    }
    let carrier = event
        .parents
        .iter()
        .find(|parent| parent.commit == published.as_str())
        .expect("the actual published parent is recorded as a carrier");
    assert_eq!(
        carrier.branches,
        vec!["integration earlier write (carrier, not a member)".to_owned()]
    );

    // And: the commit the release holds is the one recorded, and the audit
    // finds no drift.
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(commit_at(&lab, "integration").as_str())
    );
    let report = audit_report(&lab, &home);
    assert!(findings(&report, "release-drift").is_empty(), "{report}");
}

#[test]
fn a_plain_file_the_baseline_left_clean_losing_one_member_line_exits_with_findings() {
    // Given (q17): a cut with no conflict, then one of the two lines alpha
    // added to its own file removed by hand.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "one\ntwo\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = home_after_first_cut(&lab);
    finish_in_place(&lab, &[("alpha.txt", "one\n")]);

    // When: it is adopted with a reason.
    let output = adopt(&lab, &home, &["--why", "dropped a line"]);

    // Then: recorded, and the one lost line is flagged and exits 1.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert!(
        out.contains(
            "  !! feat/alpha: 1 of 2 added line(s) of alpha.txt absent from the resolution: a \
             file the baseline left without a conflict\n"
        ),
        "{out}"
    );
    assert!(out.contains("as the newest write of"), "{out}");
}

#[test]
fn an_adopt_counts_the_lost_lines_of_a_member_the_trunk_merged() {
    // Given (K14 32): X and Z each write `f` their own way, and their cut
    // leaves `f` conflicted; `f` is resolved by hand to Z's line, which drops
    // X's; then upstream merges X's pull request by a merge commit, so the
    // trunk contains X.
    let lab = Lab::new();
    lab.branch("feat/x", "f", "x\n");
    lab.branch("feat/z", "f", "z\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(
        stdout(&cut).contains(&format!("cut {RELEASE} as")),
        "{}",
        text(&cut)
    );
    finish_in_place(&lab, &[("f", "z\n")]);
    lab.publish_pull("feat/x", 1);
    lab.merge_pull_with_merge_commit(1);

    // When: the release is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: X's change is read from its fork point with the merge's first
    // parent, so its line is counted absent and flagged, with the findings
    // exit.
    let out = stdout(&output);
    assert!(
        out.contains(
            "  !! feat/x: 1 of 1 added line(s) of f absent from the resolution: every line it \
             added is gone\n"
        ),
        "{}",
        text(&output)
    );
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
}

/// Alpha and beta each creating `shared.txt` with three lines of their own,
/// cut, the conflict resolved by hand to `resolution`, then adopted.
fn three_line_conflict_adopted(resolution: &str) -> std::process::Output {
    let lab = Lab::new();
    lab.branch("feat/alpha", "shared.txt", "a1\na2\na3\n");
    lab.branch("feat/beta", "shared.txt", "b1\nb2\nb3\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(
        stdout(&cut).contains(&format!("cut {RELEASE} as")),
        "{}",
        text(&cut)
    );
    finish_in_place(&lab, &[("shared.txt", resolution)]);
    adopt(&lab, &home, &[])
}

#[test]
fn a_conflicted_file_keeping_part_of_a_members_block_is_counted_and_exits_clean() {
    // Given (q18): the conflict resolved with two of alpha's three lines.
    // When: it is adopted.
    let output = three_line_conflict_adopted("a1\na2\nb1\nb2\nb3\n");

    // Then: the partial loss is counted and reported, and the exit is 0.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert!(
        out.contains(
            "  feat/alpha: 1 of 3 added line(s) of shared.txt absent from the resolution\n"
        ),
        "{out}"
    );
    assert!(!out.contains("!!"), "{out}");
}

#[test]
fn a_conflicted_file_losing_every_block_of_a_member_exits_with_findings() {
    // Given (q18): the conflict resolved to beta's side alone.
    // When: it is adopted.
    let output = three_line_conflict_adopted("b1\nb2\nb3\n");

    // Then: alpha's loss is flagged and the exit is 1.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert!(
        out.contains(
            "  !! feat/alpha: 3 of 3 added line(s) of shared.txt absent from the resolution: \
             every line it added is gone\n"
        ),
        "{out}"
    );
}

#[test]
fn a_renumbered_ygo_changelog_exits_clean() {
    // Given (q19): the ygo history's unioned cut of split-from-store and
    // sami11, sami11's heading renumbered by hand.
    let (lab, home) = unioned_first_cut();
    let renumbered = file_at_revision(&lab, RELEASE, "CHANGELOG.md").replacen(
        "## [1.55.1-sami.11] — 2026-11-13",
        "## [1.55.1-sami.12] — 2026-11-13",
        1,
    );
    finish_in_place(&lab, &[("CHANGELOG.md", &renumbered)]);

    // When: it is adopted with the reason.
    let output = adopt(&lab, &home, &["--why", "renumbered sami11's section"]);

    // Then: the renumber keeps sami11's block, so the exit is 0.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert!(!stdout(&output).contains("!!"), "{}", text(&output));
}

#[test]
fn a_ygo_changelog_losing_a_members_section_exits_with_findings() {
    // Given (q19): the ygo history's unioned cut of split-from-store and
    // sami11, sami11's whole section removed by hand.
    let (lab, home) = unioned_first_cut();
    let (preamble, sections) = ygo_preamble_and_sections();
    let without = format!("{preamble}{}{sections}", block(SPLIT_LOG));
    finish_in_place(&lab, &[("CHANGELOG.md", &without)]);

    // When: it is adopted with a reason.
    let output = adopt(&lab, &home, &["--why", "dropped sami11's section"]);

    // Then: sami11's change is gone from the release log, which exits 1.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert!(
        out.lines().any(|line| line.starts_with("  !! sami11: ")
            && line.contains("added line(s) of CHANGELOG.md absent from the resolution")),
        "{out}"
    );
}

const LOG_BASE: &str = "## [1.0.0]\n- base\n";

/// A lab whose trunk, upstream and on the fork, holds [`LOG_BASE`].
fn log_lab() -> Lab {
    let lab = Lab::new();
    lab.upstream_trunk_file("CHANGELOG.md", LOG_BASE);
    lab.mirror_upstream_trunk_to_origin();
    lab
}

#[test]
fn a_members_two_sections_split_by_another_members_section_exit_clean() {
    // Given: alpha inserting two sections in one change, beta one, unioned
    // by the cut; then beta's section moved between alpha's two by hand, the
    // shape ygo's split-one-path left.
    let lab = log_lab();
    lab.branch(
        "feat/alpha",
        "CHANGELOG.md",
        &format!("## [1.2.0]\n- two\n## [1.1.0]\n- one\n{LOG_BASE}"),
    );
    lab.branch(
        "feat/beta",
        "CHANGELOG.md",
        &format!("## [1.1.5]\n- other\n{LOG_BASE}"),
    );
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(
        stdout(&cut).contains(&format!("cut {RELEASE} as")),
        "{}",
        text(&cut)
    );
    finish_in_place(
        &lab,
        &[(
            "CHANGELOG.md",
            &format!("## [1.2.0]\n- two\n## [1.1.5]\n- other\n## [1.1.0]\n- one\n{LOG_BASE}"),
        )],
    );

    // When: it is adopted with a reason.
    let output = adopt(&lab, &home, &["--why", "ordered the sections"]);

    // Then: each of alpha's sections is a block still there, so the exit is
    // 0.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert!(!stdout(&output).contains("!!"), "{}", text(&output));
}

#[test]
fn a_one_line_section_dropped_from_the_release_log_exits_with_findings() {
    // Given: alpha inserting a section, delta a one-line one, unioned by the
    // cut; then delta's line removed by hand.
    let lab = log_lab();
    lab.branch(
        "feat/alpha",
        "CHANGELOG.md",
        &format!("## [1.1.0]\n- one\n{LOG_BASE}"),
    );
    lab.branch(
        "feat/delta",
        "CHANGELOG.md",
        &format!("## [1.4.0] delta\n{LOG_BASE}"),
    );
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(
        stdout(&cut).contains(&format!("cut {RELEASE} as")),
        "{}",
        text(&cut)
    );
    finish_in_place(
        &lab,
        &[("CHANGELOG.md", &format!("## [1.1.0]\n- one\n{LOG_BASE}"))],
    );

    // When: it is adopted with a reason.
    let output = adopt(&lab, &home, &["--why", "dropped delta's section"]);

    // Then: delta's only block is gone, which exits 1.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert!(
        out.contains("  !! feat/delta: 1 of 1 added line(s) of CHANGELOG.md absent"),
        "{out}"
    );
}

#[test]
fn a_release_moved_back_to_an_older_recorded_write_is_adopted_as_the_newest() {
    // Given (k): a cut, then an include, then the name moved back to the cut.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, RELEASE);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(included.status.success(), "{}", text(&included));
    lab.jj_work([
        "bookmark",
        "set",
        RELEASE,
        "-r",
        cut.as_str(),
        "--allow-backwards",
    ]);

    // When: it is adopted.
    let output = adopt(&lab, &home, &[]);

    // Then: the cut is recorded as the newest write, and audit finds no
    // drift.
    let out = stdout(&output);
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        out.contains(&format!(
            "demo: adopted {} as the newest write of {RELEASE}, replacing the recorded cut {}",
            cut.short(),
            cut.short()
        )),
        "{out}"
    );
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(cut.as_str())
    );
    let report = audit_report(&lab, &home);
    assert!(findings(&report, "release-drift").is_empty(), "{report}");
}

#[test]
fn adopt_writes_the_parent_lines_again_keeping_every_line_and_paragraph_but_a_false_one() {
    // Given: the cut, alpha rewritten in place, then the release described
    // by hand: its block names alpha's old commit and holds a line that is no
    // parent line, and a paragraph a person wrote follows it.
    let (lab, home, _consumer) = two_branch_cut();
    let cut = commit_at(&lab, RELEASE);
    let old_alpha = rewrite_alpha_in_place(&lab);
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));
    let old = format!("parent {} from feat/alpha", old_alpha.as_str());
    let (new, beta_line) = (
        format!("parent {} from feat/alpha", alpha.as_str()),
        format!("parent {} from feat/beta", beta.as_str()),
    );
    let message = format!(
        "release: {RELEASE}\n\n{old}\nreviewed by hand\n{beta_line}\n\nA paragraph by hand,\n  \
         kept as written.\n"
    );
    lab.jj_work(["describe", "-r", RELEASE, "-m", &message]);
    let held = commit_at(&lab, RELEASE);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: a copy records the block in parent order, then the line that is
    // no parent line, then the paragraph, each word for word; the false line
    // is dropped, and the report says so.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let written = commit_at(&lab, RELEASE);
    assert_written_again(&lab.work, (&held, &written));
    assert_eq!(
        message_of(&lab, RELEASE),
        format!(
            "release: {RELEASE}\n\n{new}\n{beta_line}\nreviewed by hand\n\nA paragraph by \
             hand,\n  kept as written.\n"
        )
    );
    assert!(
        out.contains(&format!(
            "demo: adopted {} as the newest write of {RELEASE}, replacing the recorded cut \
             {}\n{}  baseline: ",
            written.short(),
            cut.short(),
            written_again_rows((&held, &written), (&[&old], &[&new], &["reviewed by hand"]))
        )),
        "{out}"
    );
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(written.as_str())
    );
}

#[test]
fn adopt_reports_a_kept_line_of_a_message_with_crlf_line_ends_without_its_cr() {
    // Given: the cut, alpha rewritten in place, then the release described
    // by hand with `\r\n` line ends throughout: its block names alpha's old
    // commit and holds a line that is no parent line, and a paragraph
    // follows it.
    let (lab, home, _consumer) = two_branch_cut();
    let old_alpha = rewrite_alpha_in_place(&lab);
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));
    let old = format!("parent {} from feat/alpha", old_alpha.as_str());
    let (new, beta_line) = (
        format!("parent {} from feat/alpha", alpha.as_str()),
        format!("parent {} from feat/beta", beta.as_str()),
    );
    let message = format!(
        "release: {RELEASE}\r\n\r\n{old}\r\nreviewed by hand\r\n{beta_line}\r\n\r\nA paragraph by \
         hand.\r\n"
    );
    lab.jj_work(["describe", "-r", RELEASE, "-m", &message]);
    assert_eq!(
        message_of(&lab, RELEASE),
        message,
        "jj did not keep the message as described, `\\r` and all"
    );
    let held = commit_at(&lab, RELEASE);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: a copy keeps each kept line's `\r`, the first line, beta's line
    // and the line that is no parent line, joined with `\n`, alpha's added
    // line has none, and the paragraph is byte for byte; the report shows
    // the kept line without its `\r`, and nothing as U+FFFD.
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let written = commit_at(&lab, RELEASE);
    assert_written_again(&lab.work, (&held, &written));
    assert_eq!(
        message_of(&lab, RELEASE),
        format!(
            "release: {RELEASE}\r\n\n{new}\n{beta_line}\r\nreviewed by hand\r\n\nA paragraph by \
             hand.\r\n"
        )
    );
    assert!(
        out.contains(&written_again_rows(
            (&held, &written),
            (&[&old], &[&new], &["reviewed by hand"])
        )),
        "{out:?}"
    );
    assert!(!out.contains('\u{FFFD}'), "{out:?}");
}

#[test]
fn adopt_writes_a_block_above_a_message_that_has_none() {
    // Given: the cut, alpha rewritten in place, then the release described
    // by hand with a message of a person's, which has no block.
    let (lab, home, _consumer) = two_branch_cut();
    rewrite_alpha_in_place(&lab);
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));
    let person = "Merged alpha and beta by hand\n\nparent of nothing\n";
    lab.jj_work(["describe", "-r", RELEASE, "-m", person]);
    let held = commit_at(&lab, RELEASE);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: `release: <name>`, an empty line, a line for each parent from
    // its branch, an empty line, then the whole old message; the report
    // names `release: <name>` as added, then each parent's line.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let written = commit_at(&lab, RELEASE);
    assert_written_again(&lab.work, (&held, &written));
    let lines = [
        format!("parent {} from feat/alpha", alpha.as_str()),
        format!("parent {} from feat/beta", beta.as_str()),
    ];
    assert_eq!(
        message_of(&lab, RELEASE),
        format!("release: {RELEASE}\n\n{}\n\n{person}", lines.join("\n"))
    );
    assert!(
        stdout(&output).contains(&written_again_rows(
            (&held, &written),
            (
                &[],
                &[&format!("release: {RELEASE}"), &lines[0], &lines[1]],
                &[]
            )
        )),
        "{}",
        text(&output)
    );
}

#[test]
fn adopt_records_a_published_release_whose_block_lacks_a_parent_as_it_is() {
    // Given: the cut described with a block that names beta alone, then
    // pushed to the publish remote.
    let (lab, home, _consumer) = two_branch_cut();
    let beta = commit_at(&lab, "feat/beta");
    let message = format!(
        "release: {RELEASE}\n\nparent {} from feat/beta\n",
        beta.as_str()
    );
    lab.jj_work(["describe", "-r", RELEASE, "-m", &message]);
    lab.push_branch(RELEASE);
    let held = commit_at(&lab, RELEASE);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: recorded as it is, its message as it was, and nothing on stderr
    // names a line.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert_eq!(commit_at(&lab, RELEASE), held, "{}", text(&output));
    assert_eq!(message_of(&lab, RELEASE), message);
    assert_eq!(false_lines_named(&output), Vec::<String>::new());
    assert!(
        !stdout(&output).contains("parent lines of"),
        "{}",
        text(&output)
    );
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(held.as_str())
    );
}

#[test]
fn adopt_writes_the_parent_lines_of_a_re_described_write_again_keeping_its_conflict() {
    // Given: alpha and beta each adding `CHANGELOG.md`, which the cut leaves
    // conflicted (two adds with no base are no union); then the cut described
    // again with a message that lost its block.
    let lab = Lab::new();
    lab.branch("feat/alpha", "CHANGELOG.md", "## alpha\n");
    lab.branch("feat/beta", "CHANGELOG.md", "## beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(
        stdout(&cut).contains(&format!("cut {RELEASE} as")),
        "{}",
        text(&cut)
    );
    assert_eq!(conflicts_of(&lab, RELEASE), ["CHANGELOG.md"]);
    let written_by_the_cut = commit_at(&lab, RELEASE);
    lab.jj_work(["describe", "-r", RELEASE, "-m", "Reviewed by hand\n"]);
    let held = commit_at(&lab, RELEASE);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: the copy keeps the tree, its conflict unresolved, under a block
    // from the parents' branches and the message it had; the report names
    // `release: <name>` as added, then each parent's line.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let written = commit_at(&lab, RELEASE);
    assert_written_again(&lab.work, (&held, &written));
    assert_eq!(conflicts_of(&lab, RELEASE), ["CHANGELOG.md"]);
    let lines = [
        format!(
            "parent {} from feat/alpha",
            commit_at(&lab, "feat/alpha").as_str()
        ),
        format!(
            "parent {} from feat/beta",
            commit_at(&lab, "feat/beta").as_str()
        ),
    ];
    assert_eq!(
        message_of(&lab, RELEASE),
        format!(
            "release: {RELEASE}\n\n{}\n\nReviewed by hand\n",
            lines.join("\n")
        )
    );
    assert!(
        stdout(&output).contains(&format!(
            "demo: adopted {0} as the newest write of {RELEASE}, replacing the recorded cut \
             {1}\n  {2} is {1} re-signed or metaedited (same change, parents and tree): no \
             content changed\n{3}  baseline: the recorded cut {1}\n",
            written.short(),
            written_by_the_cut.short(),
            held.short(),
            written_again_rows(
                (&held, &written),
                (
                    &[],
                    &[&format!("release: {RELEASE}"), &lines[0], &lines[1]],
                    &[]
                )
            )
        )),
        "{}",
        text(&output)
    );
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(written.as_str())
    );
}

/// Alpha and beta, merged by hand as the release, its message's block naming
/// the trunk's commit where alpha's should be, the working copy moved off
/// it; pushed to the publish remote when `push` says so; then recorded by
/// `cut <name> --at`, which writes no commit, so the release is the newest
/// write itself. Returns the lab, its home, the release and its false line.
fn recorded_with_a_false_line(push: bool) -> (Lab, tempfile::TempDir, CommitId, String) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (trunk, beta) = (commit_at(&lab, "main@origin"), commit_at(&lab, "feat/beta"));
    let false_line = format!("parent {} from feat/alpha", trunk.as_str());
    let message = format!(
        "release: {RELEASE}\n\n{false_line}\nparent {} from feat/beta",
        beta.as_str()
    );
    lab.jj_work(["new", "feat/alpha", "feat/beta", "-m", &message]);
    lab.jj_work(["bookmark", "create", RELEASE, "-r", "@"]);
    lab.jj_work(["new", "main@origin"]);
    if push {
        lab.push_branch(RELEASE);
    }
    let (home, _consumer) = release_test_home(&lab);
    let release = commit_at(&lab, RELEASE);
    let recorded = knives_release(&lab, &home, &["cut", RELEASE, "--at", release.as_str()]);
    assert_eq!(recorded.status.code(), Some(0), "{}", text(&recorded));
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(release.as_str())
    );
    (lab, home, release, false_line)
}

#[test]
fn adopt_writes_the_parent_lines_of_the_newest_write_itself_again() {
    // Given: a release recorded with a false line, unpublished.
    let (lab, home, held, false_line) = recorded_with_a_false_line(false);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: it is not nothing to adopt: a copy of it, with its change,
    // parents and tree, is recorded, alpha's line written from its branch,
    // and the report says no other commit was re-signed.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let written = commit_at(&lab, RELEASE);
    assert_written_again(&lab.work, (&held, &written));
    let alpha_line = format!(
        "parent {} from feat/alpha",
        commit_at(&lab, "feat/alpha").as_str()
    );
    assert!(
        stdout(&output).contains(&format!(
            "demo: adopted {} as the newest write of {RELEASE}, replacing the recorded cut \
             {}\n{}  baseline: ",
            written.short(),
            held.short(),
            written_again_rows((&held, &written), (&[&false_line], &[&alpha_line], &[]))
        )),
        "{}",
        text(&output)
    );
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(written.as_str())
    );

    // And: a second adopt has nothing to adopt.
    let entries = ledger_entries(&home);
    let again = adopt(&lab, &home, &[]);
    assert_eq!(again.status.code(), Some(0), "{}", text(&again));
    assert!(
        stdout(&again).contains(&format!(
            "demo: {RELEASE} is at {0}, the recorded edit {0}; nothing to adopt\n",
            written.short()
        )),
        "{}",
        text(&again)
    );
    assert_eq!(ledger_entries(&home), entries);
}

#[test]
fn adopt_of_the_newest_write_itself_published_names_its_false_line_and_has_nothing_to_adopt() {
    // Given: a release recorded with a false line, pushed to the publish
    // remote.
    let (lab, home, held, false_line) = recorded_with_a_false_line(true);
    let entries = ledger_entries(&home);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: nothing to adopt, as without the line, which stderr names once.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert!(
        stdout(&output).contains(&format!(
            "demo: {RELEASE} is at {0}, the recorded cut {0}; nothing to adopt\n",
            held.short()
        )),
        "{}",
        text(&output)
    );
    assert_eq!(
        false_lines_named(&output),
        [published_false_line(RELEASE, &held, &false_line)]
    );
    assert_eq!(commit_at(&lab, RELEASE), held);
    assert_eq!(ledger_entries(&home), entries);
}

#[test]
fn adopt_of_the_newest_write_itself_jj_pins_names_its_false_line_and_has_nothing_to_adopt() {
    // Given: a release recorded with a false line, unpublished, then a child
    // of it with a tag on it, which makes jj hold the release immutable; the
    // working copy off both.
    let (lab, home, held, false_line) = recorded_with_a_false_line(false);
    pin_by_a_tagged_child(&lab);
    let entries = ledger_entries(&home);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: knives must not change it, so it is nothing to adopt, as without
    // the line, which stderr names once with why its lines are not written
    // again.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert!(
        stdout(&output).contains(&format!(
            "demo: {RELEASE} is at {0}, the recorded cut {0}; nothing to adopt\n",
            held.short()
        )),
        "{}",
        text(&output)
    );
    assert_eq!(
        false_lines_named(&output),
        [pinned_false_line(&held, &false_line)],
        "{}",
        text(&output)
    );
    assert_eq!(commit_at(&lab, RELEASE), held);
    assert_eq!(ledger_entries(&home), entries);
}

#[test]
fn adopt_records_a_release_jj_pins_as_it_is_and_names_its_false_line() {
    // Given: the cut, alpha rewritten in place, then a child of the release
    // with a tag on it, which makes jj hold the release immutable; the
    // working copy off both.
    let (lab, home, _consumer) = two_branch_cut();
    let old_alpha = rewrite_alpha_in_place(&lab);
    let held = commit_at(&lab, RELEASE);
    pin_by_a_tagged_child(&lab);
    let entries = ledger_entries(&home).len();

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: knives must not change it, so it is recorded as it is: exit 0,
    // the release where it was, the event naming it; the false line is named
    // on stderr once, with why its lines are not written again.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert_eq!(commit_at(&lab, RELEASE), held, "{}", text(&output));
    assert_eq!(ledger_entries(&home).len(), entries + 1);
    assert_eq!(
        newest_event(&home, RELEASE).evidence.first(),
        Some(&held.as_str().to_owned())
    );
    assert_eq!(
        false_lines_named(&output),
        [pinned_false_line(
            &held,
            &format!("parent {} from feat/alpha", old_alpha.as_str())
        )],
        "{}",
        text(&output)
    );
    assert!(
        !stdout(&output).contains("parent lines of"),
        "{}",
        text(&output)
    );
}

#[test]
fn adopt_refuses_to_write_the_parent_lines_under_a_working_copy_on_the_release() {
    // Given: the cut, alpha rewritten in place, a child of the release that
    // no working copy holds, and a second workspace whose working copy is a
    // child of the release.
    let (lab, home, _consumer) = two_branch_cut();
    rewrite_alpha_in_place(&lab);
    let held = commit_at(&lab, RELEASE);
    lab.jj_work(["new", RELEASE, "-m", "on the release"]);
    let child = lab.revision(&lab.work, "@", "change_id");
    std::fs::write(lab.work.join("child.txt"), "child\n").expect("write the child");
    lab.jj_work(["new", "main@origin"]);
    let other = lab.temp_path().join("other");
    let other = other.to_str().expect("utf-8 path");
    lab.jj_work(["workspace", "add", "--name", "other", "-r", RELEASE, other]);
    let entries = ledger_entries(&home);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: refused before anything is written, naming the workspace.
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(
        stdout(&output).contains(&format!(
            "demo: the parent lines of {RELEASE} at {} are to be written again, which moves \
             every commit on it, and the working copy of workspace other rests on it; run `jj \
             new 'trunk()'` there first, so the rewrite moves no working copy\n",
            held.short()
        )),
        "{}",
        text(&output)
    );
    assert_eq!(commit_at(&lab, RELEASE), held);
    assert_eq!(ledger_entries(&home), entries);

    // When: that workspace is forgotten, and the release adopted again.
    lab.jj_work(["workspace", "forget", "other"]);
    let output = adopt(&lab, &home, &[]);

    // Then: recorded as a copy, and the child no working copy holds rests on
    // it, as under `jj describe`.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let written = commit_at(&lab, RELEASE);
    assert_written_again(&lab.work, (&held, &written));
    assert_eq!(
        knives::jj::Repo::open(&lab.work)
            .expect("open the work checkout")
            .parent_commits(&child)
            .expect("read the child's parents"),
        [written]
    );
}

#[test]
fn adopt_of_a_release_only_the_publish_remote_holds_records_it_as_it_is() {
    // Given: the cut, alpha rewritten in place, the release pushed to the
    // publish remote, then its local bookmark forgotten.
    let (lab, home, _consumer) = two_branch_cut();
    let old_alpha = rewrite_alpha_in_place(&lab);
    lab.push_branch(RELEASE);
    let held = commit_at(&lab, RELEASE);
    lab.jj_work(["bookmark", "forget", RELEASE]);

    // When: it is adopted by name.
    let output = adopt(&lab, &home, &[RELEASE]);

    // Then: the publish remote's commit is recorded as it is, and its false
    // line named on stderr once.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert_eq!(commit_at(&lab, &format!("{RELEASE}@origin")), held);
    assert_eq!(
        false_lines_named(&output),
        [published_false_line(
            RELEASE,
            &held,
            &format!("parent {} from feat/alpha", old_alpha.as_str())
        )]
    );
    assert_eq!(
        newest_event(&home, RELEASE)
            .evidence
            .first()
            .map(String::as_str),
        Some(held.as_str())
    );
}

#[test]
fn adopt_of_a_fixed_release_a_tag_publishes_records_it_as_it_is() {
    // Given: a fixed release cut, alpha rewritten in place, then a tag on
    // the release jj wrote again, which the publish remote does not hold.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_home(&lab);
    release_ok(&lab, &home, &["cut"]);
    let old_alpha = commit_at(&lab, "feat/alpha");
    lab.jj_work(["edit", "feat/alpha"]);
    std::fs::write(lab.work.join("alpha.txt"), "alpha, rewritten\n").expect("rewrite alpha");
    lab.jj_work(["new"]);
    lab.jj_work(["tag", "set", "v1.0.0", "-r", "integration"]);
    let held = commit_at(&lab, "integration");

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: the tag publishes it, so it is recorded as it is, and its false
    // line named on stderr once.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert_eq!(commit_at(&lab, "integration"), held);
    assert_eq!(
        false_lines_named(&output),
        [published_false_line(
            "integration",
            &held,
            &format!("parent {} from feat/alpha", old_alpha.as_str())
        )]
    );
    assert_eq!(
        newest_event(&home, "integration")
            .evidence
            .first()
            .map(String::as_str),
        Some(held.as_str())
    );
}

#[test]
fn adopt_names_a_parent_no_branch_holds_by_its_id_and_one_the_trunk_holds_by_the_trunk() {
    // Given: the cut; alpha landed upstream by a merge commit; alpha and beta
    // each moved on past the release's parent; then the release described
    // by hand with a message that has no block.
    let (lab, home, _consumer) = two_branch_cut();
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));
    lab.publish_pull("feat/alpha", 1);
    lab.merge_pull_with_merge_commit(1);
    extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha two\n");
    extend_branch(&lab, "feat/beta", "beta.txt", "beta two\n");
    lab.jj_work(["describe", "-r", RELEASE, "-m", "Reviewed by hand\n"]);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: alpha's line names the trunk, and beta's its own id.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert_eq!(
        message_of(&lab, RELEASE),
        format!(
            "release: {RELEASE}\n\nparent {} from main@upstream\nparent {} from {}\n\nReviewed by \
             hand\n",
            alpha.as_str(),
            beta.as_str(),
            beta.short()
        )
    );
}

#[test]
fn adopt_of_a_published_writes_described_copy_names_its_false_line_and_has_nothing_to_adopt() {
    // Given: the cut, pushed, then described again by hand with a block whose
    // one line names no parent: a copy of a published write.
    let (lab, home, _consumer) = two_branch_cut();
    lab.push_branch(RELEASE);
    lab.fetch_work();
    let false_line = "parent 1111111111111111111111111111111111111111 from feat/gone";
    let message = format!("release: {RELEASE}\n\n{false_line}");
    lab.jj_work(["describe", "-r", RELEASE, "-m", message.as_str()]);
    let held = commit_at(&lab, RELEASE);
    let before = ledger_entries(&home);

    // When
    let output = adopt(&lab, &home, &[]);

    // Then: nothing to adopt, with the copy's false line named on stderr
    // once; nothing is written.
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert!(
        stdout(&output)
            .contains("re-signed or metaedited (same change, parents and tree); nothing to adopt"),
        "{}",
        text(&output)
    );
    assert_eq!(
        false_lines_named(&output),
        [published_false_line(RELEASE, &held, false_line)],
        "{}",
        text(&output)
    );
    assert_eq!(ledger_entries(&home), before);
    assert_eq!(commit_at(&lab, RELEASE), held);
}
