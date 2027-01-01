//! `knives release cut --allow-loss REASON --expect PACKET`: the cut refuses
//! unless the losses and the composition it found are exactly the approved
//! packet's, compared inside the command before its first write.
//!
//! The packet comes from the review that approved the loss. Each loss record
//! holds knives' native values: the member charged and its listing write, the
//! path, kind, line and text of `own_lines::Lost`, the release that lost it
//! and the fix by hand it belongs to. The first pass compares before the
//! write's root ref is made; a mismatch there writes nothing at all. The
//! second pass compares again: a mismatch there is the drift refusal every
//! recording command gives, after the push it already made.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use std::path::{Path, PathBuf};

use knives::ids::CommitId;
use lab::{Lab, commit_at, knives_release, ledger_entries};
use serde_json::{Value, json};

/// The reason every cut here gives `--allow-loss`.
const REASON: &str = "review: the approved losses";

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
fn compose(lab: &Lab, parents: &[&str], edit: impl FnOnce(&Path)) -> CommitId {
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

/// A bookmark `name` at one commit on the trunk that adds each of `files`.
fn branch_with(lab: &Lab, name: &str, files: &[(&str, &str)]) -> CommitId {
    lab.jj_work(["new", "-r", "main@origin", "-m", name]);
    for (file, content) in files {
        std::fs::write(lab.work_path().join(file), content).expect("write a member's file");
    }
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, name)
}

/// What [`fixed_lab`] built: the fixed release branch `integration`.
struct FixedLab {
    lab: Lab,
    home: tempfile::TempDir,
    /// W0, the first cut of `feat/alpha`, published.
    w0: CommitId,
    alpha: CommitId,
    beta: CommitId,
    /// The publish remote's commit of `integration`, a merge of W0 and
    /// `feat/beta` made by hand, which the next plain cut records.
    published: CommitId,
}

impl FixedLab {
    /// `knives release cut` with `args` after it.
    fn cut(&self, args: &[&str]) -> std::process::Output {
        let mut all = vec!["cut"];
        all.extend_from_slice(args);
        knives_release(&self.lab, &self.home, &all)
    }

    /// `cut --allow-loss REASON --expect PACKET`, the packet written first.
    fn cut_expecting(&self, packet: &Value) -> std::process::Output {
        let path = write_packet(&self.lab, packet);
        self.cut(&["--allow-loss", REASON, "--expect", path_text(&path)])
    }

    /// The packet that approves exactly what the cut finds: `feat/alpha`'s
    /// lines `lost`, each lost in the published commit, read against W0.
    fn packet(&self, lost: &[(u32, &str)]) -> Value {
        let w0 = write_value("integration", "cut", &self.w0);
        let losses: Vec<Value> = lost
            .iter()
            .map(|(line, text)| {
                loss(
                    &member_value("feat/alpha", &self.alpha),
                    &w0,
                    ("alpha.txt", "added", Some(*line), Some(text)),
                    Some(&self.published),
                )
            })
            .collect();
        packet(
            ("integration", Some(&self.published)),
            &json!({
                "members": [
                    member_value("feat/beta", &self.beta),
                    member_value("feat/alpha", &self.alpha),
                ],
                "carriers": [{ "commit": self.w0.as_str() }],
                "read_against": w0,
            }),
            &losses,
        )
    }

    /// Whether nothing of the record of the published commit was written:
    /// no event records it, no root ref keeps it here, and the publish
    /// remote holds no ref of it.
    fn wrote_nothing(&self, before: usize) -> bool {
        ledger_entries(&self.home).len() == before
            && !records(&self.home, &self.published)
            && root_ref(self.lab.work_path(), &self.published).is_none()
            && root_ref(&self.lab.temp_origin(), &self.published).is_none()
    }
}

/// W0, the first cut of `feat/alpha` holding `alpha`, published; then
/// `feat/beta`; then `integration` published by hand as a merge of W0 and
/// `feat/beta`, `edit` run on the merge.
fn fixed_lab(alpha: &str, edit: impl FnOnce(&Path)) -> FixedLab {
    fixed_lab_with(alpha, |_| (), edit)
}

/// [`fixed_lab`] with `between` run after `feat/beta` is made and before
/// the merge is composed.
fn fixed_lab_with(alpha: &str, between: impl FnOnce(&Lab), edit: impl FnOnce(&Path)) -> FixedLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", alpha);
    let home = lab::fixed_home(&lab, "integration");
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    between(&lab);
    compose(&lab, &["integration", "feat/beta"], edit);
    let published = publish(&lab);
    FixedLab {
        alpha: commit_at(&lab, "feat/alpha"),
        beta: commit_at(&lab, "feat/beta"),
        lab,
        home,
        w0,
        published,
    }
}

/// [`fixed_lab`] of `feat/alpha` holding three lines, whose merge keeps
/// only the first: the cut finds lines 2 and 3 lost.
fn two_lost_lines() -> FixedLab {
    fixed_lab("alpha one\nalpha two\nalpha three\n", |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("lose two lines");
    })
}

/// The two lines [`two_lost_lines`] loses, as the packet states them.
const TWO_LINES: [(u32, &str); 2] = [(2, "alpha two"), (3, "alpha three")];

fn member_value(name: &str, commit: &CommitId) -> Value {
    json!({ "name": name, "commit": commit.as_str() })
}

fn write_value(release: &str, kind: &str, commit: &CommitId) -> Value {
    json!({ "release": release, "kind": kind, "commit": commit.as_str() })
}

/// One loss record of multiplicity 1, with no fix by hand.
fn loss(
    member: &Value,
    listing: &Value,
    (path, kind, line, text): (&str, &str, Option<u32>, Option<&str>),
    lost_in: Option<&CommitId>,
) -> Value {
    json!({
        "member": member,
        "listing_write": listing,
        "path": path,
        "kind": kind,
        "line": line,
        "text": text,
        "lost_in": lost_in.map(CommitId::as_str),
        "fix": null,
        "multiplicity": 1,
    })
}

fn packet(
    (name, commit): (&str, Option<&CommitId>),
    composition: &Value,
    losses: &[Value],
) -> Value {
    json!({
        "release": { "name": name, "commit": commit.map(CommitId::as_str) },
        "composition": composition,
        "losses": losses,
        "approved_by": {
            "approver": "the release owner",
            "approval": "dispatch://INFRA-10264/approval",
        },
    })
}

/// Write `packet` to a new file in the lab; its path.
fn write_packet(lab: &Lab, packet: &Value) -> PathBuf {
    let text = serde_json::to_string_pretty(packet).expect("serialize the packet");
    write_packet_text(lab, text.as_bytes())
}

/// Write `bytes` as a packet file in the lab; its path.
fn write_packet_text(lab: &Lab, bytes: &[u8]) -> PathBuf {
    let file = tempfile::Builder::new()
        .prefix("packet-")
        .suffix(".json")
        .tempfile_in(lab.temp_path())
        .expect("create a packet file");
    std::fs::write(file.path(), bytes).expect("write the packet");
    let (_, path) = file.keep().expect("keep the packet file");
    path
}

fn path_text(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 packet path")
}

/// The commit `refs/knives/cuts/<commit>` names in the git repository at
/// `repository`, or `None` where no such ref exists.
fn root_ref(repository: &Path, commit: &CommitId) -> Option<String> {
    let reference = format!("refs/knives/cuts/{}", commit.as_str());
    let listed = lab::git_output(
        repository,
        ["for-each-ref", "--format=%(refname) %(objectname)"],
    );
    listed.lines().find_map(|line| {
        let (name, object) = line.split_once(' ')?;
        (name == reference).then(|| object.to_owned())
    })
}

/// Whether an event of the ledger records `commit` as its write.
fn records(home: &tempfile::TempDir, commit: &CommitId) -> bool {
    ledger_entries(home).iter().any(|event| {
        event.kind.is_event() && event.evidence.first().map(String::as_str) == Some(commit.as_str())
    })
}

/// The newest event, which must record `commit`.
fn event_recording(home: &tempfile::TempDir, commit: &CommitId) -> knives::ledger::Entry {
    let event = ledger_entries(home).pop().expect("an event");
    assert_eq!(
        event.evidence.first().map(String::as_str),
        Some(commit.as_str()),
        "{event:?}"
    );
    event
}

fn records_cut(output: &std::process::Output, home: &tempfile::TempDir, commit: &CommitId) {
    let out = both(output);
    assert_eq!(output.status.code(), Some(0), "{out}");
    assert!(records(home, commit), "{out}");
}

/// The refusal of a first-pass mismatch, naming `difference`.
fn refused_naming(output: &std::process::Output, difference: &str) -> String {
    let out = both(output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains("demo: refusing to cut integration: what it found is not the approved packet"),
        "{out}"
    );
    assert!(out.contains(difference), "{difference}\n{out}");
    assert!(out.contains("nothing was written"), "{out}");
    out
}

#[test]
fn a_stable_extra_loss_the_packet_does_not_hold_refuses_and_writes_nothing() {
    // Given: a published merge that loses lines 2 and 3 of `feat/alpha`,
    // and a packet that approves line 2 alone.
    let fixture = two_lost_lines();
    let before = ledger_entries(&fixture.home).len();
    let approved = fixture.packet(&TWO_LINES[..1]);

    // When: the cut runs with the packet.
    let refused = fixture.cut_expecting(&approved);

    // Then: it refuses in its first pass, naming line 3, which the packet
    // does not hold, and writes nothing: no event, no root ref, no push.
    refused_naming(&refused, "it finds a loss the packet does not hold");
    assert!(both(&refused).contains("alpha.txt:3"), "{}", both(&refused));
    assert!(fixture.wrote_nothing(before), "{}", both(&refused));

    // When (control): the packet that approves both lines.
    let recorded = fixture.cut_expecting(&fixture.packet(&TWO_LINES));

    // Then: the same cut records the published commit.
    records_cut(&recorded, &fixture.home, &fixture.published);
}

#[test]
fn a_changed_composition_whose_rows_are_the_same_refuses() {
    // Given: `feat/beta` described again before the merge is composed, so
    // the release merges its new commit under the same name and content;
    // and a packet that approves the same lost line, the same rows, with
    // the composition the review saw: `feat/beta` at its old commit.
    let mut old_beta = None;
    let fixture = fixed_lab_with(
        "alpha one\nalpha two\n",
        |lab| {
            old_beta = Some(commit_at(lab, "feat/beta"));
            lab.jj_work(["describe", "feat/beta", "-m", "feat/beta, described again"]);
        },
        |work| std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("lose a line"),
    );
    let old_beta = old_beta.expect("fixture: the old commit of feat/beta");
    assert_ne!(old_beta, fixture.beta, "fixture: feat/beta was rewritten");
    let before = ledger_entries(&fixture.home).len();
    let mut approved = fixture.packet(&[(2, "alpha two")]);
    approved["composition"]["members"][0] = member_value("feat/beta", &old_beta);

    // When: the cut runs with the packet.
    let refused = fixture.cut_expecting(&approved);

    // Then: it refuses, naming the member the packet does not hold, and
    // writes nothing.
    refused_naming(&refused, "which the packet's composition does not hold");
    assert!(
        both(&refused).contains(fixture.beta.as_str()),
        "{}",
        both(&refused)
    );
    assert!(fixture.wrote_nothing(before), "{}", both(&refused));

    // When (control): the packet with the composition the cut finds.
    let recorded = fixture.cut_expecting(&fixture.packet(&[(2, "alpha two")]));

    // Then: it records.
    records_cut(&recorded, &fixture.home, &fixture.published);
}

#[test]
fn zero_findings_with_a_packet_that_holds_records_refuses() {
    // Given: a published merge that keeps every line, and a packet that
    // approves a lost line.
    let fixture = fixed_lab("alpha one\nalpha two\n", |_| {});
    let before = ledger_entries(&fixture.home).len();
    let approved = fixture.packet(&[(2, "alpha two")]);

    // When: the cut runs with `--allow-loss` and the packet.
    let refused = fixture.cut_expecting(&approved);

    // Then: it refuses, as a run that finds no loss matches no packet, and
    // writes nothing.
    refused_naming(&refused, "it finds no loss at all");
    assert!(fixture.wrote_nothing(before), "{}", both(&refused));

    // When (control): the same cut with `--allow-loss` and no packet.
    let recorded = fixture.cut(&["--allow-loss", REASON]);

    // Then: it records: the packet alone refused it.
    records_cut(&recorded, &fixture.home, &fixture.published);
}

#[test]
fn a_second_pass_that_differs_after_a_matching_first_pass_refuses_with_the_drift_wording() {
    // Given: a packet that matches the first pass exactly, and a publish
    // remote whose pre-receive hook, before it takes the cut's root ref,
    // deletes the bookmark `feat/alpha`, so the second pass names the
    // member charged by its commit alone.
    let fixture = two_lost_lines();
    let before = ledger_entries(&fixture.home);
    let marker = fixture.lab.temp_path().join("hook-deleted-feat-alpha");
    let _hook = lab::take_knives_refs_after(
        &fixture.lab.temp_origin(),
        &lab::jj_once_from_hook(
            fixture.lab.work_path(),
            &marker,
            "bookmark delete feat/alpha",
        ),
    );

    // When: the cut runs with the packet.
    let refused = fixture.cut_expecting(&fixture.packet(&TWO_LINES));

    // Then: the first pass matched and pushed; the second refuses with the
    // drift wording, naming the comparison; the root ref is here and on
    // the publish remote; no event is appended; and the note reports the
    // push as a write that no event records.
    let out = both(&refused);
    assert!(marker.is_file(), "the first pass reached the push: {out}");
    assert_eq!(refused.status.code(), Some(3), "{out}");
    let published = &fixture.published;
    let reference = format!("refs/knives/cuts/{}", published.as_str());
    for expected in [
        format!(
            "demo: cut wrote nothing: the fork changed while {} was pushed to origin as \
             {reference}: ",
            published.short()
        ),
        "the comparison with the approved packet changed".to_owned(),
        "this command moved no bookmark and appended no event".to_owned(),
        format!(
            "origin keeps {reference} as a write that no event records, which no reader takes \
             for a recorded write"
        ),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }
    assert_eq!(ledger_entries(&fixture.home), before, "{out}");
    assert_eq!(
        root_ref(fixture.lab.work_path(), published).as_deref(),
        Some(published.as_str()),
        "{out}"
    );
    assert_eq!(
        root_ref(&fixture.lab.temp_origin(), published).as_deref(),
        Some(published.as_str()),
        "{out}"
    );
}

#[test]
fn a_first_pass_mismatch_makes_no_root_ref_pushes_nothing_and_appends_no_event() {
    // Given: a packet whose one record names the wrong release that lost
    // the line, and a publish remote whose hook marks any push of a
    // `refs/knives/*` ref.
    let fixture = two_lost_lines();
    let before = ledger_entries(&fixture.home);
    let mut approved = fixture.packet(&TWO_LINES);
    approved["losses"][1]["lost_in"] = json!(fixture.w0.as_str());
    let marker = fixture.lab.temp_path().join("hook-saw-a-push");
    let _hook = lab::take_knives_refs_after(
        &fixture.lab.temp_origin(),
        &format!("  touch '{}'", marker.display()),
    );

    // When: the cut runs with the packet.
    let refused = fixture.cut_expecting(&approved);

    // Then: it refuses, naming the record; no root ref is anywhere, the
    // remote saw no push, and no event is appended.
    let out = refused_naming(&refused, "it finds a loss the packet does not hold");
    assert!(!marker.exists(), "no push reached the remote: {out}");
    assert_eq!(ledger_entries(&fixture.home), before, "{out}");
    assert_eq!(
        root_ref(fixture.lab.work_path(), &fixture.published),
        None,
        "{out}"
    );
    assert_eq!(
        root_ref(&fixture.lab.temp_origin(), &fixture.published),
        None,
        "{out}"
    );
}

/// `text` with each of `ids`, full then short, and the change id after
/// `(change `, replaced by a name: an event of one lab read as another's.
fn normalized(text: &str, ids: &[(&CommitId, &str)]) -> String {
    let mut text = text.to_owned();
    for (commit, name) in ids {
        text = text.replace(commit.as_str(), name);
        text = text.replace(commit.short(), name);
    }
    if let Some(start) = text.find("(change ") {
        let from = start + "(change ".len();
        if let Some(length) = text[from..].find(')') {
            text.replace_range(from..from + length, "CHANGE");
        }
    }
    text
}

/// The newest event of `fixture`, every part of it normalized.
fn normalized_event(fixture: &FixedLab) -> Vec<String> {
    let ids = [
        (&fixture.w0, "W0"),
        (&fixture.alpha, "ALPHA"),
        (&fixture.beta, "BETA"),
        (&fixture.published, "PUBLISHED"),
    ];
    let event = event_recording(&fixture.home, &fixture.published);
    let mut parts = vec![normalized(&event.text, &ids)];
    parts.extend(event.evidence.iter().map(|sha| normalized(sha, &ids)));
    parts.extend(
        event
            .parents
            .iter()
            .map(|parent| normalized(&format!("{} {:?}", parent.commit, parent.branches), &ids)),
    );
    parts.extend(
        event
            .loss_references
            .iter()
            .map(|sha| normalized(sha, &ids)),
    );
    parts
}

#[test]
fn a_run_whose_findings_match_the_packet_records_as_before() {
    // Given: two labs built alike, each a published merge that loses lines
    // 2 and 3 of `feat/alpha`.
    let expecting = two_lost_lines();
    let plain = two_lost_lines();

    // When: one cut runs with the packet that approves exactly those two
    // lines, the other with `--allow-loss` alone, as before.
    let recorded = expecting.cut_expecting(&expecting.packet(&TWO_LINES));
    let before = plain.cut(&["--allow-loss", REASON]);

    // Then: both record with the same exit, and their events are the same,
    // each lab's commits named alike; the root ref of the one checked is
    // here and on the publish remote.
    let out = both(&recorded);
    assert_eq!(
        recorded.status.code(),
        before.status.code(),
        "{out}\n{}",
        both(&before)
    );
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    let event = normalized_event(&expecting);
    assert_eq!(event, normalized_event(&plain), "{out}");
    assert!(
        event[0].contains("; lost: alpha.txt:2, alpha.txt:3 ("),
        "{event:?}"
    );
    let published = &expecting.published;
    for repository in [expecting.lab.work_path(), &expecting.lab.temp_origin()] {
        assert_eq!(
            root_ref(repository, published).as_deref(),
            Some(published.as_str()),
            "{out}"
        );
    }
}

#[test]
fn expect_without_allow_loss_is_a_usage_error() {
    // Given: a published merge that loses a line, and its packet.
    let fixture = fixed_lab("alpha one\nalpha two\n", |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("lose a line");
    });
    let before = ledger_entries(&fixture.home).len();
    let path = write_packet(&fixture.lab, &fixture.packet(&[(2, "alpha two")]));

    // When: the cut runs with `--expect` and no `--allow-loss`.
    let refused = fixture.cut(&["--expect", path_text(&path)]);

    // Then: it is a usage error that names `--allow-loss`, and writes
    // nothing.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(2), "{out}");
    assert!(out.contains("--allow-loss <REASON>"), "{out}");
    assert!(fixture.wrote_nothing(before), "{out}");

    // When (control): the same with `--allow-loss`.
    let recorded = fixture.cut(&["--allow-loss", REASON, "--expect", path_text(&path)]);

    // Then: it records.
    records_cut(&recorded, &fixture.home, &fixture.published);
}

/// Replace the one place `from` appears in `text` with `to`.
fn replaced_once(text: &str, from: &str, to: &str) -> String {
    assert_eq!(
        text.matches(from).count(),
        1,
        "fixture: {from} once in {text}"
    );
    text.replacen(from, to, 1)
}

/// Each packet [`an_unreadable_packet_refuses_and_writes_nothing`] gives,
/// with what it holds wrong: each a change of the valid `packet`'s compact
/// text.
fn unreadable_packets(fixture: &FixedLab, packet: &Value) -> Vec<(&'static str, Vec<u8>)> {
    let text = serde_json::to_string(packet).expect("serialize the packet");
    let alpha = fixture.alpha.as_str();
    let mut without_lost_in = packet.clone();
    without_lost_in["losses"][0]
        .as_object_mut()
        .expect("a record")
        .remove("lost_in");
    let mut without_commit = packet.clone();
    without_commit["release"]
        .as_object_mut()
        .expect("the release")
        .remove("commit");
    let mut twice = packet.clone();
    let record = twice["losses"][0].clone();
    twice["losses"].as_array_mut().expect("losses").push(record);
    let mut empty = packet.clone();
    empty["losses"] = json!([]);
    vec![
        ("not JSON", b"{ \"release\": ".to_vec()),
        ("not UTF-8", [b"{\"release\":\"\xff\"}".as_slice()].concat()),
        (
            "a duplicate key at the top",
            replaced_once(&text, "\"approved_by\":", "\"losses\":[],\"approved_by\":").into_bytes(),
        ),
        (
            "a duplicate key in a record",
            replaced_once(
                &text,
                "\"path\":\"alpha.txt\"",
                "\"path\":\"alpha.txt\",\"path\":\"alpha.txt\"",
            )
            .into_bytes(),
        ),
        (
            "an unknown field",
            replaced_once(&text, "\"path\":", "\"note\":\"x\",\"path\":").into_bytes(),
        ),
        (
            "a missing field",
            serde_json::to_vec(&without_lost_in).expect("serialize"),
        ),
        (
            "a missing nullable field",
            serde_json::to_vec(&without_commit).expect("serialize"),
        ),
        (
            "a short commit id",
            text.replace(alpha, &alpha[..12]).into_bytes(),
        ),
        (
            "an uppercase commit id",
            text.replace(alpha, &alpha.to_ascii_uppercase())
                .into_bytes(),
        ),
        (
            "two records of one identity",
            serde_json::to_vec(&twice).expect("serialize"),
        ),
        (
            "an empty losses array",
            serde_json::to_vec(&empty).expect("serialize"),
        ),
        (
            "an integer with a fraction",
            replaced_once(&text, "\"multiplicity\":1", "\"multiplicity\":1.0").into_bytes(),
        ),
        (
            "an integer with an exponent",
            replaced_once(&text, "\"line\":2", "\"line\":2e0").into_bytes(),
        ),
        (
            "a zero multiplicity",
            replaced_once(&text, "\"multiplicity\":1", "\"multiplicity\":0").into_bytes(),
        ),
        (
            "an integer above 4294967295",
            replaced_once(&text, "\"line\":2", "\"line\":4294967296").into_bytes(),
        ),
        (
            "a value of the wrong type",
            replaced_once(&text, "\"line\":2", "\"line\":\"2\"").into_bytes(),
        ),
        (
            "an unknown kind",
            replaced_once(&text, "\"kind\":\"added\"", "\"kind\":\"lost\"").into_bytes(),
        ),
    ]
}

#[test]
fn an_unreadable_packet_refuses_and_writes_nothing() {
    // Given: a published merge that loses a line, and the packet that
    // approves it exactly.
    let fixture = fixed_lab("alpha one\nalpha two\n", |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("lose a line");
    });
    let before = ledger_entries(&fixture.home).len();
    let approved = fixture.packet(&[(2, "alpha two")]);
    let missing = fixture.lab.temp_path().join("no-such-packet.json");
    let mut cases = vec![("a file that does not exist", missing)];
    for (what, bytes) in unreadable_packets(&fixture, &approved) {
        cases.push((what, write_packet_text(&fixture.lab, &bytes)));
    }

    for (what, path) in &cases {
        // When: the cut runs with the packet that holds this fault.
        let refused = fixture.cut(&["--allow-loss", REASON, "--expect", path_text(path)]);

        // Then: it refuses, calling the packet unreadable, and writes
        // nothing.
        let out = both(&refused);
        assert_eq!(refused.status.code(), Some(3), "{what}: {out}");
        assert!(
            out.contains("demo: refusing to cut integration: the approved packet"),
            "{what}: {out}"
        );
        assert!(out.contains("is unreadable: "), "{what}: {out}");
        assert!(fixture.wrote_nothing(before), "{what}: {out}");
    }

    // When (control): the packet without a fault.
    let recorded = fixture.cut_expecting(&approved);

    // Then: it records.
    records_cut(&recorded, &fixture.home, &fixture.published);
}

/// What [`new_base_lab`] built.
struct NewBaseLab {
    fixture: FixedLab,
    /// `feat/line`, the member on the new upstream base.
    line: CommitId,
}

/// W0, the first cut of `feat/alpha`, published; upstream moves on;
/// `feat/line` on the new upstream commit, adding two lines; then
/// `integration` published by hand as a merge of W0 and `feat/line` that
/// leaves `feat/alpha` behind and replaces both lines of `feat/line`.
fn new_base_lab() -> NewBaseLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    let home = lab::fixed_home(&lab, "integration");
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab.advance_upstream("upstream moved on\n");
    lab.jj_work(["new", "-r", "main@upstream", "-m", "feat/line"]);
    std::fs::write(lab.work_path().join("line.txt"), "line one\nline two\n").expect("write");
    lab.jj_work(["bookmark", "create", "feat/line", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let line = commit_at(&lab, "feat/line");
    compose(&lab, &["integration", "feat/line"], |work| {
        std::fs::remove_file(work.join("alpha.txt")).expect("leave feat/alpha behind");
        std::fs::write(work.join("line.txt"), "replaced\n").expect("lose both lines");
    });
    let published = publish(&lab);
    NewBaseLab {
        fixture: FixedLab {
            alpha: commit_at(&lab, "feat/alpha"),
            beta: line.clone(),
            lab,
            home,
            w0,
            published,
        },
        line,
    }
}

impl NewBaseLab {
    /// The packet of the new-base record that loses `lost` of `feat/line`:
    /// no write lists the member, and no record is read against.
    fn packet(&self, lost: &[(u32, &str)]) -> Value {
        let fixture = &self.fixture;
        let losses: Vec<Value> = lost
            .iter()
            .map(|(line, text)| {
                loss(
                    &member_value("feat/line", &self.line),
                    &Value::Null,
                    ("line.txt", "added", Some(*line), Some(text)),
                    Some(&fixture.published),
                )
            })
            .collect();
        packet(
            ("integration", Some(&fixture.published)),
            &json!({
                "members": [member_value("feat/line", &self.line)],
                "carriers": [{ "commit": fixture.w0.as_str() }],
                "read_against": null,
            }),
            &losses,
        )
    }

    fn cut(&self, packet: &Value) -> std::process::Output {
        let path = write_packet(&self.fixture.lab, packet);
        self.fixture.cut(&[
            "--new-base",
            "the fork moved to a new upstream base",
            "--new-base-proof",
            "dispatch://INFRA-10264/proof",
            "--allow-loss",
            REASON,
            "--expect",
            path_text(&path),
        ])
    }
}

#[test]
fn a_new_base_cut_compares_the_losses_the_audit_of_its_own_parents_finds() {
    // Given: a published merge on a new upstream base that loses both
    // lines of `feat/line`, its own member, which the audit of its parents
    // finds; and a packet that approves line 2 alone.
    let new_base = new_base_lab();
    let fixture = &new_base.fixture;
    let before = ledger_entries(&fixture.home).len();

    // When: the new-base cut runs with that packet.
    let refused = new_base.cut(&new_base.packet(&[(2, "line two")]));

    // Then: it refuses, naming line 1, and writes nothing.
    refused_naming(&refused, "it finds a loss the packet does not hold");
    assert!(both(&refused).contains("line.txt:1"), "{}", both(&refused));
    assert!(fixture.wrote_nothing(before), "{}", both(&refused));

    // When: the packet that approves both lines.
    let recorded = new_base.cut(&new_base.packet(&[(1, "line one"), (2, "line two")]));

    // Then: it records the new base, with both lines lost.
    records_cut(&recorded, &fixture.home, &fixture.published);
    let event = event_recording(&fixture.home, &fixture.published);
    assert!(
        event.text.contains("; starts a new upstream base at "),
        "{event:?}"
    );
    assert!(
        event.text.contains("; lost: line.txt:1, line.txt:2 ("),
        "{event:?}"
    );
}

#[test]
fn a_new_base_refusal_with_json_reports_the_losses_the_audit_of_its_own_parents_finds() {
    // Given: a published merge on a new upstream base that loses both
    // lines of `feat/line`, its own member, which the audit of its parents
    // finds, with no record held to read the release against.
    let new_base = new_base_lab();
    let fixture = &new_base.fixture;
    let before = ledger_entries(&fixture.home).len();

    // When: the new-base cut runs with `--json` and no `--allow-loss`.
    let refused = lab::release_command(
        &fixture.lab,
        &fixture.home,
        lab::ReleaseOutput::Json,
        &[
            "cut",
            "--new-base",
            "the fork moved to a new upstream base",
            "--new-base-proof",
            "dispatch://INFRA-10264/proof",
        ],
    )
    .output()
    .expect("run knives --json release cut --new-base");

    // Then: the audit's refusal is on standard error, nothing is written,
    // and standard output is the findings report: the packet of both lost
    // lines, `approved_by` null.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(fixture.wrote_nothing(before), "{out}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("--allow-loss <reason>"), "{out}");
    let report: Value = serde_json::from_slice(&refused.stdout)
        .unwrap_or_else(|error| panic!("one JSON object on standard output: {error}\n{out}"));
    let mut expected = new_base.packet(&[(1, "line one"), (2, "line two")]);
    expected["approved_by"] = Value::Null;
    assert_eq!(report, expected, "{out}");

    // When: the report with only `approved_by` filled in is the packet.
    let mut approved = report;
    approved["approved_by"] = approval();
    let recorded = new_base.cut(&approved);

    // Then: it records the new base.
    records_cut(&recorded, &fixture.home, &fixture.published);
}

#[test]
fn a_record_of_multiplicity_two_refuses_a_run_that_finds_it_once() {
    // Given: a published merge that loses line 2 of `feat/alpha` once, and
    // a packet whose one record of that line has multiplicity 2.
    let fixture = fixed_lab("alpha one\nalpha two\n", |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("lose a line");
    });
    let before = ledger_entries(&fixture.home).len();
    let mut approved = fixture.packet(&[(2, "alpha two")]);
    approved["losses"][0]["multiplicity"] = json!(2);

    // When: the cut runs with it.
    let refused = fixture.cut_expecting(&approved);

    // Then: it refuses, naming the count, and writes nothing.
    refused_naming(
        &refused,
        "it finds 1 of a loss whose multiplicity in the packet is 2",
    );
    assert!(fixture.wrote_nothing(before), "{}", both(&refused));

    // When (control): multiplicity 1.
    let recorded = fixture.cut_expecting(&fixture.packet(&[(2, "alpha two")]));

    // Then: it records.
    records_cut(&recorded, &fixture.home, &fixture.published);
}

#[test]
fn a_line_with_a_tab_matches_only_its_native_text() {
    // Given: a published merge that loses `alpha<TAB>two`, and a packet
    // that states that line as knives prints it, U+FFFD for the tab.
    let fixture = fixed_lab("alpha one\nalpha\ttwo\n", |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("lose a line");
    });
    let before = ledger_entries(&fixture.home).len();
    let printed = fixture.packet(&[(2, "alpha\u{fffd}two")]);

    // When: the cut runs with it.
    let refused = fixture.cut_expecting(&printed);

    // Then: it refuses, and writes nothing.
    refused_naming(&refused, "it finds a loss the packet does not hold");
    assert!(fixture.wrote_nothing(before), "{}", both(&refused));

    // When: the packet holds the line's native text, with the tab.
    let recorded = fixture.cut_expecting(&fixture.packet(&[(2, "alpha\ttwo")]));

    // Then: it records.
    records_cut(&recorded, &fixture.home, &fixture.published);
}

/// Lowercase hexadecimal of `bytes`.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// knives' digest of `text`'s non-blank lines (`own_lines::non_blank_digest`):
/// SHA-256 over each line without its line ending, its length first as an
/// eight-byte big-endian number.
fn non_blank_digest(text: &str) -> String {
    use sha2::Digest as _;
    let mut hash = sha2::Sha256::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        hash.update(
            u64::try_from(line.len())
                .expect("a short line")
                .to_be_bytes(),
        );
        hash.update(line.as_bytes());
    }
    hex(&hash.finalize())
}

#[test]
fn an_added_file_changed_record_holds_the_non_blank_digest_not_a_file_hash() {
    // Given: `feat/alpha` adds `a.txt` and `f.txt`; the published merge
    // loses line 2 of `a.txt` and holds `f.txt` changed, which the cut
    // finds as an added file changed; and a packet that gives `f.txt` the
    // SHA-256 of the release file's bytes.
    let lab = Lab::new();
    let alpha = branch_with(
        &lab,
        "feat/alpha",
        &[("a.txt", "one\ntwo\n"), ("f.txt", "a\nc\n")],
    );
    let home = lab::fixed_home(&lab, "integration");
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    let held = "a\nb\nc\n";
    compose(&lab, &["integration", "feat/beta"], |work| {
        std::fs::write(work.join("a.txt"), "one\n").expect("lose a line");
        std::fs::write(work.join("f.txt"), held).expect("change the added file");
    });
    let published = publish(&lab);
    let fixture = FixedLab {
        beta: commit_at(&lab, "feat/beta"),
        lab,
        home,
        w0,
        alpha,
        published,
    };
    let before = ledger_entries(&fixture.home).len();
    let packet_with = |digest: &str| {
        let mut packet = fixture.packet(&[(2, "two")]);
        packet["losses"][0]["path"] = json!("a.txt");
        let mut changed = packet["losses"][0].clone();
        changed["path"] = json!("f.txt");
        changed["kind"] = json!("added-file-changed");
        changed["line"] = Value::Null;
        changed["text"] = json!(digest);
        packet["losses"]
            .as_array_mut()
            .expect("losses")
            .push(changed);
        packet
    };
    let file_hash = {
        use sha2::Digest as _;
        hex(&sha2::Sha256::digest(held.as_bytes()))
    };
    assert_ne!(
        file_hash,
        non_blank_digest(held),
        "fixture: two different digests"
    );

    // When: the cut runs with that packet.
    let refused = fixture.cut_expecting(&packet_with(&file_hash));

    // Then: it refuses, and writes nothing.
    refused_naming(&refused, "it finds a loss the packet does not hold");
    assert!(fixture.wrote_nothing(before), "{}", both(&refused));

    // When: the packet gives knives' digest of the non-blank lines.
    let recorded = fixture.cut_expecting(&packet_with(&non_blank_digest(held)));

    // Then: it records.
    records_cut(&recorded, &fixture.home, &fixture.published);
}

/// What [`dated_lab`] built.
struct DatedLab {
    lab: Lab,
    home: tempfile::TempDir,
    /// The first cut, `release/2026-08-04`.
    first: CommitId,
    /// `feat/alpha`'s old tip, which the first cut merged.
    old: CommitId,
    /// `feat/alpha`'s new tip, on the old one, which rewrites `alpha two`.
    new: CommitId,
    beta: CommitId,
}

/// `release/2026-08-04`, a cut of `feat/alpha` (`alpha one`, `alpha two`)
/// and `feat/beta`; `drop feat/alpha`; then `feat/alpha` moved to a commit
/// on its old tip that rewrites `alpha two`, and `include feat/alpha`. The
/// next cut builds its commit, and loses `alpha two` of the old tip.
fn dated_lab() -> DatedLab {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = lab::release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let first = commit_at(&lab, "release/2026-08-04");
    let old = commit_at(&lab, "feat/alpha");
    let dropped = knives_release(&lab, &home, &["drop", "feat/alpha", "--why", "reworked"]);
    assert!(
        dropped.status.success(),
        "fixture: drop: {}",
        both(&dropped)
    );
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n");
    let included = knives_release(&lab, &home, &["include", "feat/alpha"]);
    assert!(
        included.status.success(),
        "fixture: include: {}",
        both(&included)
    );
    DatedLab {
        new: commit_at(&lab, "feat/alpha"),
        beta: commit_at(&lab, "feat/beta"),
        lab,
        home,
        first,
        old,
    }
}

impl DatedLab {
    /// The packet of the next cut, which builds its commit: no commit, the
    /// two member parents, the first cut read against, and `alpha two` of
    /// the old tip lost in the cut itself.
    fn packet(&self, alpha: &CommitId) -> Value {
        let first = write_value("release/2026-08-04", "cut", &self.first);
        packet(
            ("release/2026-08-05", None),
            &json!({
                "members": [
                    member_value("feat/beta", &self.beta),
                    member_value("feat/alpha", alpha),
                ],
                "carriers": [],
                "read_against": first,
            }),
            &[loss(
                &member_value(self.old.short(), &self.old),
                &first,
                ("alpha.txt", "added", Some(2), Some("alpha two")),
                None,
            )],
        )
    }

    fn cut(&self, packet: &Value) -> std::process::Output {
        let path = write_packet(&self.lab, packet);
        knives_release(
            &self.lab,
            &self.home,
            &[
                "cut",
                "release/2026-08-05",
                "--allow-loss",
                REASON,
                "--expect",
                path_text(&path),
            ],
        )
    }

    fn cut_exists(&self) -> bool {
        knives::jj::Repo::open(self.lab.work_path())
            .expect("open the work checkout")
            .resolve_commit("release/2026-08-05")
            .is_ok()
    }
}

#[test]
fn a_cut_that_builds_its_commit_compares_its_composition() {
    // Given: a cut that builds its commit, and a packet whose composition
    // names `feat/alpha` at its old tip, not the new one it merges.
    let fixture = dated_lab();
    let before = ledger_entries(&fixture.home).len();

    // When: the cut runs with that packet.
    let refused = fixture.cut(&fixture.packet(&fixture.old));

    // Then: it refuses, naming the member, and writes nothing: no release,
    // no root ref, no event.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(
            "demo: refusing to cut release/2026-08-05: what it found is not the approved packet"
        ),
        "{out}"
    );
    assert!(
        out.contains("which the packet's composition does not hold"),
        "{out}"
    );
    assert!(out.contains(fixture.new.as_str()), "{out}");
    assert!(!fixture.cut_exists(), "{out}");
    assert_eq!(ledger_entries(&fixture.home).len(), before, "{out}");
    let listed = lab::git_output(
        &fixture.lab.temp_origin(),
        ["for-each-ref", "refs/knives/cuts/"],
    );
    assert_eq!(
        listed.lines().count(),
        1,
        "only the first cut's root: {listed}\n{out}"
    );

    // When: the packet whose composition is the cut's, its commit null.
    let recorded = fixture.cut(&fixture.packet(&fixture.new));

    // Then: it builds and records the cut, with the line lost.
    let out = both(&recorded);
    assert_eq!(recorded.status.code(), Some(0), "{out}");
    assert!(fixture.cut_exists(), "{out}");
    let event = ledger_entries(&fixture.home)
        .pop()
        .expect("the cut's event");
    assert!(
        event.text.starts_with("cut release/2026-08-05 as "),
        "{event:?}"
    );
    assert!(event.text.contains("; lost: alpha.txt:2 ("), "{event:?}");
}

#[test]
fn a_fixed_cut_of_the_published_commit_needs_that_commit_named() {
    // Given: a published merge that loses a line, recorded by a plain cut,
    // which records the publish remote's commit.
    let fixture = fixed_lab("alpha one\nalpha two\n", |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("lose a line");
    });
    let before = ledger_entries(&fixture.home).len();

    // When: the packet's release commit names another commit, then null.
    for (commit, difference) in [
        (
            json!(fixture.w0.as_str()),
            format!("the packet's release commit is {}", fixture.w0.as_str()),
        ),
        (
            Value::Null,
            "the packet's release commit is null, and it records the existing commit".to_owned(),
        ),
    ] {
        let mut approved = fixture.packet(&[(2, "alpha two")]);
        approved["release"]["commit"] = commit;
        let refused = fixture.cut_expecting(&approved);

        // Then: each refuses, naming the commit, and writes nothing.
        refused_naming(&refused, &difference);
        assert!(fixture.wrote_nothing(before), "{}", both(&refused));
    }

    // When (control): the published commit.
    let recorded = fixture.cut_expecting(&fixture.packet(&[(2, "alpha two")]));

    // Then: it records.
    records_cut(&recorded, &fixture.home, &fixture.published);
}

/// The approval a reviewer puts in a findings report's `approved_by`.
fn approval() -> Value {
    json!({
        "approver": "the release owner",
        "approval": "dispatch://INFRA-10264/approval",
    })
}

/// [`two_lost_lines`] with a third member in W0, `feat/gamma`, which adds
/// `gamma.txt`; the merge grows that file by hand and keeps each line of
/// it, so the cut cannot read the member there: it records `feat/gamma`
/// unverified, its carry check inconclusive. Its commit.
fn two_lost_lines_and_an_unverified_member() -> (FixedLab, CommitId) {
    let lab = Lab::new();
    lab.branch(
        "feat/alpha",
        "alpha.txt",
        "alpha one\nalpha two\nalpha three\n",
    );
    lab.branch("feat/gamma", "gamma.txt", "gamma one\n");
    let home = lab::fixed_home(&lab, "integration");
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        first.status.success(),
        "fixture: first cut: {}",
        both(&first)
    );
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    compose(&lab, &["integration", "feat/beta"], |work| {
        std::fs::write(work.join("alpha.txt"), "alpha one\n").expect("lose two lines");
        std::fs::write(work.join("gamma.txt"), "gamma one\ngamma grown\n")
            .expect("grow gamma's file");
    });
    let published = publish(&lab);
    let gamma = commit_at(&lab, "feat/gamma");
    let fixture = FixedLab {
        alpha: commit_at(&lab, "feat/alpha"),
        beta: commit_at(&lab, "feat/beta"),
        lab,
        home,
        w0,
        published,
    };
    (fixture, gamma)
}

/// The commits of `members`, a JSON array of `{name, commit}`, sorted.
fn member_commits(members: &Value) -> Vec<String> {
    let mut commits: Vec<String> = members
        .as_array()
        .expect("an array of members")
        .iter()
        .map(|member| member["commit"].as_str().expect("a commit").to_owned())
        .collect();
    commits.sort();
    commits
}

#[test]
fn a_refusal_for_losses_with_json_reports_them_as_a_packet_that_lacks_only_its_approval() {
    // Given: a published merge of W0 and `feat/beta` that loses lines 2 and
    // 3 of `feat/alpha`, a member the cut keeps though it is no parent of
    // the merge, and grows the file of `feat/gamma`, which the cut records
    // unverified.
    let (fixture, gamma) = two_lost_lines_and_an_unverified_member();
    let before = ledger_entries(&fixture.home).len();
    let parents = lab::git_output(
        fixture.lab.work_path(),
        [
            "rev-list",
            "--parents",
            "-n",
            "1",
            fixture.published.as_str(),
        ],
    );
    for member in [&fixture.alpha, &gamma] {
        assert!(
            !parents.contains(member.as_str()),
            "fixture: {member} is no parent of the merge: {parents}"
        );
    }
    assert!(
        parents.contains(fixture.beta.as_str()),
        "fixture: feat/beta is a parent of the merge: {parents}"
    );

    // When: the cut runs with `--json` and no `--allow-loss`.
    let refused = lab::release_command(
        &fixture.lab,
        &fixture.home,
        lab::ReleaseOutput::Json,
        &["cut"],
    )
    .output()
    .expect("run knives --json release cut");

    // Then: it refuses in its first pass and writes nothing; the refusal's
    // own words are on standard error; standard output is one JSON object,
    // the packet form with each loss once with its count, the direct, the
    // unverified and the kept member, and `approved_by` null: the packet
    // that approves exactly these findings, unapproved.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(fixture.wrote_nothing(before), "{out}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("--allow-loss <reason>"), "{out}");
    assert!(stderr.contains("carry check inconclusive"), "{out}");
    let report: Value = serde_json::from_slice(&refused.stdout)
        .unwrap_or_else(|error| panic!("one JSON object on standard output: {error}\n{out}"));
    let members = &report["composition"]["members"];
    let mut named = members.as_array().expect("the report's members").clone();
    named.sort_by_key(ToString::to_string);
    let mut want = vec![
        member_value("feat/beta", &fixture.beta),
        member_value("feat/gamma", &gamma),
        member_value("feat/alpha", &fixture.alpha),
    ];
    want.sort_by_key(ToString::to_string);
    assert_eq!(
        named, want,
        "the direct, unverified and kept members: {out}"
    );
    let mut expected = fixture.packet(&TWO_LINES);
    expected["composition"]["members"] = members.clone();
    expected["approved_by"] = Value::Null;
    assert_eq!(report, expected, "{out}");
    for loss in report["losses"].as_array().expect("the report's losses") {
        assert_eq!(
            loss["member"]["name"], "feat/alpha",
            "a loss's member has its recorded name, not the label `name@short id`: {out}"
        );
    }

    // When: the raw report is the packet, from the same initial state.
    let raw = fixture.cut_expecting(&report);

    // Then: it refuses, as its `approved_by` is null, and writes nothing.
    let out = both(&raw);
    assert_eq!(raw.status.code(), Some(3), "{out}");
    assert!(out.contains("is unreadable: "), "{out}");
    assert!(out.contains("approved_by is null"), "{out}");
    assert!(fixture.wrote_nothing(before), "{out}");

    // When: the report with `approved_by` filled in and one of the two
    // losses taken out.
    let mut fewer = report.clone();
    fewer["approved_by"] = approval();
    fewer["losses"]
        .as_array_mut()
        .expect("the report's losses")
        .remove(1);
    let refused = fixture.cut_expecting(&fewer);

    // Then: it refuses, naming the loss the packet does not hold, and
    // writes nothing.
    refused_naming(&refused, "it finds a loss the packet does not hold");
    assert!(both(&refused).contains("alpha.txt:3"), "{}", both(&refused));
    assert!(fixture.wrote_nothing(before), "{}", both(&refused));

    // When: the report with only `approved_by` filled in.
    let mut approved = report.clone();
    approved["approved_by"] = approval();
    let recorded = fixture.cut_expecting(&approved);

    // Then: it records, with findings (exit 1) for the unverified member;
    // the event's members, its evidence after the commit, are exactly the
    // report's, and it records `feat/gamma` unverified.
    let out = both(&recorded);
    assert_eq!(recorded.status.code(), Some(1), "{out}");
    let event = event_recording(&fixture.home, &fixture.published);
    let mut evidence: Vec<String> = event.evidence.iter().skip(1).cloned().collect();
    evidence.sort();
    assert_eq!(member_commits(members), evidence, "{event:?}\n{out}");
    assert!(event.text.contains("unverified: "), "{event:?}");
}

/// `home`'s one ledger entry with its evidence changed by `change`.
fn edit_evidence(home: &tempfile::TempDir, change: impl FnOnce(&mut Vec<String>)) {
    let ledger = lab::ledger_path(home.path());
    let entries: Vec<PathBuf> = std::fs::read_dir(&ledger)
        .expect("read the ledger")
        .map(|entry| entry.expect("a ledger entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .collect();
    assert_eq!(entries.len(), 1, "fixture: one ledger entry: {entries:?}");
    let text = std::fs::read_to_string(&entries[0]).expect("read the entry");
    let line = text
        .lines()
        .find(|line| line.starts_with("evidence = "))
        .expect("the entry's evidence");
    let mut evidence: Vec<String> =
        serde_json::from_str(&line["evidence = ".len()..]).expect("the evidence, a list");
    change(&mut evidence);
    let changed = format!(
        "evidence = {}",
        serde_json::to_string(&evidence).expect("the evidence")
    );
    std::fs::write(&entries[0], text.replacen(line, &changed, 1)).expect("write the entry");
}

#[test]
fn a_report_names_each_member_once_by_its_full_id_and_says_each_named_by_its_short_id() {
    // Given: the record the cut is read against holds `feat/alpha`, which
    // the cut keeps, by a short id and again by its full id; and no
    // branch holds `feat/alpha` any more.
    let fixture = two_lost_lines();
    let alpha = fixture.alpha.as_str().to_owned();
    edit_evidence(&fixture.home, |evidence| {
        let full = evidence.pop().expect("the evidence's last member");
        assert_eq!(full, alpha, "fixture: feat/alpha is W0's last member");
        evidence.push(full[..12].to_owned());
        evidence.push(full);
    });
    fixture.lab.jj_work(["bookmark", "delete", "feat/alpha"]);
    let before = ledger_entries(&fixture.home).len();

    // When: the cut runs with `--json` and no `--allow-loss`.
    let refused = lab::release_command(
        &fixture.lab,
        &fixture.home,
        lab::ReleaseOutput::Json,
        &["cut"],
    )
    .output()
    .expect("run knives --json release cut");

    // Then: the report names `feat/alpha` once, by its full id and its
    // short id as its name, in `members` and in each loss, and says on
    // standard error, once, that no branch holds it.
    let out = both(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(fixture.wrote_nothing(before), "{out}");
    let report: Value = serde_json::from_slice(&refused.stdout)
        .unwrap_or_else(|error| panic!("one JSON object on standard output: {error}\n{out}"));
    let short = fixture.alpha.short();
    let mut want = vec![
        member_value("feat/beta", &fixture.beta),
        member_value(short, &fixture.alpha),
    ];
    want.sort_by_key(ToString::to_string);
    let mut named = report["composition"]["members"]
        .as_array()
        .expect("the report's members")
        .clone();
    named.sort_by_key(ToString::to_string);
    assert_eq!(named, want, "each member once, by its full id: {out}");
    for loss in report["losses"].as_array().expect("the report's losses") {
        assert_eq!(loss["member"], member_value(short, &fixture.alpha), "{out}");
    }
    let stderr = String::from_utf8_lossy(&refused.stderr);
    let line = format!(
        "demo: the cut event records the member {}, which no branch and no trunk holds, so its \
         name here is its short id {short}",
        fixture.alpha.as_str()
    );
    assert_eq!(stderr.matches(&line).count(), 1, "{out}");

    // When: the report with only `approved_by` filled in is the packet.
    let mut approved = report;
    approved["approved_by"] = approval();
    let recorded = fixture.cut_expecting(&approved);

    // Then: it matches and records; with findings (exit 1), as the
    // changed record leaves the composition unchecked.
    let out = both(&recorded);
    assert_eq!(recorded.status.code(), Some(1), "{out}");
    assert!(
        out.contains("--expect: what the cut found is exactly the approved packet"),
        "{out}"
    );
    assert!(records(&fixture.home, &fixture.published), "{out}");
}

/// The Git objects and the stored jj operations of `lab`'s checkout.
fn stored(lab: &Lab) -> (Vec<String>, Vec<String>) {
    let objects = lab::git_output(
        lab.work_path(),
        [
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ],
    );
    let mut operations: Vec<String> =
        std::fs::read_dir(lab.work_path().join(".jj/repo/op_store/operations"))
            .expect("read the stored operations")
            .map(|entry| {
                entry
                    .expect("a stored operation")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
    operations.sort();
    (objects.lines().map(str::to_owned).collect(), operations)
}

#[test]
fn a_refused_cut_that_builds_its_commit_stores_no_operation_and_stages_nothing() {
    // Given: a cut that builds its commit and loses a line.
    let fixture = dated_lab();
    let (objects, operations) = stored(&fixture.lab);
    assert!(!operations.is_empty(), "fixture: jj stores operations here");

    // When: the cut refuses for the loss with neither `--allow-loss` nor
    // `--json`, as it always did.
    let plain = knives_release(&fixture.lab, &fixture.home, &["cut", "release/2026-08-05"]);
    assert_eq!(plain.status.code(), Some(3), "{}", both(&plain));
    let (after_plain, unchanged) = stored(&fixture.lab);
    assert_eq!(unchanged, operations, "{}", both(&plain));
    let plain_added = after_plain.len() - objects.len();

    // When: it refuses for the loss with `--json`, which reports it; and
    // with a packet whose composition is not the cut's.
    let reported = lab::release_command(
        &fixture.lab,
        &fixture.home,
        lab::ReleaseOutput::Json,
        &["cut", "release/2026-08-05"],
    )
    .output()
    .expect("run knives --json release cut");
    let (after_report, after_report_operations) = stored(&fixture.lab);
    let mismatch = fixture.cut(&fixture.packet(&fixture.old));
    let (after_mismatch, after_mismatch_operations) = stored(&fixture.lab);

    // Then: each refuses and stores no jj operation, and adds no more Git
    // objects than the refusal that knives always made: the candidate its
    // checks build, never a staged cut.
    assert_eq!(reported.status.code(), Some(3), "{}", both(&reported));
    serde_json::from_slice::<Value>(&reported.stdout)
        .unwrap_or_else(|error| panic!("the report: {error}\n{}", both(&reported)));
    assert_eq!(after_report_operations, operations, "{}", both(&reported));
    assert!(
        after_report.len() - after_plain.len() <= plain_added,
        "the report run added {} objects, the plain refusal {plain_added}: {}",
        after_report.len() - after_plain.len(),
        both(&reported)
    );
    assert_eq!(mismatch.status.code(), Some(3), "{}", both(&mismatch));
    assert!(
        both(&mismatch).contains("what it found is not the approved packet"),
        "{}",
        both(&mismatch)
    );
    assert_eq!(after_mismatch_operations, operations, "{}", both(&mismatch));
    assert!(
        after_mismatch.len() - after_report.len() <= plain_added,
        "the mismatch added {} objects, the plain refusal {plain_added}: {}",
        after_mismatch.len() - after_report.len(),
        both(&mismatch)
    );
    assert!(!fixture.cut_exists(), "{}", both(&mismatch));
}

// ---- independent review of pull request 286 ----

fn json_cut(fixture: &FixedLab, args: &[&str]) -> std::process::Output {
    lab::release_command(&fixture.lab, &fixture.home, lab::ReleaseOutput::Json, args)
        .output()
        .expect("run knives --json release")
}

/// The object at `pointer` of `packet`, given as an array of its values in
/// the form's field order.
fn as_array(packet: &Value, pointer: &str, fields: &[&str]) -> Value {
    let mut changed = packet.clone();
    let object = changed.pointer_mut(pointer).expect("an object");
    let values = fields.iter().map(|field| object[*field].clone()).collect();
    *object = Value::Array(values);
    changed
}

#[test]
fn review_an_object_given_as_an_array_is_unreadable() {
    let fixture = two_lost_lines();
    let packet = fixture.packet(&TWO_LINES);
    let write = ["release", "kind", "commit"];
    let record = [
        "member",
        "listing_write",
        "path",
        "kind",
        "line",
        "text",
        "lost_in",
        "fix",
        "multiplicity",
    ];
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("", vec!["release", "composition", "losses", "approved_by"]),
        ("/release", vec!["name", "commit"]),
        ("/composition", vec!["members", "carriers", "read_against"]),
        ("/composition/members/0", vec!["name", "commit"]),
        ("/composition/carriers/0", vec!["commit"]),
        ("/composition/read_against", write.to_vec()),
        ("/losses/0", record.to_vec()),
        ("/losses/0/member", vec!["name", "commit"]),
        ("/losses/0/listing_write", write.to_vec()),
        ("/approved_by", vec!["approver", "approval"]),
    ];
    let mut accepted = Vec::new();
    for (pointer, fields) in cases {
        let fixture = two_lost_lines();
        let packet = fixture.packet(&TWO_LINES);
        let output = fixture.cut_expecting(&as_array(&packet, pointer, &fields));
        if output.status.code() != Some(3) || !both(&output).contains("is unreadable") {
            accepted.push((pointer.to_owned(), output.status.code()));
        }
    }
    let _ = packet;
    assert!(accepted.is_empty(), "read as a packet: {accepted:?}");
}

/// Every object of the packet: each field missing, twice, and beside an
/// unknown one; every value of another type; every integer in another form.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one table of malformed packets, built and tried in one place"
)]
fn review_every_malformed_packet_is_unreadable() {
    fn objects(value: &Value, at: &str, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                out.push(at.to_owned());
                for (key, value) in map {
                    objects(value, &format!("{at}/{key}"), out);
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    objects(item, &format!("{at}/{index}"), out);
                }
            }
            _ => {}
        }
    }
    let fixture = two_lost_lines();
    let before = ledger_entries(&fixture.home).len();
    let mut packet = fixture.packet(&TWO_LINES[..1]);
    packet["losses"][0]["fix"] = member_value("integration", &fixture.w0);
    let mut found = Vec::new();
    objects(&packet, "", &mut found);
    let mut cases: Vec<(String, String)> = Vec::new();
    for at in &found {
        let object = packet
            .pointer(at)
            .expect("object")
            .as_object()
            .expect("object")
            .clone();
        for (key, value) in &object {
            let mut edit = |what: &str, change: &dyn Fn(&mut serde_json::Map<String, Value>)| {
                let mut changed = packet.clone();
                change(
                    changed
                        .pointer_mut(at)
                        .expect("object")
                        .as_object_mut()
                        .expect("object"),
                );
                let text = changed
                    .to_string()
                    .replace("__TWICE__", "")
                    .replace("\"__F__\"", "1.0")
                    .replace("\"__E__\"", "1e0")
                    .replace("\"__MZ__\"", "-0")
                    .replace("\"__HUGE__\"", "18446744073709551616");
                cases.push((format!("{at}/{key}: {what}"), text));
            };
            edit("missing", &|map| {
                map.remove(key);
            });
            edit("twice", &|map| {
                map.insert(format!("__TWICE__{key}"), value.clone());
            });
            edit("unknown", &|map| {
                map.insert("note".to_owned(), Value::Null);
            });
            edit("a bool", &|map| {
                map.insert(key.clone(), json!(true));
            });
            if ![
                "commit",
                "read_against",
                "listing_write",
                "line",
                "text",
                "lost_in",
                "fix",
                "approved_by",
            ]
            .contains(&key.as_str())
                || key == "approved_by"
                || (key == "commit" && at != "/release")
            {
                edit("null", &|map| {
                    map.insert(key.clone(), Value::Null);
                });
            }
            if value.is_number() {
                for form in ["__F__", "__E__", "__MZ__", "__HUGE__"] {
                    edit(form, &|map| {
                        map.insert(key.clone(), json!(form));
                    });
                }
                for number in [0_i64, -1, 4_294_967_296] {
                    edit(&number.to_string(), &|map| {
                        map.insert(key.clone(), json!(number));
                    });
                }
            }
        }
    }
    let good = packet.to_string();
    cases.push(("two objects".to_owned(), format!("{good}{good}")));
    cases.push(("a byte order mark".to_owned(), format!("\u{feff}{good}")));
    cases.push(("an array of one".to_owned(), format!("[{good}]")));
    cases.push(("empty".to_owned(), String::new()));
    let mut wrong = Vec::new();
    for (what, text) in &cases {
        let path = write_packet_text(&fixture.lab, text.as_bytes());
        let output = fixture.cut(&["--allow-loss", REASON, "--expect", path_text(&path)]);
        if output.status.code() != Some(3) || !both(&output).contains("is unreadable: ") {
            wrong.push(format!(
                "{what}: {:?} {}",
                output.status.code(),
                both(&output)
            ));
        }
    }
    std::println!("{} malformed packets tried", cases.len());
    assert!(fixture.wrote_nothing(before));
    assert!(
        wrong.is_empty(),
        "{} of {}: {wrong:#?}",
        wrong.len(),
        cases.len()
    );
}

#[test]
fn review_a_record_that_exists_already_compares_its_packet_before_it_exits_zero() {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let name = "release/2026-08-04";
    lab.jj_work(["new", "-r", "feat/alpha", "-r", "feat/beta", "-m", name]);
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new"]);
    lab.push_branch(name);
    let (home, _consumer) = lab::release_test_home(&lab);
    let commit = commit_at(&lab, name);
    let first = knives_release(&lab, &home, &["cut", name, "--at", commit.as_str()]);
    assert_eq!(first.status.code(), Some(0), "{}", both(&first));
    // A packet for another release and commit altogether.
    let other = "1234567890123456789012345678901234567890";
    let write = json!({ "release": "x", "kind": "cut", "commit": other });
    let wrong = json!({
        "release": { "name": "release/1999-01-01", "commit": other },
        "composition": { "members": [], "carriers": [], "read_against": write },
        "losses": [{ "member": { "name": "x", "commit": other }, "listing_write": null,
            "path": "x", "kind": "file", "line": null, "text": null, "lost_in": null,
            "fix": null, "multiplicity": 1 }],
        "approved_by": approval(),
    });
    let path = write_packet(&lab, &wrong);
    let again = knives_release(
        &lab,
        &home,
        &[
            "cut",
            name,
            "--at",
            commit.as_str(),
            "--allow-loss",
            REASON,
            "--expect",
            path_text(&path),
        ],
    );
    assert_eq!(again.status.code(), Some(3), "{}", both(&again));
}

#[test]
fn review_a_report_of_a_listing_write_recorded_short_is_a_packet() {
    let fixture = two_lost_lines();
    // The ledger gives W0 by its short id, which knives reads elsewhere by
    // the full id it resolves to.
    let ledger = knives::ledger::Ledger::at(lab::ledger_path(fixture.home.path()));
    let (path, entry) = ledger
        .entry_reads()
        .expect("read entry files")
        .into_iter()
        .find_map(|(path, entry)| {
            let entry = entry.expect("entry");
            (entry.evidence.first().map(String::as_str) == Some(fixture.w0.as_str()))
                .then_some((path, entry))
        })
        .expect("W0's event");
    let mut short = entry;
    fixture.w0.short().clone_into(&mut short.evidence[0]);
    std::fs::remove_file(path).expect("remove W0's event");
    ledger
        .append(&short)
        .expect("append W0's event, its commit short");
    let refused = json_cut(&fixture, &["cut"]);
    let mut report: Value = serde_json::from_slice(&refused.stdout)
        .unwrap_or_else(|error| panic!("a report: {error}\n{}", both(&refused)));
    std::println!("{report:#}");
    report["approved_by"] = approval();
    // Control: the cut without a packet goes ahead.
    let recorded = fixture.cut_expecting(&report);
    records_cut(&recorded, &fixture.home, &fixture.published);
}

#[test]
fn review_a_packet_replaced_between_the_passes_changes_nothing() {
    let fixture = two_lost_lines();
    let path = write_packet(&fixture.lab, &fixture.packet(&TWO_LINES));
    let _hook = lab::take_knives_refs_after(
        &fixture.lab.temp_origin(),
        &format!("  echo garbage > '{}'", path.display()),
    );
    let recorded = fixture.cut(&["--allow-loss", REASON, "--expect", path_text(&path)]);
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "garbage\n");
    records_cut(&recorded, &fixture.home, &fixture.published);
}

/// The report of every loss kind and of awkward text, with its approval
/// alone filled in, is the packet.
#[test]
fn review_the_report_of_every_kind_and_of_awkward_text_round_trips() {
    use std::os::unix::fs::PermissionsExt as _;
    let lab = lab::trunk_with(&[
        ("gone.txt", "gone\n"),
        ("run.sh", "echo run\n"),
        ("base.txt", "keep\nremove me\t\u{1b}[31m\nkeep two\n"),
        ("big.txt", "old\n"),
    ]);
    let mut weird = b"first\n".to_vec();
    weird.extend_from_slice(b"tab\there\n\xff\xfe not utf-8 \xc3\n");
    weird.extend_from_slice(
        "\u{1b}[2J\u{7f} quotes \" \\ / \u{fffd} \u{2028} \u{1f600}\r\n".as_bytes(),
    );
    weird.extend_from_slice(format!("{}END\n", "é".repeat(400)).as_bytes());
    weird.extend_from_slice(b"same\nsame\n   trailing   \n");
    let mut big = String::from("w0");
    for word in 1..31_000 {
        use std::fmt::Write as _;
        let _ = write!(big, " w{word}");
    }
    big.push('\n');
    lab.jj_work(["new", "-r", "main@origin", "-m", "feat/alpha"]);
    let work = lab.work_path().to_path_buf();
    std::fs::write(work.join("weird.txt"), &weird).expect("write");
    std::fs::write(work.join("sp ace é\"q.txt"), "one\ntwo\n").expect("write");
    std::fs::write(work.join("f.txt"), "a\nc\n").expect("write");
    std::fs::write(work.join("b.bin"), b"\0member\n").expect("write");
    std::fs::write(work.join("base.txt"), "keep\nkeep two\n").expect("write");
    std::fs::write(work.join("big.txt"), &big).expect("write");
    std::fs::remove_file(work.join("gone.txt")).expect("remove");
    std::fs::set_permissions(work.join("run.sh"), std::fs::Permissions::from_mode(0o755))
        .expect("mode");
    lab.jj_work(["bookmark", "create", "feat/alpha", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let alpha = commit_at(&lab, "feat/alpha");
    let home = lab::fixed_home(&lab, "integration");
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both(&first));
    let w0 = publish(&lab);
    lab.branch("feat/beta", "beta.txt", "beta one\n");
    compose(&lab, &["integration", "feat/beta"], |work| {
        std::fs::write(work.join("weird.txt"), "first\n").expect("write");
        std::fs::write(work.join("sp ace é\"q.txt"), "one\n").expect("write");
        std::fs::write(work.join("f.txt"), "a\nb\nc\n").expect("write");
        std::fs::write(work.join("b.bin"), b"\0release\n").expect("write");
        std::fs::write(
            work.join("base.txt"),
            "keep\nremove me\t\u{1b}[31m\nkeep two\n",
        )
        .expect("write");
        std::fs::write(work.join("big.txt"), format!("changed {big}")).expect("write");
        std::fs::write(work.join("gone.txt"), "gone\n").expect("write");
        std::fs::set_permissions(work.join("run.sh"), std::fs::Permissions::from_mode(0o644))
            .expect("mode");
    });
    let published = publish(&lab);
    let fixture = FixedLab {
        beta: commit_at(&lab, "feat/beta"),
        lab,
        home,
        w0,
        alpha,
        published,
    };
    let before = ledger_entries(&fixture.home).len();
    let refused = json_cut(&fixture, &["cut"]);
    let mut report: Value = serde_json::from_slice(&refused.stdout)
        .unwrap_or_else(|error| panic!("a report: {error}\n{}", both(&refused)));
    assert!(fixture.wrote_nothing(before));
    let kinds: std::collections::BTreeMap<String, usize> = report["losses"]
        .as_array()
        .expect("losses")
        .iter()
        .fold(std::collections::BTreeMap::new(), |mut all, loss| {
            *all.entry(loss["kind"].as_str().expect("kind").to_owned())
                .or_default() += 1;
            all
        });
    std::println!("kinds {kinds:?}\n{report:#}");
    report["approved_by"] = approval();
    // Written with every character escaped, then as is.
    let recorded = fixture.cut_expecting(&report);
    assert!(
        records(&fixture.home, &fixture.published),
        "{}",
        both(&recorded)
    );
}

#[test]
fn review_a_first_pass_report_of_a_built_cut_leaves_every_ref_and_operation() {
    let fixture = dated_lab();
    // jj keeps each commit it builds by a `refs/jj/keep/` ref, the
    // candidate of a plain refusal too.
    let refs = |lab: &Lab| {
        (
            lab::git_output(lab.work_path(), ["for-each-ref"])
                .lines()
                .filter(|line| !line.contains("refs/jj/keep/"))
                .map(str::to_owned)
                .collect::<Vec<_>>(),
            lab::git_output(&lab.temp_origin(), ["for-each-ref"]),
            lab::operation_ids(lab.work_path()),
        )
    };
    let entries = ledger_entries(&fixture.home);
    let before = refs(&fixture.lab);
    let refused = lab::release_command(
        &fixture.lab,
        &fixture.home,
        lab::ReleaseOutput::Json,
        &["cut", "release/2026-08-05"],
    )
    .output()
    .expect("run");
    let mut report: Value = serde_json::from_slice(&refused.stdout)
        .unwrap_or_else(|error| panic!("a report: {error}\n{}", both(&refused)));
    assert_eq!(refused.status.code(), Some(3));
    assert_eq!(report["release"]["commit"], Value::Null);
    let after = refs(&fixture.lab);
    assert_eq!((&before.0, &before.1), (&after.0, &after.1));
    assert_eq!(ledger_entries(&fixture.home), entries);
    std::println!(
        "operations before {} after {}",
        before.2.len(),
        after.2.len()
    );
    // A mismatch of the built cut writes nothing either.
    report["approved_by"] = approval();
    let mut wrong = report.clone();
    wrong["losses"][0]["text"] = json!("alpha twO");
    let mismatch = fixture.cut(&wrong);
    assert_eq!(mismatch.status.code(), Some(3), "{}", both(&mismatch));
    let last = refs(&fixture.lab);
    assert_eq!((&before.0, &before.1), (&last.0, &last.1));
    assert_eq!(ledger_entries(&fixture.home), entries);
    let recorded = fixture.cut(&report);
    assert_eq!(recorded.status.code(), Some(0), "{}", both(&recorded));
}

#[test]
fn review_a_refusal_no_reason_lifts_prints_no_report_and_an_empty_stdout() {
    let fixture = two_lost_lines();
    let unused = json_cut(&fixture, &["cut", "--allow-drop", "123456789012"]);
    assert_eq!(unused.status.code(), Some(3), "{}", both(&unused));
    assert!(unused.stdout.is_empty(), "{}", both(&unused));
    let merged = json_cut(&fixture, &["cut", "--allow-drop", fixture.alpha.as_str()]);
    assert_eq!(merged.status.code(), Some(3), "{}", both(&merged));
    assert!(merged.stdout.is_empty(), "{}", both(&merged));
}

#[test]
fn review_a_packet_with_an_empty_approval_is_unreadable() {
    let fixture = two_lost_lines();
    let mut packet = fixture.packet(&TWO_LINES);
    packet["approved_by"] = json!({ "approver": "", "approval": " " });
    let output = fixture.cut_expecting(&packet);
    assert_eq!(output.status.code(), Some(3), "{}", both(&output));
}

/// Another writer's record of what `args` records, with other losses: made
/// by a real cut, then taken back (its event file, its root refs), and given
/// again by the publish remote's hook while the next cut pushes. The event
/// file's text names a line that no packet approved. The number of ledger
/// entries once it is taken back.
fn recorded_by_another_writer_during_the_push(
    (lab, home): (&Lab, &tempfile::TempDir),
    commit: &CommitId,
    args: &[&str],
) -> usize {
    let ledger = lab::ledger_path(home.path());
    let files = || -> std::collections::BTreeSet<PathBuf> {
        std::fs::read_dir(&ledger)
            .expect("read the ledger")
            .map(|entry| entry.expect("a ledger entry").path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
            .collect()
    };
    let before = files();
    let other = knives_release(lab, home, args);
    assert!(records(home, commit), "fixture: {}", both(&other));
    let after = files();
    let event = after
        .difference(&before)
        .next()
        .expect("the other event")
        .clone();
    let text = std::fs::read_to_string(&event).expect("read it");
    let changed = text.replacen("; lost: alpha.txt:2", "; lost: alpha.txt:99", 1);
    assert_ne!(text, changed, "fixture: the event names the loss: {text}");
    let aside = lab.temp_path().join("other-event.md");
    std::fs::write(&aside, changed).expect("set the event aside");
    std::fs::remove_file(&event).expect("take the event back");
    let root = format!("refs/knives/cuts/{}", commit.as_str());
    lab::git_output(lab.work_path(), ["update-ref", "-d", &root]);
    lab::git_output(&lab.temp_origin(), ["update-ref", "-d", &root]);
    assert!(!records(home, commit), "fixture: taken back");
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &format!("  cp '{}' '{}'", aside.display(), event.display()),
    );
    ledger_entries(home).len()
}

/// Assert what a cut that matched its packet in the first pass and then
/// found another writer's record of its write in the second, `output`, did:
/// it said the match, refused with the drift refusal naming `change`, kept
/// the root ref of `commit` it pushed, here and on the publish remote, and
/// appended nothing: the ledger of `home` holds one entry more than
/// `before`, the other writer's, which names `alpha.txt:99`.
fn refused_over_another_writers_record(
    (lab, home): (&Lab, &tempfile::TempDir),
    (output, change): (&std::process::Output, &str),
    commit: &CommitId,
    before: usize,
) {
    let out = both(output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains("demo: --expect: what the cut found is exactly the approved packet"),
        "the first pass matched: {out}"
    );
    let pushed = format!(
        "demo: cut wrote nothing: the fork changed while {} was pushed to origin as \
         refs/knives/cuts/{}",
        commit.short(),
        commit.as_str()
    );
    assert!(out.contains(&pushed), "{out}");
    assert!(
        out.contains(change),
        "the drift refusal names {change:?}: {out}"
    );
    for repository in [lab.work_path().to_path_buf(), lab.temp_origin()] {
        assert_eq!(
            root_ref(&repository, commit).as_deref(),
            Some(commit.as_str()),
            "the pushed root ref stays in {}: {out}",
            repository.display()
        );
    }
    let entries = ledger_entries(home);
    assert_eq!(entries.len(), before + 1, "{entries:?}\n{out}");
    let newest = entries.last().expect("the other writer's event");
    assert!(
        newest.text.contains("lost: alpha.txt:99") && newest.text.contains("another writer"),
        "the one new entry is the other writer's: {newest:?}\n{out}"
    );
    assert!(
        !entries.iter().any(|entry| entry.text.contains(REASON)),
        "this cut appended no event: {entries:?}"
    );
}

#[test]
fn race_dated_second_pass_over_another_writers_record_with_other_losses() {
    let fixture = dated_lab();
    let name = "release/2026-08-05";
    let lab = &fixture.lab;
    lab.jj_work(["new", "-r", "feat/beta", "-r", "feat/alpha", "-m", name]);
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    lab.push_branch(name);
    let commit = commit_at(lab, name);
    let report = lab::release_command(
        lab,
        &fixture.home,
        lab::ReleaseOutput::Json,
        &["cut", name, "--at", commit.as_str()],
    )
    .output()
    .expect("run");
    let mut packet: Value = serde_json::from_slice(&report.stdout)
        .unwrap_or_else(|error| panic!("a report: {error}\n{}", both(&report)));
    packet["approved_by"] = approval();
    let before = recorded_by_another_writer_during_the_push(
        (lab, &fixture.home),
        &commit,
        &[
            "cut",
            name,
            "--at",
            commit.as_str(),
            "--allow-loss",
            "another writer",
        ],
    );
    let path = write_packet(lab, &packet);
    let output = knives_release(
        lab,
        &fixture.home,
        &[
            "cut",
            name,
            "--at",
            commit.as_str(),
            "--allow-loss",
            REASON,
            "--expect",
            path_text(&path),
        ],
    );
    refused_over_another_writers_record(
        (lab, &fixture.home),
        (
            &output,
            &format!(
                "another writer recorded {name}, and nothing compared that record with the \
                 approved packet {}",
                path_text(&path)
            ),
        ),
        &commit,
        before,
    );
}

#[test]
fn race_fixed_second_pass_over_another_writers_record_with_other_losses() {
    let fixture = two_lost_lines();
    let packet = fixture.packet(&TWO_LINES);
    let before = recorded_by_another_writer_during_the_push(
        (&fixture.lab, &fixture.home),
        &fixture.published,
        &["cut", "--allow-loss", "another writer"],
    );
    let output = fixture.cut_expecting(&packet);
    assert!(
        both(&output)
            .contains("demo: refusing to cut integration: identical to integration@origin"),
        "{}",
        both(&output)
    );
    refused_over_another_writers_record(
        (&fixture.lab, &fixture.home),
        (&output, FIXED_CHANGE),
        &fixture.published,
        before,
    );
}

/// What the drift refusal of a fixed branch's cut names where another
/// writer recorded its write during the push: its second pass refuses the
/// cut as identical to the publish remote's commit, which it now records.
const FIXED_CHANGE: &str = "a check gave another answer, as said above";

/// Pull `home`'s ledger from the shared remote and send its own there.
fn sweep_ledger(home: &tempfile::TempDir) {
    let swept = lab::knives_command(
        home.path(),
        home.path(),
        home.path(),
        &["--text", "ledger", "sweep"],
    )
    .output()
    .expect("run knives ledger sweep");
    assert!(swept.status.success(), "{}", both(&swept));
}

/// The events of `home`'s ledger whose first evidence is `commit`.
fn events_of(home: &tempfile::TempDir, commit: &CommitId) -> Vec<knives::ledger::Entry> {
    ledger_entries(home)
        .into_iter()
        .filter(|entry| {
            entry.kind.is_event()
                && entry.evidence.first().map(String::as_str) == Some(commit.as_str())
        })
        .collect()
}

/// What [`shared_dated_lab`] built.
struct SharedLab {
    fixture: DatedLab,
    name: &'static str,
    commit: CommitId,
    /// A second machine's config home, a writer on the same ledger remote.
    beta: tempfile::TempDir,
    /// A third machine's, which reads what the ledger remote holds.
    observer: tempfile::TempDir,
    _remote: tempfile::TempDir,
}

/// [`dated_lab`]'s next release, merged by hand and pushed, which no
/// ledger records; the lab's config home sharing its ledger, as machine
/// `alpha`, through a real bare ledger remote with two more homes.
fn shared_dated_lab() -> SharedLab {
    let fixture = dated_lab();
    let name = "release/2026-08-05";
    let lab = &fixture.lab;
    lab.jj_work(["new", "-r", "feat/beta", "-r", "feat/alpha", "-m", name]);
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    lab.push_branch(name);
    let commit = commit_at(lab, name);
    lab.upstream_at_forge_url(lab::UPSTREAM);
    let home = fixture.home.path();
    let registry = home.join("repos.toml");
    let config = std::fs::read_to_string(&registry)
        .expect("read the registry")
        .replace(&lab.upstream.display().to_string(), lab::UPSTREAM);
    std::fs::write(&registry, format!("{config}ledger = \"{}\"\n", lab::LEDGER))
        .expect("share the ledger");
    let ledger = lab::ledger_path(home);
    let legacy = home.join("ledger/demo");
    assert_ne!(
        legacy, ledger,
        "fixture: the upstream's identity moves the ledger"
    );
    std::fs::create_dir_all(ledger.parent().expect("the ledger's parent"))
        .expect("make the ledger's parent");
    std::fs::rename(&legacy, &ledger).expect("move the ledger to its shared namespace");
    let (remote_dir, remote) = lab::bare_remote();
    lab::share(home, "alpha", &remote);
    sweep_ledger(&fixture.home);
    let beta = lab::second_machine(home);
    lab::share(beta.path(), "beta", &remote);
    let observer = lab::second_machine(home);
    lab::share(observer.path(), "observer", &remote);
    sweep_ledger(&beta);
    assert_eq!(
        ledger_entries(&fixture.home),
        ledger_entries(&beta),
        "fixture: the second machine pulled the first's ledger"
    );
    assert!(!records(&fixture.home, &commit), "fixture: unrecorded");
    SharedLab {
        fixture,
        name,
        commit,
        beta,
        observer,
        _remote: remote_dir,
    }
}

/// The cut `NAME --at REV --allow-loss REASON` on the first machine, with
/// the packet of its findings where `expect`, held before it pushes its
/// root ref, while the second machine records the same name and commit and
/// sends its event to the shared ledger remote, which the first machine has
/// not pulled; then let go. What it said, and the events of the commit the
/// ledger remote holds after it.
fn cut_while_another_machine_records(
    shared: &SharedLab,
    expect: bool,
) -> (std::process::Output, Vec<knives::ledger::Entry>) {
    let (lab, home) = (&shared.fixture.lab, &shared.fixture.home);
    let (name, commit) = (shared.name, &shared.commit);
    let packet = expect.then(|| {
        let report = lab::release_command(
            lab,
            home,
            lab::ReleaseOutput::Json,
            &["cut", name, "--at", commit.as_str()],
        )
        .output()
        .expect("run the report");
        let mut packet: Value = serde_json::from_slice(&report.stdout)
            .unwrap_or_else(|error| panic!("a report: {error}\n{}", both(&report)));
        packet["approved_by"] = approval();
        write_packet(lab, &packet)
    });
    let mut args = vec!["cut", name, "--at", commit.as_str(), "--allow-loss", REASON];
    if let Some(path) = &packet {
        args.extend(["--expect", path_text(path)]);
    }
    let gate = lab::Holding::git("*' push '*'refs/knives/cuts/'*");
    let mut command = lab::release_command(lab, home, lab::ReleaseOutput::Text, &args);
    let held = gate
        .hold(&mut command)
        .unwrap_or_else(|output| panic!("the cut never pushed its root: {}", both(&output)));
    assert!(
        root_ref(&lab.temp_origin(), commit).is_none(),
        "fixture: held before its push"
    );
    let other = knives_release(
        lab,
        &shared.beta,
        &[
            "cut",
            name,
            "--at",
            commit.as_str(),
            "--allow-loss",
            "another machine",
        ],
    );
    assert_eq!(other.status.code(), Some(0), "{}", both(&other));
    sweep_ledger(&shared.observer);
    assert_eq!(
        events_of(&shared.observer, commit).len(),
        1,
        "fixture: the ledger remote holds the second machine's record"
    );
    assert!(
        !records(home, commit),
        "fixture: the first machine has not pulled it"
    );
    let output = gate.release(held);
    sweep_ledger(&shared.observer);
    (output, events_of(&shared.observer, commit))
}

#[test]
fn race_shared_ledger_a_record_another_machine_sends_during_the_push_refuses_expect() {
    let shared = shared_dated_lab();
    let (output, events) = cut_while_another_machine_records(&shared, true);
    let out = both(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains("demo: --expect: what the cut found is exactly the approved packet"),
        "the first pass matched: {out}"
    );
    assert!(
        out.contains(&format!(
            "demo: cut wrote nothing: the fork changed while {} was pushed to origin as \
             refs/knives/cuts/{}",
            shared.commit.short(),
            shared.commit.as_str()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "another writer recorded {}, and nothing compared that record with the approved \
             packet",
            shared.name
        )),
        "{out}"
    );
    assert_eq!(
        root_ref(&shared.fixture.lab.temp_origin(), &shared.commit).as_deref(),
        Some(shared.commit.as_str()),
        "the pushed root ref stays: {out}"
    );
    assert_eq!(
        events.len(),
        1,
        "one record of the commit: {events:?}\n{out}"
    );
    assert!(events[0].text.contains("another machine"), "{events:?}");
}

#[test]
fn race_shared_ledger_a_record_another_machine_sends_during_the_push_is_recorded_once() {
    let shared = shared_dated_lab();
    let (output, events) = cut_while_another_machine_records(&shared, false);
    let out = both(&output);
    assert_eq!(output.status.code(), Some(0), "{out}");
    assert!(out.contains("already recorded"), "{out}");
    assert_eq!(
        events.len(),
        1,
        "one record of the commit: {events:?}\n{out}"
    );
    assert!(events[0].text.contains("another machine"), "{events:?}");
}
