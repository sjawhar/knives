//! `knives release cut --new-base` on a fixed release branch: the record of
//! a release that stands on a newer upstream commit than the last recorded
//! one, which starts the chain of records afresh.
//!
//! The record names the new base, why the chain starts afresh, the proof of
//! what became of the earlier changes, and the last record of the old chain.
//! It holds the release to no member of the old chain, so it is written in
//! the time and size of its own composition. Every other refusal stays: a
//! cut without it is refused as before, and the new way itself is refused
//! unless the release really stands on a newer upstream commit.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/forge_shim.rs"]
mod forge_shim;
#[path = "common/lab.rs"]
mod lab;
#[path = "common/release_forge.rs"]
mod release_forge;

use knives::ids::CommitId;
use lab::{Lab, commit_at, knives_release, ledger_entries as entries, release_test_home};

/// Why the fork left its old upstream base, as the record states it.
const WHY: &str = "the fork moved from upstream 18.18.6 to 19.4.8";
/// Where the proof of the earlier changes lives, as the record links it.
const PROOF: &str = "dispatch://INFRA-8499/artifact/old-line-changes";

/// A home whose registry names `integration` the fixed release branch.
fn fixed_home(lab: &Lab) -> tempfile::TempDir {
    let (home, _consumer) = release_test_home(lab);
    std::fs::remove_file(home.path().join("local-consumer")).expect("remove local consumer");
    let registry = home.path().join("repos.toml");
    let config = std::fs::read_to_string(&registry).expect("read registry");
    std::fs::write(
        &registry,
        format!("{config}release_branch = \"integration\"\n"),
    )
    .expect("configure fixed release branch");
    home
}

fn both(output: &std::process::Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Push `integration` and fetch it back; its published commit.
fn publish(lab: &Lab) -> CommitId {
    lab.push_branch("integration");
    lab.fetch_work();
    let published = commit_at(lab, "integration@origin");
    assert_eq!(commit_at(lab, "integration"), published, "fixture: publish");
    published
}

/// A `record: published` note of `integration` that names `commit` by its
/// full id.
fn note_published(lab: &Lab, home: &tempfile::TempDir, commit: &CommitId) {
    note_on_integration(
        lab,
        home,
        "record: published as v1.0.0-int.1",
        commit.as_str(),
    );
}

/// A note of `integration` with `text` and `evidence`.
fn note_on_integration(lab: &Lab, home: &tempfile::TempDir, text: &str, evidence: &str) {
    let noted = lab::knives(
        lab,
        home,
        &[
            "notch",
            "integration",
            "-m",
            text,
            "--evidence",
            evidence,
            "--repo",
            "demo",
        ],
    );
    assert!(noted.status.success(), "fixture: note: {}", both(&noted));
}

/// `integration` moved to a merge of `parents` made by hand, `edit` run on
/// its working copy first; the working copy off it. Its commit.
fn compose(lab: &Lab, parents: &[&str], edit: impl FnOnce(&std::path::Path)) -> CommitId {
    let mut args = vec!["new"];
    for parent in parents {
        args.extend(["-r", *parent]);
    }
    args.extend(["-m", "integration, composed by hand"]);
    lab::jj_in(lab.work_path(), &args);
    edit(lab.work_path());
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        "@",
        "--allow-backwards",
    ]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, "integration")
}

/// A bookmark `name` at one commit on `base` that adds `file`.
fn commit_on(lab: &Lab, name: &str, base: &str, file: &str) -> CommitId {
    lab.jj_work(["new", "-r", base, "-m", name]);
    std::fs::write(
        lab.work_path().join(file),
        format!("{name} one\n{name} two\n"),
    )
    .expect("write file");
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, name)
}

/// The newest event of `integration`.
fn newest_event(home: &tempfile::TempDir) -> knives::ledger::Entry {
    entries(home)
        .into_iter()
        .rev()
        .find(|entry| entry.subject.as_deref() == Some("integration"))
        .expect("an event of integration")
}

fn records_carrier(event: &knives::ledger::Entry, commit: &CommitId) -> bool {
    event.parents.iter().any(|parent| {
        parent.commit == commit.as_str()
            && parent.branches == ["integration earlier write (carrier, not a member)"]
    })
}

fn records_member(event: &knives::ledger::Entry, commit: &CommitId) -> bool {
    event
        .evidence
        .iter()
        .skip(1)
        .any(|member| member == commit.as_str())
        && !records_carrier(event, commit)
}

/// What [`new_base_lab`] built.
struct NewBaseLab {
    lab: Lab,
    home: tempfile::TempDir,
    /// The first cut, the old chain's one record, published.
    w0: CommitId,
    /// `feat/alpha`, W0's member, on the old upstream base.
    alpha: CommitId,
    /// `feat/line`, the member on the new upstream base.
    line: CommitId,
    /// The published merge of W0 and `feat/line`.
    published: CommitId,
    /// The upstream commit the published merge stands on.
    new_base: CommitId,
    /// The upstream commit W0 stands on.
    old_base: CommitId,
}

/// W0, the first cut of `feat/alpha` (two lines), published; then upstream
/// moves on; `feat/line`, a branch on the upstream trunk's new commit; then
/// `integration` published by hand as a merge of W0 and `feat/line`, with
/// `edit` run on the merge.
fn new_base_lab(edit: impl FnOnce(&std::path::Path)) -> NewBaseLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let alpha = commit_at(&lab, "feat/alpha");
    let w0 = publish(&lab);
    let old_base = commit_at(&lab, "main@upstream");
    lab.advance_upstream("upstream moved on\n");
    let new_base = commit_at(&lab, "main@upstream");
    assert_ne!(old_base, new_base, "fixture: upstream moved");
    let line = commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    compose(&lab, &["integration", "feat/line"], edit);
    let published = publish(&lab);
    NewBaseLab {
        lab,
        home,
        w0,
        alpha,
        line,
        published,
        new_base,
        old_base,
    }
}

/// [`new_base_lab`] whose merge leaves `feat/alpha` behind: its file is
/// gone, as a rebuilt line leaves every old member behind.
fn new_base_lab_leaving_alpha() -> NewBaseLab {
    new_base_lab(|work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
    })
}

/// `cut --new-base WHY --new-base-proof PROOF`.
fn cut_on_a_new_base(lab: &Lab, home: &tempfile::TempDir) -> std::process::Output {
    knives_release(
        lab,
        home,
        &["cut", "--new-base", WHY, "--new-base-proof", PROOF],
    )
}

#[test]
fn an_ordinary_cut_of_a_release_that_left_its_members_behind_is_still_refused() {
    // Given: a published merge on a new upstream base that leaves
    // `feat/alpha`, the one recorded member, behind.
    let fixture = new_base_lab_leaving_alpha();
    let before = entries(&fixture.home).len();

    // When: an ordinary cut runs, with no new-base flag.
    let refused = knives_release(&fixture.lab, &fixture.home, &["cut"]);

    // Then: it is refused, naming the member whose lines are gone, and
    // writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains(fixture.alpha.short()), "{out}");
    assert_eq!(entries(&fixture.home).len(), before, "{out}");
}

#[test]
fn an_ordinary_cut_of_a_release_that_keeps_every_line_is_recorded() {
    // Given (control): the same lab, whose merge keeps every line of
    // `feat/alpha`: the refusal above is the loss, not the new base.
    let fixture = new_base_lab(|_| {});
    let before = entries(&fixture.home).len();

    // When: an ordinary cut runs.
    let cut = knives_release(&fixture.lab, &fixture.home, &["cut"]);

    // Then: it records the published commit.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(0), "{out}");
    assert_eq!(entries(&fixture.home).len(), before + 1, "{out}");
}

#[test]
fn a_new_base_record_names_the_base_the_reason_the_proof_and_the_old_chain() {
    // Given: a published merge on a new upstream base that leaves
    // `feat/alpha` behind, which an ordinary cut refuses.
    let fixture = new_base_lab_leaving_alpha();
    let before = entries(&fixture.home);

    // When: the cut runs with `--new-base`.
    let recorded = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it records the published commit; the event names the new base,
    // the reason, the proof and the old chain's last record; the new line
    // is its member and the old chain's record its carrier; `feat/alpha` is
    // no member of it and no line of it is named lost; and every earlier
    // entry stands as it was.
    let out = both(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    let now = entries(&fixture.home);
    assert_eq!(now.len(), before.len() + 1, "{out}");
    assert_eq!(now[..before.len()], before[..], "the old chain stands");
    let event = newest_event(&fixture.home);
    let text = &event.text;
    assert!(
        text.contains(&format!(
            "starts a new upstream base at {}",
            fixture.new_base.as_str()
        )),
        "{text}"
    );
    assert!(text.contains(WHY), "{text}");
    assert!(text.contains(PROOF), "{text}");
    assert!(
        text.contains("the old chain's last record is integration")
            && text.contains(fixture.w0.short())
            && text.contains(fixture.old_base.short()),
        "{text}"
    );
    assert!(!text.contains("; lost:"), "{text}");
    assert!(records_member(&event, &fixture.line), "{event:?}");
    assert!(records_carrier(&event, &fixture.w0), "{event:?}");
    assert!(!records_member(&event, &fixture.alpha), "{event:?}");
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(fixture.published.as_str()),
        "{event:?}"
    );
}

#[test]
fn a_cut_after_a_new_base_record_holds_the_release_to_the_new_chains_members() {
    // Given: a new-base record, then a published merge on it that loses
    // `line two`, a line of `feat/line`, the new chain's one member.
    let fixture = new_base_lab_leaving_alpha();
    let recorded = cut_on_a_new_base(&fixture.lab, &fixture.home);
    assert_eq!(
        recorded.status.code(),
        Some(0),
        "fixture: the new-base record: {}",
        both(&recorded)
    );
    commit_on(&fixture.lab, "feat/next", "main@upstream", "next.txt");
    compose(&fixture.lab, &["integration", "feat/next"], |work| {
        std::fs::write(work.join("line.txt"), "feat/line one\n").expect("lose line two");
    });
    publish(&fixture.lab);
    let before = entries(&fixture.home).len();

    // When: an ordinary cut runs.
    let refused = knives_release(&fixture.lab, &fixture.home, &["cut"]);

    // Then: the ordinary comparison refuses it, naming the new member's
    // lost line, and writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("line.txt"), "{out}");
    assert!(out.contains(fixture.line.short()), "{out}");
    assert_eq!(entries(&fixture.home).len(), before, "{out}");
}

#[test]
fn a_cut_after_a_new_base_record_records_a_release_that_keeps_every_line() {
    // Given (control): the same, with a merge that keeps every line.
    let fixture = new_base_lab_leaving_alpha();
    let recorded = cut_on_a_new_base(&fixture.lab, &fixture.home);
    assert_eq!(
        recorded.status.code(),
        Some(0),
        "fixture: the new-base record: {}",
        both(&recorded)
    );
    let next = commit_on(&fixture.lab, "feat/next", "main@upstream", "next.txt");
    compose(&fixture.lab, &["integration", "feat/next"], |_| {});
    publish(&fixture.lab);
    let before = entries(&fixture.home).len();

    // When: an ordinary cut runs.
    let cut = knives_release(&fixture.lab, &fixture.home, &["cut"]);

    // Then: it records it, keeping both members of the new chain.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(0), "{out}");
    assert_eq!(entries(&fixture.home).len(), before + 1, "{out}");
    let event = newest_event(&fixture.home);
    assert!(records_member(&event, &next), "{event:?}");
    assert!(
        event.text.contains(fixture.line.short()),
        "the new chain's first member is still held: {}",
        event.text
    );
}

#[test]
fn a_new_base_record_of_a_release_on_the_same_upstream_base_is_refused() {
    // Given: a published merge of W0 and `feat/beta`, both on the upstream
    // commit W0 stands on: no new base at all.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    compose(&lab, &["integration", "feat/beta"], |work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&lab, &home);

    // Then: it is refused, naming the member that stands no higher than
    // the old base and the write that stands there, and writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains("a new base is one the old base is below"),
        "{out}"
    );
    assert!(
        out.contains("member(s) no higher than the old base"),
        "{out}"
    );
    assert!(out.contains(w0.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_without_a_recorded_write_to_leave_is_refused() {
    // Given: `integration` composed and published by hand, with no record
    // of it at all: there is no base to leave.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\n");
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    let home = fixed_home(&lab);
    compose(&lab, &["feat/alpha", "feat/beta"], |_| {});
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&lab, &home);

    // Then: it is refused, and writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("records no write of integration"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn the_new_base_flags_are_one_object_and_each_needs_a_reason_and_a_proof() {
    // Given: the lab of a release that would be recorded on a new base.
    let fixture = new_base_lab_leaving_alpha();
    let before = entries(&fixture.home).len();

    // When and then: each half alone, an empty proof, a reason or a proof
    // that holds the mark a record's parts are joined with, and `--at`
    // beside the pair, are usage errors that write nothing.
    for args in [
        vec!["cut", "--new-base", WHY],
        vec!["cut", "--new-base-proof", PROOF],
        vec!["cut", "--new-base", WHY, "--new-base-proof", "   "],
        vec![
            "cut",
            "--new-base",
            "upstream moved; union: feat/beta",
            "--new-base-proof",
            PROOF,
        ],
        vec![
            "cut",
            "--new-base",
            WHY,
            "--new-base-proof",
            "dispatch://INFRA-8499; recorded: composed outside knives",
        ],
        vec![
            "cut",
            "--new-base",
            WHY,
            "--new-base-proof",
            PROOF,
            "--at",
            "integration@origin",
        ],
    ] {
        let refused = knives_release(&fixture.lab, &fixture.home, &args);
        let out = both(&refused);
        assert_eq!(refused.status.code(), Some(2), "{args:?}: {out}");
        assert_eq!(entries(&fixture.home).len(), before, "{args:?}: {out}");
    }
}

#[test]
fn a_new_base_record_still_refuses_a_line_its_own_member_lost() {
    // Given: a published merge on a new upstream base that leaves
    // `feat/alpha` behind and also loses `line two`, a line of `feat/line`,
    // its own member: the new way is no way past the gate.
    let fixture = new_base_lab(|work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
        std::fs::write(work.join("line.txt"), "feat/line one\n").expect("lose line two");
    });
    let before = entries(&fixture.home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it is refused, naming the member's file, and writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("line.txt"), "{out}");
    assert_eq!(entries(&fixture.home).len(), before, "{out}");
}

#[test]
fn a_cut_after_a_new_base_record_is_not_held_to_a_fix_by_hand_of_the_old_chain() {
    // Given: W0 with a fix by hand, adopted and published; then a release
    // on a new upstream base that leaves `feat/alpha` and the fix behind,
    // which an ordinary cut refuses, naming the fix's file, and which the
    // new way records.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    lab::edit_by_hand(&lab, "integration", &[("hand.txt", "by hand\n")]);
    lab::adopt(&lab, &home, "integration", "a fix by hand");
    publish(&lab);
    lab.advance_upstream("upstream moved on\n");
    commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    compose(&lab, &["integration", "feat/line"], |work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
        std::fs::remove_file(work.join("hand.txt")).expect("leave the fix by hand behind");
    });
    publish(&lab);
    let ordinary = knives_release(&lab, &home, &["cut"]);
    let out = both(&ordinary);
    assert_eq!(ordinary.status.code(), Some(3), "fixture: {out}");
    assert!(out.contains("hand.txt"), "fixture: the fix is held: {out}");
    let recorded = cut_on_a_new_base(&lab, &home);
    assert!(recorded.status.success(), "{}", both(&recorded));

    // When: the next release, which keeps every line of the new chain, is
    // cut the ordinary way.
    commit_on(&lab, "feat/next", "main@upstream", "next.txt");
    compose(&lab, &["integration", "feat/next"], |_| {});
    publish(&lab);
    let cut = knives_release(&lab, &home, &["cut"]);

    // Then: it is recorded, and the old chain's fix holds it to nothing:
    // the new-base record, the newest write, no longer holds that file.
    let out = both(&cut);
    assert!(cut.status.success(), "{out}");
    assert!(!out.contains("hand.txt"), "{out}");
}

#[test]
fn a_new_base_record_of_a_release_with_a_member_on_the_old_base_is_refused() {
    // Given: a published merge of W0, `feat/line` on the new upstream base
    // and `feat/beta` on the old one, which leaves `feat/alpha` behind: one
    // branch on a newer upstream commit does not move the release there.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    let old_base = commit_at(&lab, "main@upstream");
    lab.advance_upstream("upstream moved on\n");
    commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    compose(&lab, &["integration", "feat/line", "feat/beta"], |work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&lab, &home);

    // Then: it is refused, naming the old base, and writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains("refusing to cut integration --new-base"),
        "{out}"
    );
    assert!(out.contains(old_base.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_of_a_release_whose_members_all_moved_is_recorded() {
    // Given (control): the same shape as the refusal above, with
    // `feat/beta` moved onto the new upstream base too: every member of the
    // release stands on it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.advance_upstream("upstream moved on\n");
    let new_base = commit_at(&lab, "main@upstream");
    let line = commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    let beta = commit_on(&lab, "feat/beta", "main@upstream", "beta.txt");
    compose(&lab, &["integration", "feat/line", "feat/beta"], |work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
    });
    publish(&lab);

    // When: the cut runs with `--new-base`.
    let recorded = cut_on_a_new_base(&lab, &home);

    // Then: it is recorded at the base both members stand on, and both are
    // members of the new chain.
    let out = both(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    let event = newest_event(&home);
    assert!(
        event.text.contains(&format!(
            "starts a new upstream base at {}",
            new_base.as_str()
        )),
        "{event:?}"
    );
    assert!(records_member(&event, &line), "{event:?}");
    assert!(records_member(&event, &beta), "{event:?}");
}

#[test]
fn a_new_base_record_reads_the_base_of_a_line_that_merged_an_older_branch() {
    // Given: our own shape: the old chain's record as the carrier and one
    // line head as the only member, whose own history holds `feat/beta`,
    // a branch made on the old upstream base, as the rebuilt line holds
    // every change it took with it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    let old_base = commit_at(&lab, "main@upstream");
    lab.advance_upstream("upstream moved on\n");
    let new_base = commit_at(&lab, "main@upstream");
    commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    // The line takes the older branch in, as a merge inside it.
    lab.jj_work([
        "new",
        "-r",
        "feat/line",
        "-r",
        "feat/beta",
        "-m",
        "feat/line",
    ]);
    lab.jj_work(["bookmark", "set", "feat/line", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let line = commit_at(&lab, "feat/line");
    compose(&lab, &["integration", "feat/line"], |work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
    });
    publish(&lab);
    // Upstream moves on again: the trunk's tip is newer than the commit the
    // line stands on, so a record that named the tip would show.
    lab.advance_upstream("upstream moved on twice\n");
    assert_ne!(
        new_base,
        commit_at(&lab, "main@upstream"),
        "fixture: the trunk is past the line's base"
    );

    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let recorded = cut_on_a_new_base(&lab, &home);

    // Then: it is recorded, and the base it names is the new upstream
    // commit the line stands on, not the old one inside its history. The
    // exit is the one any cut has beside a finding: the plan names the
    // merge inside the line and the trunk the release does not hold yet.
    let out = both(&recorded);
    assert_eq!(recorded.status.code(), Some(1), "{out}");
    assert!(
        out.contains("carries 1 merge commit(s)")
            && out.contains("does not contain the upstream trunk"),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let event = newest_event(&home);
    assert!(
        event.text.contains(&format!(
            "starts a new upstream base at {}",
            new_base.as_str()
        )),
        "{event:?}"
    );
    assert!(
        !event
            .text
            .contains(&format!("new upstream base at {}", old_base.as_str())),
        "{event:?}"
    );
    assert!(records_member(&event, &line), "{event:?}");
}

#[test]
fn a_new_base_record_of_a_release_whose_only_member_the_trunk_holds_is_refused() {
    // Given: a published merge of W0 and an upstream commit itself. That
    // member stands where the trunk stands, and the gate reads no line of
    // its own, so a line of it that the release lost is named nowhere.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.advance_upstream("upstream moved on\n");
    let moved = commit_at(&lab, "main@upstream");
    compose(&lab, &["integration", moved.as_str()], |work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&lab, &home);

    // Then: it is refused, naming that member, and writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("the upstream trunk holds"), "{out}");
    assert!(out.contains(moved.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_of_a_release_with_one_member_the_trunk_holds_is_refused() {
    // Given: the same, with `feat/line` on the new base beside it: one
    // member the trunk holds is enough, however new the others are.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.advance_upstream("upstream moved on\n");
    let moved = commit_at(&lab, "main@upstream");
    commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    compose(
        &lab,
        &["integration", "feat/line", moved.as_str()],
        |work| {
            std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
        },
    );
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&lab, &home);

    // Then: it is refused, naming that member, and writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("the upstream trunk holds"), "{out}");
    assert!(out.contains(moved.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_of_a_release_that_merges_no_earlier_write_is_refused() {
    // Given: a published merge of two branches on the new upstream base
    // and nothing else: the old record is no parent of it, so this
    // repository has no release to read it against, and the merge holds a
    // file that neither member holds.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.advance_upstream("upstream moved on\n");
    commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    commit_on(&lab, "feat/two", "main@upstream", "two.txt");
    compose(&lab, &["feat/line", "feat/two"], |work| {
        std::fs::write(work.join("invented.txt"), "nobody wrote this\n")
            .expect("a file no parent holds");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&lab, &home);

    // Then: it is refused and writes nothing; an ordinary cut of such a
    // release names the file, and this record is no way past that.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("is an earlier recorded write of"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_still_refuses_a_file_that_no_member_explains() {
    // Given: a published release on the new base that merges the old
    // record, and holds a file that no parent and no upstream commit has.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.advance_upstream("upstream moved on\n");
    commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    compose(&lab, &["integration", "feat/line"], |work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
        std::fs::write(work.join("invented.txt"), "nobody wrote this\n")
            .expect("a file no parent holds");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&lab, &home);

    // Then: it is refused, naming the file, and writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("invented.txt"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// What [`unrecorded_tail_lab`] built.
struct TailLab {
    lab: Lab,
    home: tempfile::TempDir,
    /// The first cut, the old chain's one record, published.
    w0: CommitId,
    /// `feat/alpha`, W0's member, on the old upstream base.
    alpha: CommitId,
    /// `feat/beta`, on the old upstream base, which W1 merges.
    beta: CommitId,
    /// The release published by hand on W0 that merges `feat/beta`, which
    /// no event records: the old chain's newest release.
    w1: CommitId,
    /// `feat/line`, the member on the new upstream base.
    line: CommitId,
    /// The published merge of W1 and `feat/line`.
    published: CommitId,
    /// The upstream commit the published merge stands on.
    new_base: CommitId,
    /// The upstream commit W0 and W1 stand on.
    old_base: CommitId,
}

/// The tag on W1 in [`W1Published::Tag`].
const W1_TAG: &str = "v1.0.0-int.1";

/// What says that W1, the old chain's newest release, was published.
#[derive(Clone, Copy)]
enum W1Published {
    /// Nothing does.
    Nothing,
    /// A tag, [`W1_TAG`], and nothing else.
    Tag,
    /// A `record: published` note of `integration` that names W1 by its
    /// full id.
    Note,
    /// A note of `integration` that names W1 by its full id and denies that
    /// it was published ([`DENYING_NOTE`]).
    Denied,
    /// A `record: published` note of `integration` that names W1 by the
    /// first 12 digits of its id alone.
    Prefix,
}

/// The text of [`W1Published::Denied`]: it asks whether W1 was published
/// and says no.
const DENYING_NOTE: &str = "record: published? no, this commit was only a candidate";

/// A parent of the release on the new base that [`tail_lab_merging`]
/// publishes.
#[derive(Clone, Copy)]
enum TailParent {
    /// W0, the old chain's last record.
    W0,
    /// W1, the old chain's newest release.
    W1,
    /// `feat/line`, the member on the new base.
    Line,
}

/// W0, the first cut of `feat/alpha`, published; then W1, a merge of W0 and
/// `feat/beta` published by hand, which no event records, and of which
/// `published` says it was published; then upstream moves on; `feat/line`,
/// a branch on the upstream trunk's new commit; then `integration`
/// published by hand as a merge of W1 and `feat/line` that leaves
/// `feat/alpha` and `feat/beta` behind, with `edit` run on the merge. So
/// the old chain's newest release is published and never recorded, and the
/// release on the new base is a fast-forward of it.
fn unrecorded_tail_lab(published: W1Published, edit: impl FnOnce(&std::path::Path)) -> TailLab {
    tail_lab(published, false, edit)
}

/// [`unrecorded_tail_lab`], where `rewrite_w0` rewrites W0 in its metadata
/// alone after its cut and before its first push
/// (`jj metaedit --update-author-timestamp`): the publish remote holds a
/// standing rewrite of the recorded write, and W1 stands on that rewrite.
/// [`TailLab::w0`] is the recorded write either way.
fn tail_lab(
    published: W1Published,
    rewrite_w0: bool,
    edit: impl FnOnce(&std::path::Path),
) -> TailLab {
    tail_lab_merging(
        published,
        rewrite_w0,
        &[TailParent::W1, TailParent::Line],
        edit,
    )
}

/// [`tail_lab`], where the release on the new base merges `parents`, in
/// that order.
fn tail_lab_merging(
    published: W1Published,
    rewrite_w0: bool,
    parents: &[TailParent],
    edit: impl FnOnce(&std::path::Path),
) -> TailLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let alpha = commit_at(&lab, "feat/alpha");
    let w0 = commit_at(&lab, "integration");
    if rewrite_w0 {
        lab.jj_work(["metaedit", "--update-author-timestamp", "-r", "integration"]);
        assert_ne!(commit_at(&lab, "integration"), w0, "fixture: W0 rewritten");
    }
    let published_w0 = publish(&lab);
    assert_eq!(published_w0 == w0, !rewrite_w0, "fixture: W0 published");
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    let beta = commit_at(&lab, "feat/beta");
    let w1 = compose(&lab, &["integration", "feat/beta"], |_| {});
    assert_eq!(publish(&lab), w1, "fixture: W1 is published");
    match published {
        W1Published::Nothing => {}
        W1Published::Tag => lab.jj_work(["tag", "set", W1_TAG, "-r", w1.as_str()]),
        W1Published::Note => note_published(&lab, &home, &w1),
        W1Published::Denied => note_on_integration(&lab, &home, DENYING_NOTE, w1.as_str()),
        W1Published::Prefix => {
            note_on_integration(&lab, &home, "record: published as v1.0.0-int.1", w1.short());
        }
    }
    let old_base = commit_at(&lab, "main@upstream");
    lab.advance_upstream("upstream moved on\n");
    let new_base = commit_at(&lab, "main@upstream");
    assert_ne!(old_base, new_base, "fixture: upstream moved");
    let line = commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    let parents: Vec<&str> = parents
        .iter()
        .map(|parent| match parent {
            TailParent::W0 => w0.as_str(),
            TailParent::W1 => w1.as_str(),
            TailParent::Line => "feat/line",
        })
        .collect();
    compose(&lab, &parents, |work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
        std::fs::remove_file(work.join("beta.txt")).expect("leave beta.txt behind");
        edit(work);
    });
    let published = publish(&lab);
    TailLab {
        lab,
        home,
        w0,
        alpha,
        beta,
        w1,
        line,
        published,
        new_base,
        old_base,
    }
}

#[test]
fn a_new_base_record_ends_an_old_chain_whose_newest_release_was_never_recorded() {
    // Given: the old chain's newest release W1 is published (a `record:
    // published` note of `integration` names it) and no event records it,
    // and the release on the new base is a fast-forward of W1 that leaves
    // every old member behind.
    let fixture = unrecorded_tail_lab(W1Published::Note, |_| {});
    let before = entries(&fixture.home);

    // When: the cut runs with `--new-base`.
    let recorded = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it records the published commit. The event names the new base,
    // the reason, the proof, the old chain's last record W0, and W1 as the
    // release the old chain ends at, which no event records. W1 is the
    // release's carrier, `feat/line` its one member, and no old member is a
    // member of it or named lost. Every earlier entry stands as it was. The
    // exit is the one any cut has beside a finding: the plan, read before
    // the record, knows no new base and no record of W1, so it names W1 as
    // a parent stacked on a merge, as it names the line of
    // `a_new_base_record_reads_the_base_of_a_line_that_merged_an_older_branch`.
    assert_records_the_end_at_w1(&fixture, &before, &recorded);
}

/// What a record on a new base over `fixture`'s W1 states, `before` the
/// entries it found: exit 1, one event appended and every earlier entry as
/// it was; the new base, the reason, the proof, W0 as the old chain's last
/// record and W1 as its end; W1 a carrier and in no member evidence;
/// `feat/line` a member; no old member a member or lost.
fn assert_records_the_end_at_w1(
    fixture: &TailLab,
    before: &[knives::ledger::Entry],
    recorded: &std::process::Output,
) {
    let out = both(recorded);
    assert_eq!(recorded.status.code(), Some(1), "{out}");
    let now = entries(&fixture.home);
    assert_eq!(now.len(), before.len() + 1, "{out}");
    assert_eq!(now[..before.len()], before[..], "the old chain stands");
    let event = newest_event(&fixture.home);
    let text = &event.text;
    assert!(
        text.contains(&format!(
            "starts a new upstream base at {}",
            fixture.new_base.as_str()
        )),
        "{text}"
    );
    assert!(text.contains(WHY) && text.contains(PROOF), "{text}");
    assert!(
        text.contains("the old chain's last record is integration")
            && text.contains(fixture.w0.short())
            && text.contains(fixture.old_base.short()),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "the old chain ends at {}, which no event records",
            fixture.w1.short()
        )),
        "{text}"
    );
    assert!(!text.contains("; lost:"), "{text}");
    assert!(records_carrier(&event, &fixture.w1), "{event:?}");
    assert!(
        !event
            .evidence
            .iter()
            .skip(1)
            .any(|member| member == fixture.w1.as_str()),
        "W1 is in no member evidence: {event:?}"
    );
    assert!(records_member(&event, &fixture.line), "{event:?}");
    for old in [&fixture.w1, &fixture.alpha, &fixture.beta] {
        assert!(!records_member(&event, old), "{old:?}: {event:?}");
    }
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(fixture.published.as_str()),
        "{event:?}"
    );
    assert!(
        out.contains(&format!("the old chain ends at {}", fixture.w1.short())),
        "the line names the end too: {out}"
    );
}

#[test]
fn a_new_base_record_ends_an_old_chain_on_a_metadata_rewrite_of_its_last_record() {
    // Given: the lab where W0 was rewritten in its metadata alone after its
    // cut and before its first push, so W1, published and noted, stands on
    // the published rewrite of W0 and not on the recorded W0.
    let fixture = tail_lab(W1Published::Note, true, |_| {});
    let before = entries(&fixture.home);

    // When: the cut runs with `--new-base`.
    let recorded = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: W1 still ends the old chain: the rewrite stands for W0.
    assert_records_the_end_at_w1(&fixture, &before, &recorded);
}

/// A record on a new base over the lab where the release merges `order`,
/// W0 among them, and keeps W1's `beta.txt`, W0 rewritten in its metadata
/// alone before its first push where `rewrite_w0` says so: W1 holds W0, so
/// the release's change over W1 is the drift, and W1 is the old chain's end
/// as where the release merges W1 alone.
fn assert_reads_drift_from_the_end(order: &[TailParent], rewrite_w0: bool) {
    // Given: that lab.
    let fixture = tail_lab_merging(W1Published::Note, rewrite_w0, order, |work| {
        std::fs::write(work.join("beta.txt"), "beta one\n").expect("keep W1's beta.txt");
    });
    let before = entries(&fixture.home);

    // When: the cut runs with `--new-base`.
    let recorded = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it records the end at W1, and W0 as a carrier too: `beta.txt`
    // is W1's, no change by hand.
    assert!(!both(&recorded).contains("beta.txt"), "{}", both(&recorded));
    assert_records_the_end_at_w1(&fixture, &before, &recorded);
    let event = newest_event(&fixture.home);
    assert!(records_carrier(&event, &fixture.w0), "{event:?}");
}

#[test]
fn a_new_base_record_over_the_last_record_then_the_end_reads_drift_from_the_end() {
    assert_reads_drift_from_the_end(&[TailParent::W0, TailParent::W1, TailParent::Line], false);
}

#[test]
fn a_new_base_record_over_the_end_then_the_last_record_reads_drift_from_the_end() {
    assert_reads_drift_from_the_end(&[TailParent::W1, TailParent::W0, TailParent::Line], false);
}

#[test]
fn a_new_base_record_over_the_last_record_and_an_end_on_its_unchanged_rewrite_reads_drift_from_the_end()
 {
    // W1 stands on W0 rewritten in its metadata alone, not on W0 itself: the
    // rewrite holds all W0 holds, so W1 holds W0 too.
    assert_reads_drift_from_the_end(&[TailParent::W0, TailParent::W1, TailParent::Line], true);
}

#[test]
fn a_new_base_record_over_an_old_release_nothing_publishes_is_refused() {
    // Given: the same lab, where nothing publishes W1: no tag names it and
    // no `record: published` note names it, so it is no release of the
    // old chain, only a merge on the old base.
    let fixture = unrecorded_tail_lab(W1Published::Nothing, |_| {});
    let before = entries(&fixture.home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it is refused, naming W1 and the note that would publish it,
    // and writes nothing.
    assert_refused_naming_w1_unpublished(&fixture, before, &refused);
}

#[test]
fn a_new_base_record_over_an_old_release_only_a_tag_names_is_refused() {
    // Given: the same lab, where only a tag names W1. A tag is read in this
    // clone and says nothing of the branch: a tag on a branch stacked on
    // the release would read the same.
    let fixture = unrecorded_tail_lab(W1Published::Tag, |_| {});
    let before = entries(&fixture.home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it is refused as where nothing publishes W1, and writes
    // nothing.
    assert_refused_naming_w1_unpublished(&fixture, before, &refused);
}

#[test]
fn a_new_base_record_over_an_old_release_a_note_denies_is_refused() {
    // Given: the same lab, where the one note of `integration` that names
    // W1 asks whether it was published and says no ([`DENYING_NOTE`]): it
    // states no publication.
    let fixture = unrecorded_tail_lab(W1Published::Denied, |_| {});
    let before = entries(&fixture.home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it is refused as where nothing publishes W1, and writes
    // nothing.
    assert_refused_naming_w1_unpublished(&fixture, before, &refused);
}

#[test]
fn a_new_base_record_over_an_old_release_a_note_names_by_a_prefix_is_refused() {
    // Given: the same lab, where the `record: published` note names W1 by
    // the first 12 digits of its id alone: a shorter id may name another
    // commit, one this repository may not even hold.
    let fixture = unrecorded_tail_lab(W1Published::Prefix, |_| {});
    let before = entries(&fixture.home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it is refused as where nothing publishes W1, and writes
    // nothing.
    assert_refused_naming_w1_unpublished(&fixture, before, &refused);
}

/// A `--new-base` refusal of `fixture`'s W1 as a parent that no `record:
/// published` note names by its full id, `before` the number of entries
/// found: it names W1, and the note to write with W1's full id.
fn assert_refused_naming_w1_unpublished(
    fixture: &TailLab,
    before: usize,
    refused: &std::process::Output,
) {
    let out = both(refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains("refusing to cut integration --new-base"),
        "{out}"
    );
    assert!(out.contains(fixture.w1.short()), "{out}");
    assert!(
        out.contains("no `record: published` note of integration names it by its full id"),
        "{out}"
    );
    assert!(out.contains("knives notch integration"), "{out}");
    assert!(
        out.contains(&format!("--evidence {}", fixture.w1.as_str())),
        "{out}"
    );
    assert_eq!(entries(&fixture.home).len(), before, "{out}");
}

#[test]
fn an_ordinary_cut_over_an_old_release_no_event_records_is_still_refused() {
    // Given: the published fast-forward of W1, which no event records.
    let fixture = unrecorded_tail_lab(W1Published::Note, |_| {});
    let before = entries(&fixture.home).len();

    // When: an ordinary cut runs, with no new-base flag.
    let refused = knives_release(&fixture.lab, &fixture.home, &["cut"]);

    // Then: it is refused and writes nothing: only the record of a new
    // base ends the old chain without its records.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(entries(&fixture.home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_over_an_unrecorded_old_release_needs_its_proof_link() {
    // Given: the published fast-forward of W1, which no event records.
    let fixture = unrecorded_tail_lab(W1Published::Note, |_| {});
    let before = entries(&fixture.home).len();

    // When and then: the reason without the proof link, the link without
    // the reason, and an empty link are usage errors that write nothing.
    for args in [
        vec!["cut", "--new-base", WHY],
        vec!["cut", "--new-base-proof", PROOF],
        vec!["cut", "--new-base", WHY, "--new-base-proof", ""],
    ] {
        let refused = knives_release(&fixture.lab, &fixture.home, &args);
        let out = both(&refused);
        assert_eq!(refused.status.code(), Some(2), "{args:?}: {out}");
        assert_eq!(entries(&fixture.home).len(), before, "{args:?}: {out}");
    }
}

#[test]
fn a_new_base_record_over_an_unrecorded_old_release_still_refuses_a_file_no_member_explains() {
    // Given: the published fast-forward of W1 holds a file that no parent
    // and no upstream commit has.
    let fixture = unrecorded_tail_lab(W1Published::Note, |work| {
        std::fs::write(work.join("invented.txt"), "nobody wrote this\n")
            .expect("a file no parent holds");
    });
    let before = entries(&fixture.home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it is refused, naming the file, and writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("invented.txt"), "{out}");
    assert_eq!(entries(&fixture.home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_over_an_unrecorded_old_release_still_refuses_a_member_on_the_old_base() {
    // Given: W1, published and unrecorded; then a release that merges W1,
    // `feat/line` on the new base and `feat/gamma`, a branch still on the
    // old base, and leaves every old member behind.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    let w1 = compose(&lab, &["integration", "feat/beta"], |_| {});
    assert_eq!(publish(&lab), w1, "fixture: W1 is published");
    note_published(&lab, &home, &w1);
    lab.branch("feat/gamma", "gamma.txt", "gamma one\n");
    let gamma = commit_at(&lab, "feat/gamma");
    let old_base = commit_at(&lab, "main@upstream");
    lab.advance_upstream("upstream moved on\n");
    commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    compose(&lab, &["integration", "feat/line", "feat/gamma"], |work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave alpha.txt behind");
        std::fs::remove_file(work.join("beta.txt")).expect("leave beta.txt behind");
    });
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&lab, &home);

    // Then: it is refused, naming `feat/gamma` and the old base, and
    // writes nothing: ending the old chain moves no member onto the new
    // base.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains("member(s) no higher than the old base"),
        "{out}"
    );
    assert!(out.contains(gamma.short()), "{out}");
    assert!(out.contains(old_base.short()), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

/// Upstream merges `commit` into its trunk: a merge of `main@upstream` and
/// `commit`, pushed to upstream's trunk and fetched back. Its commit.
fn upstream_merges(lab: &Lab, commit: &CommitId) -> CommitId {
    lab.jj_work([
        "new",
        "-r",
        "main@upstream",
        "-r",
        commit.as_str(),
        "-m",
        "upstream merges the fork's release",
    ]);
    lab.jj_work(["bookmark", "create", "upstream-merge", "-r", "@"]);
    let merge = commit_at(lab, "upstream-merge");
    lab.jj_work(["bookmark", "delete", "upstream-merge"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let pushed = std::process::Command::new("git")
        .current_dir(lab.work_path())
        .args([
            "push",
            "upstream",
            &format!("{}:refs/heads/main", merge.as_str()),
        ])
        .output()
        .expect("run git push");
    assert!(
        pushed.status.success(),
        "fixture: upstream merges: {}",
        both(&pushed)
    );
    lab.jj_work(["git", "fetch", "--remote", "upstream"]);
    assert_eq!(
        commit_at(lab, "main@upstream"),
        merge,
        "fixture: upstream's trunk is the merge"
    );
    merge
}

#[test]
fn a_new_base_record_reads_a_branch_on_a_trunk_that_merged_the_last_record_as_a_member() {
    // Given: W0, the first cut of `feat/alpha`, published; upstream moves
    // on and merges W0 into its trunk; `feat/line`, a branch on that trunk,
    // so it holds W0 through the trunk alone; then `integration` published
    // as a merge of W0 and `feat/line`.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab.advance_upstream("upstream moved on\n");
    upstream_merges(&lab, &w0);
    let line = commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    compose(&lab, &["integration", "feat/line"], |_| {});
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let recorded = cut_on_a_new_base(&lab, &home);

    // Then: `feat/line` is no release of the old chain, nor a branch
    // stacked on one: it records the release with `feat/line` a member, W0
    // a carrier, and no end of the old chain named.
    let out = both(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let event = newest_event(&home);
    assert!(records_member(&event, &line), "{event:?}");
    assert!(records_carrier(&event, &w0), "{event:?}");
    assert!(
        !event.text.contains("the old chain ends at"),
        "{}",
        event.text
    );
}

/// Which clone rewrites W0 in [`changed_rewrite_lab`].
#[derive(Clone, Copy)]
enum RewrittenIn {
    /// The work checkout, where the cut runs: its operation log records W0'
    /// as W0 rewritten.
    ThisClone,
    /// The lab's second clone, which also makes W1 and pushes it under a
    /// bookmark of its own, so no fetch moves a bookmark of the work
    /// checkout off W0: the work checkout fetches W0' as a parent of W1 and
    /// records no rewrite of W0. A fetch that moved `integration` from W0 to
    /// a commit of its change would record one.
    AnotherClone,
}

/// [`changed_rewrite_lab`]: the lab, its home, and W0, W1 and `feat/line`.
struct ChangedRewrite {
    lab: Lab,
    home: tempfile::TempDir,
    w0: CommitId,
    w1: CommitId,
    line: CommitId,
}

impl ChangedRewrite {
    /// `cut --new-base WHY --new-base-proof PROOF` in the work checkout.
    fn cut_on_a_new_base(&self) -> std::process::Output {
        cut_on_a_new_base(&self.lab, &self.home)
    }
}

/// `integration` moved to W1, a merge of the new trunk and W0' made in
/// `rewritten`, W0' rewritten from the published W0 (its change) to add a
/// file; not yet pushed from the work checkout. W1.
fn release_on_a_changed_rewrite(lab: &Lab, w0: &CommitId, rewritten: RewrittenIn) -> CommitId {
    let squash_into_w0 = [
        "squash",
        "--into",
        w0.as_str(),
        "--use-destination-message",
        "--ignore-immutable",
    ];
    let elsewhere = match rewritten {
        RewrittenIn::ThisClone => {
            lab.jj_work(["new", "-r", w0.as_str(), "-m", "a change by hand"]);
            std::fs::write(lab.work_path().join("rewrite.txt"), "rewritten\n")
                .expect("a file of the rewrite");
            lab.jj_work(squash_into_w0);
            lab.jj_work(["new", "-r", "main@origin"]);
            let rewrite = commit_at(lab, "integration");
            return compose(lab, &["main@upstream", rewrite.as_str()], |_| {});
        }
        RewrittenIn::AnotherClone => &lab.second,
    };
    let upstream = lab.upstream.to_str().expect("utf-8 path");
    lab::jj_in(elsewhere, &["git", "remote", "add", "upstream", upstream]);
    lab::jj_in(elsewhere, &["git", "fetch", "--all-remotes"]);
    let change = ["new", "-r", w0.as_str(), "-m", "a change by hand"];
    lab::jj_in(elsewhere, &change);
    std::fs::write(elsewhere.join("rewrite.txt"), "rewritten elsewhere\n")
        .expect("a file of the rewrite");
    lab::jj_in(elsewhere, &squash_into_w0);
    let message = "integration, composed by hand elsewhere";
    let w1 = ["new", "-r", "main@upstream", "-r", "@-", "-m", message];
    lab::jj_in(elsewhere, &w1);
    lab::jj_in(elsewhere, &["bookmark", "create", "elsewhere", "-r", "@"]);
    let push = [
        "git",
        "push",
        "--remote",
        "origin",
        "--bookmark",
        "elsewhere",
    ];
    lab::jj_in(elsewhere, &push);
    lab.fetch_work();
    let w1 = commit_at(lab, "elsewhere@origin");
    let moved = [
        "bookmark",
        "set",
        "integration",
        "-r",
        w1.as_str(),
        "--allow-backwards",
    ];
    lab.jj_work(moved);
    // W1 is published on `integration` alone, as a release is.
    lab::jj_in(elsewhere, &["bookmark", "delete", "elsewhere"]);
    lab::jj_in(
        elsewhere,
        &["git", "push", "--remote", "origin", "--deleted"],
    );
    w1
}

/// Whether the work checkout's operation log records `rewrite` as `w0`
/// rewritten: `jj evolog` of `rewrite` lists `w0`.
fn records_rewrite(lab: &Lab, rewrite: &CommitId, w0: &CommitId) -> bool {
    let evolog = std::process::Command::new("jj")
        .args([
            "--ignore-working-copy",
            "evolog",
            "--no-graph",
            "-r",
            rewrite.as_str(),
            "-T",
            "commit.commit_id() ++ \" \"",
        ])
        .current_dir(lab.work_path())
        .output()
        .expect("run jj evolog");
    assert!(evolog.status.success(), "fixture: jj evolog: {evolog:?}");
    String::from_utf8_lossy(&evolog.stdout).contains(w0.as_str())
}

/// W0, the first cut of `feat/alpha`, published; upstream moves on; then
/// W0' rewritten from W0 (its change) in `rewritten`, to add a file, a
/// change of its tree no event records, and W1, published by hand as a
/// merge of W0' and the new trunk, which a full-id note names where
/// `published` says so; `feat/line` on the new trunk; then `integration`
/// published as a merge of `parents`, in that order.
fn changed_rewrite_lab(
    published: bool,
    rewritten: RewrittenIn,
    parents: &[TailParent],
) -> ChangedRewrite {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab.advance_upstream("upstream moved on\n");
    let w1 = release_on_a_changed_rewrite(&lab, &w0, rewritten);
    assert_eq!(publish(&lab), w1, "fixture: W1 is published");
    let rewrite = lab::release_parents(&lab, "integration")
        .into_iter()
        .find(|parent| *parent != commit_at(&lab, "main@upstream"))
        .expect("fixture: W1 stands on W0'");
    assert_ne!(rewrite, w0, "fixture: W0 rewritten");
    assert_eq!(
        lab.revision(lab.work_path(), rewrite.as_str(), "change_id"),
        lab.revision(lab.work_path(), w0.as_str(), "change_id"),
        "fixture: W0' is W0's change"
    );
    assert_eq!(
        records_rewrite(&lab, &rewrite, &w0),
        matches!(rewritten, RewrittenIn::ThisClone),
        "fixture: the work checkout records W0' as W0 rewritten only where it rewrote W0"
    );
    if published {
        note_published(&lab, &home, &w1);
    }
    let line = commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    let parents: Vec<&str> = parents
        .iter()
        .map(|parent| match parent {
            TailParent::W0 => w0.as_str(),
            TailParent::W1 => w1.as_str(),
            TailParent::Line => "feat/line",
        })
        .collect();
    compose(&lab, &parents, |_| {});
    publish(&lab);
    ChangedRewrite {
        lab,
        home,
        w0,
        w1,
        line,
    }
}

/// A record on a new base over [`changed_rewrite_lab`] with no note of W1,
/// W0 rewritten in `rewritten`, where the release merges W0, W1 and
/// `feat/line`: W1 holds W0's change though not W0.
fn assert_refuses_an_unnoted_release_on_a_changed_rewrite(rewritten: RewrittenIn) {
    // Given: that lab.
    let fixture = changed_rewrite_lab(
        false,
        rewritten,
        &[TailParent::W0, TailParent::W1, TailParent::Line],
    );
    let before = entries(&fixture.home).len();

    // When: the cut runs with `--new-base`.
    let refused = fixture.cut_on_a_new_base();

    // Then: it is refused, naming W1 and the note with its full id, and
    // writes nothing: W1 is a release of the old chain, or a branch stacked
    // on one.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains("no `record: published` note of integration names it by its full id"),
        "{out}"
    );
    assert!(
        out.contains(&format!("--evidence {}", fixture.w1.as_str())),
        "{out}"
    );
    assert_eq!(entries(&fixture.home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_refuses_an_unnoted_release_on_a_rewrite_that_changed_the_last_record() {
    assert_refuses_an_unnoted_release_on_a_changed_rewrite(RewrittenIn::ThisClone);
}

#[test]
fn a_new_base_record_refuses_an_unnoted_release_on_a_rewrite_another_clone_made() {
    assert_refuses_an_unnoted_release_on_a_changed_rewrite(RewrittenIn::AnotherClone);
}

#[test]
fn a_new_base_record_ends_the_old_chain_at_a_noted_release_on_a_rewrite_another_clone_made() {
    // Given: the lab where another clone rewrote W0 and made W1, a full-id
    // note names W1, and the release merges W1 and `feat/line` alone.
    let fixture = changed_rewrite_lab(
        true,
        RewrittenIn::AnotherClone,
        &[TailParent::W1, TailParent::Line],
    );
    let before = entries(&fixture.home).len();

    // When: the cut runs with `--new-base`.
    let recorded = fixture.cut_on_a_new_base();

    // Then: it records W1 as the old chain's end, a carrier, and
    // `feat/line` as its member.
    let out = both(&recorded);
    assert_eq!(entries(&fixture.home).len(), before + 1, "{out}");
    let event = newest_event(&fixture.home);
    assert!(
        event.text.contains(&format!(
            "the old chain ends at {}, which no event records",
            fixture.w1.short()
        )),
        "{}",
        event.text
    );
    assert!(records_carrier(&event, &fixture.w1), "{event:?}");
    assert!(records_member(&event, &fixture.line), "{event:?}");
}

/// A record on a new base over [`changed_rewrite_lab`] with a noted W1,
/// W0 rewritten in `rewritten`, where the release merges `order`, W0 among
/// them: W1 stands on W0', which changed W0's tree, so W1 does not hold
/// W0, and no one release holds every earlier write the release merges.
fn assert_refused_with_no_end_holding_the_others(rewritten: RewrittenIn, order: &[TailParent]) {
    // Given: that lab.
    let fixture = changed_rewrite_lab(true, rewritten, order);
    let before = entries(&fixture.home).len();

    // When: the cut runs with `--new-base`.
    let refused = fixture.cut_on_a_new_base();

    // Then: it is refused, naming W1 and W0, in either order, and writes
    // nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("no end of the old chain among"), "{out}");
    assert!(
        out.contains(fixture.w1.short()) && out.contains(fixture.w0.short()),
        "{out}"
    );
    assert_eq!(entries(&fixture.home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_refuses_an_end_that_does_not_hold_the_last_record_it_merges() {
    assert_refused_with_no_end_holding_the_others(
        RewrittenIn::ThisClone,
        &[TailParent::W0, TailParent::W1, TailParent::Line],
    );
}

#[test]
fn a_new_base_record_refuses_an_end_that_does_not_hold_the_last_record_it_merges_after_it() {
    assert_refused_with_no_end_holding_the_others(
        RewrittenIn::ThisClone,
        &[TailParent::W1, TailParent::W0, TailParent::Line],
    );
}

#[test]
fn a_new_base_record_refuses_an_end_on_a_rewrite_another_clone_made_beside_the_last_record() {
    assert_refused_with_no_end_holding_the_others(
        RewrittenIn::AnotherClone,
        &[TailParent::W0, TailParent::W1, TailParent::Line],
    );
}

/// Which commit that the adopted last record replaced a test of
/// [`adopted_lab`] builds on.
#[derive(Clone, Copy)]
enum Replaced {
    /// W0, the first cut, a write the ledger records.
    TheRecordedCut,
    /// E1, the first fix by hand, which no event records.
    AnEditNoEventRecords,
}

/// W0, the first cut of `feat/alpha`; then two fixes by hand on it, E1 and
/// E2, and E2 adopted: the adopted commit, L, is the newest recorded write,
/// and W0 and E1 are commits of its change that it replaced, each with
/// another tree, which lacks L's fixes; L published; upstream moves on. The
/// lab, its home, L, and the replaced commit `replaced` names.
fn adopted_lab(replaced: Replaced) -> (Lab, tempfile::TempDir, CommitId, CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let w0 = commit_at(&lab, "integration");
    lab::edit_by_hand(&lab, "integration", &[("hand-one.txt", "by hand\n")]);
    let e1 = commit_at(&lab, "integration");
    lab::edit_by_hand(&lab, "integration", &[("hand-two.txt", "by hand\n")]);
    lab::adopt(&lab, &home, "integration", "two fixes by hand");
    let last = publish(&lab);
    assert!(
        w0 != e1 && e1 != last && w0 != last,
        "fixture: three commits"
    );
    lab.advance_upstream("upstream moved on\n");
    let replaced = match replaced {
        Replaced::TheRecordedCut => w0,
        Replaced::AnEditNoEventRecords => e1,
    };
    (lab, home, last, replaced)
}

/// A record on a new base over [`adopted_lab`], where upstream merged L
/// into its trunk, and the release merges L and `feat/old`, a branch that
/// merges that trunk and the commit `replaced` names: `feat/old` holds L
/// through the trunk alone, and the replaced commit, an older version of L,
/// is no hold on it.
fn assert_reads_a_branch_merging_a_replaced_commit_as_a_member(replaced: Replaced) {
    // Given: that lab.
    let (lab, home, last, old) = adopted_lab(replaced);
    upstream_merges(&lab, &last);
    lab.jj_work([
        "new",
        "-r",
        "main@upstream",
        "-r",
        old.as_str(),
        "-m",
        "feat/old",
    ]);
    std::fs::write(lab.work_path().join("old.txt"), "old one\n").expect("write old.txt");
    lab.jj_work(["bookmark", "create", "feat/old", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let branch = commit_at(&lab, "feat/old");
    compose(&lab, &["integration", "feat/old"], |_| {});
    publish(&lab);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let recorded = cut_on_a_new_base(&lab, &home);

    // Then: it records the release with `feat/old` a member, L a carrier,
    // and no end of the old chain named, as where `feat/old` stands on the
    // trunk alone.
    let out = both(&recorded);
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let event = newest_event(&home);
    assert!(records_member(&event, &branch), "{event:?}");
    assert!(records_carrier(&event, &last), "{event:?}");
    assert!(
        !event.text.contains("the old chain ends at"),
        "{}",
        event.text
    );
}

#[test]
fn a_new_base_record_reads_a_branch_merging_the_cut_an_adopt_replaced_as_a_member() {
    assert_reads_a_branch_merging_a_replaced_commit_as_a_member(Replaced::TheRecordedCut);
}

#[test]
fn a_new_base_record_reads_a_branch_merging_an_edit_an_adopt_replaced_as_a_member() {
    assert_reads_a_branch_merging_a_replaced_commit_as_a_member(Replaced::AnEditNoEventRecords);
}

/// [`adopted_lab`] where W1, published by hand on W0, the cut the adopt
/// replaced, is named by a full-id note; W1 lacks L's fixes; the release
/// merges W1 and `feat/line`, on the new trunk; and `keep-l`, a branch at L
/// pushed to origin, keeps L in every clone of origin. The lab and its home.
fn noted_release_on_the_replaced_cut() -> (Lab, tempfile::TempDir) {
    let (lab, home, last, w0) = adopted_lab(Replaced::TheRecordedCut);
    lab.jj_work(["bookmark", "create", "keep-l", "-r", last.as_str()]);
    lab.push_branch("keep-l");
    lab.jj_work(["new", "-r", w0.as_str(), "-m", "integration, on W0"]);
    std::fs::write(lab.work_path().join("tail.txt"), "tail one\n").expect("write tail.txt");
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        "@",
        "--allow-backwards",
    ]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let w1 = publish(&lab);
    note_published(&lab, &home, &w1);
    commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    compose(&lab, &[w1.as_str(), "feat/line"], |_| {});
    publish(&lab);
    (lab, home)
}

/// What a record on a new base over [`noted_release_on_the_replaced_cut`]
/// does, `before` the entries it found: W1 holds no version of L that has
/// its fixes, so it is no end of the old chain: it is read as a member, and
/// the release then merges no earlier write to read it against, so it is
/// refused; nothing is written.
fn assert_refused_with_no_end(
    refused: &std::process::Output,
    home: &tempfile::TempDir,
    (before, context): (usize, &str),
) {
    let said = both(refused);
    let out = format!("{said}{context}");
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        said.contains("is an earlier recorded write of integration, or a release of it published"),
        "{out}"
    );
    assert!(!said.contains("the old chain ends at"), "{out}");
    assert_eq!(entries(home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_reads_a_noted_release_on_the_cut_an_adopt_replaced_as_no_end() {
    // Given: [`noted_release_on_the_replaced_cut`], in the work checkout,
    // where the adopt ran.
    let (lab, home) = noted_release_on_the_replaced_cut();
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&lab, &home);

    // Then: it is refused, naming no end; nothing is written.
    assert_refused_with_no_end(&refused, &home, (before, ""));
}

#[test]
fn a_new_base_record_reads_a_noted_release_on_the_cut_an_adopt_replaced_as_no_end_in_another_clone()
{
    // Given: [`noted_release_on_the_replaced_cut`], and a clone of origin
    // with its own object store, made after it and synced with the same
    // home: no operation of this clone replaced W0 with L, but the ledger
    // records both as writes of `integration`, of one change.
    let (lab, home) = noted_release_on_the_replaced_cut();
    let before = entries(&home).len();
    let clone = lab::own_store_clone(&lab, "fresh");
    lab::jj_in(&clone, &["bookmark", "track", "integration@origin"]);
    let synced = lab::knives_sync(&lab, &home, &clone);

    // When: the cut runs with `--new-base` in that clone.
    let mut command = lab::release_command(
        &lab,
        &home,
        lab::ReleaseOutput::Text,
        &["cut", "--new-base", WHY, "--new-base-proof", PROOF],
    );
    command.current_dir(&clone);
    let refused = command.output().expect("run knives in the fresh clone");

    // Then: it is refused as in the clone where the adopt ran, naming no
    // end; nothing is written.
    let synced = format!("\nthe clone's sync: {}", both(&synced));
    assert_refused_with_no_end(&refused, &home, (before, &synced));
}

/// W0, the first cut of `feat/alpha`, published; upstream moves on and
/// merges W0 into its trunk at T; then W1, published by hand as a merge of
/// T and `feat/x`, a branch made on W0 itself, so W1 holds W0 through the
/// trunk and apart from it; `published` notes W1 or not; then
/// `integration` published as a merge of W0, W1 and `feat/line`, a branch
/// on T. The lab, its home, W0, W1 and `feat/line`.
fn mixed_tail_lab(published: bool) -> (Lab, tempfile::TempDir, [CommitId; 3]) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab.advance_upstream("upstream moved on\n");
    upstream_merges(&lab, &w0);
    commit_on(&lab, "feat/x", w0.as_str(), "x.txt");
    let w1 = compose(&lab, &["main@upstream", "feat/x"], |_| {});
    assert_eq!(publish(&lab), w1, "fixture: W1 is published");
    if published {
        note_published(&lab, &home, &w1);
    }
    let line = commit_on(&lab, "feat/line", "main@upstream", "line.txt");
    compose(&lab, &[w0.as_str(), w1.as_str(), "feat/line"], |_| {});
    publish(&lab);
    (lab, home, [w0, w1, line])
}

#[test]
fn a_new_base_record_refuses_an_unnoted_release_that_holds_the_last_record_apart_from_the_trunk() {
    // Given: the lab where W1 holds W0 through the trunk and through
    // `feat/x`, a branch of its own made on W0, and no note names W1: it
    // is a release of the old chain or a branch stacked on it, whatever the
    // trunk holds.
    let (lab, home, [_, w1, _]) = mixed_tail_lab(false);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(&lab, &home);

    // Then: it is refused, naming W1 and the note with its full id, and
    // writes nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains(w1.short()), "{out}");
    assert!(
        out.contains("no `record: published` note of integration names it by its full id"),
        "{out}"
    );
    assert!(
        out.contains(&format!("--evidence {}", w1.as_str())),
        "{out}"
    );
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_ends_the_old_chain_at_a_noted_release_that_merged_the_trunk() {
    // Given: the same lab, where a full-id note names W1.
    let (lab, home, [w0, w1, line]) = mixed_tail_lab(true);
    let before = entries(&home).len();

    // When: the cut runs with `--new-base`.
    let recorded = cut_on_a_new_base(&lab, &home);

    // Then: it records W1 as the old chain's end, a carrier, W0 a carrier
    // too, and `feat/line` its member.
    let out = both(&recorded);
    assert_eq!(entries(&home).len(), before + 1, "{out}");
    let event = newest_event(&home);
    assert!(
        event.text.contains(&format!(
            "the old chain ends at {}, which no event records",
            w1.short()
        )),
        "{}",
        event.text
    );
    assert!(records_carrier(&event, &w1), "{event:?}");
    assert!(records_carrier(&event, &w0), "{event:?}");
    assert!(records_member(&event, &line), "{event:?}");
    assert!(!records_member(&event, &w1), "{event:?}");
}

#[test]
fn a_cut_reads_drift_from_the_first_carrier_where_a_rewrite_holds_the_others() {
    // Given: W0, the first cut of `feat/alpha`, and W1, the cut of W0 and
    // `feat/beta`, both recorded and published; then W1' rewritten from W1
    // (its change) to add `unrecorded-carrier.txt`, which no event records;
    // then `integration` published as a merge of W0, W1', W1 and
    // `feat/next`. W1' holds W0 by descent and W1 by its change, but its
    // file is a change by hand nothing explains.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = fixed_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    compose(&lab, &["integration", "feat/beta"], |_| {});
    let w1 = publish(&lab);
    let second = knives_release(&lab, &home, &["cut"]);
    assert_eq!(
        second.status.code(),
        Some(0),
        "fixture: W1's cut: {}",
        both(&second)
    );
    lab.jj_work(["new", "-r", w1.as_str(), "-m", "a change by hand"]);
    std::fs::write(
        lab.work_path().join("unrecorded-carrier.txt"),
        "nobody recorded this\n",
    )
    .expect("a file of the rewrite");
    lab.jj_work([
        "squash",
        "--into",
        w1.as_str(),
        "--use-destination-message",
        "--ignore-immutable",
    ]);
    let rewrite = commit_at(&lab, "integration");
    assert_ne!(rewrite, w1, "fixture: W1 rewritten");
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_on(&lab, "feat/next", "main@origin", "next.txt");
    compose(
        &lab,
        &[w0.as_str(), rewrite.as_str(), w1.as_str(), "feat/next"],
        |_| {},
    );
    publish(&lab);
    let before = entries(&home).len();

    // When: an ordinary cut runs.
    let refused = knives_release(&lab, &home, &["cut"]);

    // Then: it is refused, naming the file, and writes nothing: the drift
    // is read from W0, the first carrier, as before.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("unrecorded-carrier.txt"), "{out}");
    assert_eq!(entries(&home).len(), before, "{out}");
}

#[test]
fn a_cut_after_a_record_that_ended_an_unrecorded_old_release_carries_the_new_members() {
    // Given: the record of the new base over W1, which no event records;
    // then a published merge on it that adds `feat/next` and keeps every
    // line.
    let fixture = unrecorded_tail_lab(W1Published::Note, |_| {});
    let recorded = cut_on_a_new_base(&fixture.lab, &fixture.home);
    assert_eq!(
        recorded.status.code(),
        Some(1),
        "fixture: the new-base record: {}",
        both(&recorded)
    );
    let next = commit_on(&fixture.lab, "feat/next", "main@upstream", "next.txt");
    compose(&fixture.lab, &["integration", "feat/next"], |_| {});
    publish(&fixture.lab);
    let before = entries(&fixture.home).len();

    // When: an ordinary cut runs.
    let cut = knives_release(&fixture.lab, &fixture.home, &["cut"]);

    // Then: it records the release, with `feat/next` as its member and
    // `feat/line` still held; neither W1 nor an old member returns.
    let out = both(&cut);
    assert_eq!(cut.status.code(), Some(0), "{out}");
    assert_eq!(entries(&fixture.home).len(), before + 1, "{out}");
    let event = newest_event(&fixture.home);
    assert!(records_member(&event, &next), "{event:?}");
    assert!(
        event.text.contains(fixture.line.short()),
        "the new chain's first member is still held: {}",
        event.text
    );
    for old in [&fixture.w1, &fixture.alpha, &fixture.beta] {
        assert!(!records_member(&event, old), "{old:?}: {event:?}");
    }
}

#[test]
fn a_cut_after_a_record_that_ended_an_unrecorded_old_release_still_refuses_a_lost_line() {
    // Given: the same record, then a published merge on it that adds
    // `feat/next` and loses `line two`, a line of `feat/line`.
    let fixture = unrecorded_tail_lab(W1Published::Note, |_| {});
    let recorded = cut_on_a_new_base(&fixture.lab, &fixture.home);
    assert_eq!(
        recorded.status.code(),
        Some(1),
        "fixture: the new-base record: {}",
        both(&recorded)
    );
    commit_on(&fixture.lab, "feat/next", "main@upstream", "next.txt");
    compose(&fixture.lab, &["integration", "feat/next"], |work| {
        std::fs::write(work.join("line.txt"), "feat/line one\n").expect("lose line two");
    });
    publish(&fixture.lab);
    let before = entries(&fixture.home).len();

    // When: an ordinary cut runs.
    let refused = knives_release(&fixture.lab, &fixture.home, &["cut"]);

    // Then: it is refused, naming the new member's lost line, and writes
    // nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("line.txt"), "{out}");
    assert!(out.contains(fixture.line.short()), "{out}");
    assert_eq!(entries(&fixture.home).len(), before, "{out}");
}

#[test]
fn a_new_base_record_killed_after_its_cut_ref_push_records_once_when_run_again() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::process::CommandExt as _;

    // Given: the lab of the record that ends the old chain at W1, and a
    // publish remote whose post-receive hook, which runs after the remote
    // took the refs a push names, marks each push of a cut ref
    // and waits for a gate.
    let fixture = unrecorded_tail_lab(W1Published::Note, |_| {});
    let before = entries(&fixture.home);
    let gates = tempfile::tempdir().expect("gate directory");
    let (marker, gate) = (gates.path().join("pushed"), gates.path().join("gate"));
    let hook = fixture.lab.temp_origin().join("hooks").join("post-receive");
    std::fs::create_dir_all(hook.parent().expect("a hook has a directory"))
        .expect("create the remote's hooks directory");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nwhile read old new ref; do\n  case \"$ref\" in\n  refs/knives/cuts/*)\n    \
             : > '{marker}'\n    n=0\n    while [ ! -e '{gate}' ] && [ \"$n\" -lt 12000 ]; do \
             sleep 0.02; n=$((n + 1)); done;;\n  esac\ndone\n",
            marker = marker.display(),
            gate = gate.display(),
        ),
    )
    .expect("write the post-receive hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
        .expect("make the hook executable");

    // When: the cut with `--new-base` runs, in a process group of its own,
    // and is killed with SIGKILL once the remote holds its cut ref and
    // before it returns from that push, so before it appends its event.
    let mut command = lab::release_command(
        &fixture.lab,
        &fixture.home,
        lab::ReleaseOutput::Text,
        &["cut", "--new-base", WHY, "--new-base-proof", PROOF],
    );
    command
        .process_group(0)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().expect("spawn the cut");
    let mut reached = false;
    for _ in 0..12_000 {
        if marker.exists() {
            reached = true;
            break;
        }
        if child.try_wait().expect("poll the cut").is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if !reached {
        let _ = child.kill();
        let output = child.wait_with_output().expect("collect the cut");
        panic!("the cut never pushed its cut ref: {}", both(&output));
    }
    let group = rustix::process::Pid::from_child(&child);
    rustix::process::kill_process_group(group, rustix::process::Signal::KILL)
        .expect("kill the cut's process group");
    let killed = child.wait_with_output().expect("collect the killed cut");
    std::fs::write(&gate, "").expect("open the gate");
    std::fs::remove_file(&hook).expect("remove the post-receive hook");
    let reference = format!("refs/knives/cuts/{}", fixture.published.as_str());
    let mut held = String::new();
    for _ in 0..12_000 {
        let listed = lab::git_output(
            &fixture.lab.temp_origin(),
            ["for-each-ref", "--format=%(objectname)", reference.as_str()],
        );
        if !listed.trim().is_empty() {
            held = listed.trim().to_owned();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // Then: the kill left the remote holding the cut ref at the published
    // commit and the ledger as it was: the orphan cut ref.
    assert_eq!(
        killed.status.code(),
        None,
        "the cut died by the signal: {}",
        both(&killed)
    );
    assert_eq!(
        held,
        fixture.published.as_str(),
        "the remote holds the cut ref"
    );
    assert_eq!(
        entries(&fixture.home),
        before,
        "the killed cut appended nothing"
    );

    // When: the same cut runs again.
    let again = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it records the release once, as the cut that was never killed
    // records it.
    assert_records_the_end_at_w1(&fixture, &before, &again);

    // When: the same cut runs a third time.
    let third = cut_on_a_new_base(&fixture.lab, &fixture.home);

    // Then: it writes no second event.
    assert_eq!(
        entries(&fixture.home).len(),
        before.len() + 1,
        "{}",
        both(&third)
    );
}
