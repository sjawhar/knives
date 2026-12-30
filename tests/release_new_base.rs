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

/// `cut --new-base WHY --new-base-proof PROOF` with `path` as PATH.
fn cut_on_a_new_base_on_path(
    lab: &Lab,
    home: &tempfile::TempDir,
    path: std::ffi::OsString,
) -> std::process::Output {
    lab::release_command(
        lab,
        home,
        lab::ReleaseOutput::Text,
        &["cut", "--new-base", WHY, "--new-base-proof", PROOF],
    )
    .env("PATH", path)
    .output()
    .expect("run knives release cut --new-base")
}

#[test]
fn a_trunk_advanced_after_the_confirming_pass_read_refuses_a_new_base_record() {
    // A new-base record reads the upstream trunk: the release must stand on
    // a newer upstream commit than the old chain's last record. A plain
    // fetch of a newer trunk made after the confirming pass read the
    // repository is read by the landing's last import, and the record is
    // refused as every other recording verb refuses it (INFRA-10245).
    // Given: a published merge on a new upstream base; and a `jj` that,
    // just before the fourth `jj git import`, fetches a later upstream
    // trunk: knives imports once before the verb, once under the lock
    // before each pass, and once as the write lands.
    let fixture = new_base_lab_leaving_alpha();
    let before = entries(&fixture.home);
    let trunk = commit_at(&fixture.lab, "main@upstream");
    let (_shim, path, fetched) =
        lab::jj_that_acts_before_import(&fixture.lab, 4, "jj git fetch --remote upstream");
    fixture
        .lab
        .advance_upstream_unfetched("a later upstream advance\n");

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base_on_path(&fixture.lab, &fixture.home, path);

    // Then: the fetch ran and the trunk moved; the record refused, naming
    // the trunk, and appended no event.
    let out = both(&refused);
    assert!(fetched.exists(), "the fetch did not run: {out}");
    assert_ne!(commit_at(&fixture.lab, "main@upstream"), trunk, "{out}");
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("main@upstream"), "{out}");
    assert!(out.contains("the fork changed while"), "{out}");
    assert_eq!(entries(&fixture.home), before, "{out}");
}

#[test]
fn a_new_base_record_refuses_a_local_release_branch_behind_its_publish_remote() {
    // A new-base record is a record of the publish remote's commit, so it
    // meets the refusal every fixed-branch cut meets first: where a plain
    // `git push` moved `integration@origin` alone, the local bookmark is a
    // stale composition (INFRA-10245).
    // Given: a published merge on a new upstream base; the publish remote's
    // ref untracked; and N, a newer commit on it, pushed to origin's
    // `integration` with Git alone.
    let fixture = new_base_lab_leaving_alpha();
    let lab = &fixture.lab;
    lab.jj_work(["bookmark", "untrack", "integration@origin"]);
    let newer = CommitId::new(lab::git_output(
        lab.work_path(),
        [
            "commit-tree",
            &format!("{}^{{tree}}", fixture.published.as_str()),
            "-p",
            fixture.published.as_str(),
            "-m",
            "a newer integration, pushed by hand",
        ],
    ));
    let refspec = format!("{}:refs/heads/integration", newer.as_str());
    lab::git_output(
        lab.work_path(),
        ["push", "--quiet", "origin", refspec.as_str()],
    );
    let before = entries(&fixture.home);

    // When: the cut runs with `--new-base`.
    let refused = cut_on_a_new_base(lab, &fixture.home);

    // Then: it refuses before any other check, naming both commits and the
    // move that fixes it, and writes and moves nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "refusing to cut: local integration ({}) is behind integration@origin ({}); run `jj \
             bookmark set integration -r {}` and cut again; nothing was written",
            fixture.published.short(),
            newer.short(),
            newer.short()
        )),
        "{out}"
    );
    assert_eq!(entries(&fixture.home), before, "{out}");
    assert_eq!(commit_at(lab, "integration"), fixture.published, "{out}");
}
