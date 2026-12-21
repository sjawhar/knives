//! Adopt anchors stay reachable independently of release and Jujutsu refs.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::ledger::{Entry, Ledger};
use lab::{Lab, commit_at, git_output, knives, knives_release, release_test_home};

const RELEASE: &str = "release/2026-08-04";

fn text(output: &std::process::Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn resolved_release() -> (Lab, tempfile::TempDir, String) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "shared.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(
        text(&cut).contains("cut release/2026-08-04 as"),
        "{}",
        text(&cut)
    );
    lab.jj_work(["edit", RELEASE]);
    std::fs::write(lab.work.join("shared.txt"), "alpha\nbeta\n").expect("resolve conflict");
    lab.jj_work(["new"]);
    let anchor = commit_at(&lab, RELEASE).as_str().to_owned();
    (lab, home, anchor)
}

#[test]
fn an_adopt_retains_its_anchor_after_the_release_moves() {
    // Without a retention ref, moving the release leaves only incidental jj refs.
    // The move is a metaedit, which keeps the message and so its parent block,
    // so the second adopt records the rewritten commit as it is.
    let (lab, home, anchor) = resolved_release();
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);
    assert!(adopted.status.success(), "{}", text(&adopted));
    lab.jj_work(["metaedit", "--force-rewrite", "-r", RELEASE]);
    assert_ne!(commit_at(&lab, RELEASE).as_str(), anchor);
    let rewritten = commit_at(&lab, RELEASE).as_str().to_owned();
    let adopted_again = knives_release(&lab, &home, &["adopt", RELEASE]);
    assert!(adopted_again.status.success(), "{}", text(&adopted_again));
    assert_eq!(
        git_output(
            &lab.work,
            [
                "rev-parse",
                "--verify",
                &format!("refs/knives/adopts/{rewritten}")
            ]
        ),
        rewritten
    );
    let reference = format!("refs/knives/adopts/{anchor}");
    assert_eq!(
        git_output(&lab.work, ["rev-parse", "--verify", &reference]),
        anchor
    );
    assert!(
        git_output(&lab.work, ["rev-list", &reference])
            .lines()
            .any(|id| id == anchor)
    );
}

#[test]
fn an_adopt_that_writes_the_parent_lines_again_retains_the_commit_it_writes() {
    // Given: the hand resolution adopted; then the release's message given a
    // parent block whose one line names no parent, so the block is false; then
    // the working copy moved off the release.
    let (lab, home, _anchor) = resolved_release();
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);
    assert!(adopted.status.success(), "{}", text(&adopted));
    let false_line = "parent 1111111111111111111111111111111111111111 from feat/alpha";
    lab.jj_work([
        "describe",
        "-r",
        RELEASE,
        "-m",
        &format!("release: {RELEASE}\n\n{false_line}\n"),
    ]);
    lab.jj_work(["new", "trunk()"]);
    let held = commit_at(&lab, RELEASE);

    // When
    let adopted_again = knives_release(&lab, &home, &["adopt", RELEASE]);

    // Then: adopt writes a new commit, retains it and not the commit it
    // replaced, and its event names it.
    assert_eq!(
        adopted_again.status.code(),
        Some(0),
        "{}",
        text(&adopted_again)
    );
    let written = commit_at(&lab, RELEASE);
    assert_ne!(written, held, "{}", text(&adopted_again));
    assert_eq!(
        git_output(
            &lab.work,
            [
                "rev-parse",
                "--verify",
                &format!("refs/knives/adopts/{}", written.as_str())
            ]
        ),
        written.as_str()
    );
    assert_eq!(
        git_output(
            &lab.work,
            [
                "for-each-ref",
                &format!("refs/knives/adopts/{}", held.as_str())
            ]
        ),
        ""
    );
    let entries = Ledger::at(home.path().join("ledger/demo"))
        .read()
        .expect("read the ledger")
        .entries;
    let newest = entries
        .iter()
        .rev()
        .find(|entry| entry.text.contains(" parent(s): adopted: "))
        .expect("an adopt event");
    assert_eq!(
        newest.evidence.first().map(String::as_str),
        Some(written.as_str())
    );
}

#[test]
fn an_adopt_does_not_record_if_its_retention_ref_names_another_commit() {
    let (lab, home, anchor) = resolved_release();
    let other = commit_at(&lab, "main@origin");
    let reference = format!("refs/knives/adopts/{anchor}");
    git_output(&lab.work, ["update-ref", &reference, other.as_str()]);
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    let before = ledger.read().expect("read before").entries.len();
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);
    assert_eq!(adopted.status.code(), Some(3), "{}", text(&adopted));
    assert_eq!(ledger.read().expect("read after").entries.len(), before);
    assert_eq!(
        git_output(&lab.work, ["rev-parse", "--verify", &reference]),
        other.as_str()
    );
}

#[test]
fn an_adopt_does_not_accept_a_symbolic_retention_ref() {
    let (lab, home, anchor) = resolved_release();
    let reference = format!("refs/knives/adopts/{anchor}");
    git_output(
        &lab.work,
        ["symbolic-ref", &reference, &format!("refs/heads/{RELEASE}")],
    );
    assert_eq!(
        git_output(&lab.work, ["rev-parse", "--verify", &reference]),
        anchor
    );
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    let before = ledger.read().expect("read before").entries.len();
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);
    assert_eq!(adopted.status.code(), Some(3), "{}", text(&adopted));
    assert_eq!(ledger.read().expect("read after").entries.len(), before);
    assert_eq!(
        git_output(&lab.work, ["symbolic-ref", &reference]),
        format!("refs/heads/{RELEASE}")
    );
}

#[test]
fn an_adopt_does_not_overwrite_a_dangling_symbolic_retention_ref() {
    let (lab, home, anchor) = resolved_release();
    let reference = format!("refs/knives/adopts/{anchor}");
    let target = "refs/heads/missing";
    git_output(&lab.work, ["symbolic-ref", &reference, target]);
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    let before = ledger.read().expect("read before").entries.len();
    let adopted = knives_release(&lab, &home, &["adopt", RELEASE]);
    assert_eq!(adopted.status.code(), Some(3), "{}", text(&adopted));
    assert_eq!(ledger.read().expect("read after").entries.len(), before);
    assert_eq!(git_output(&lab.work, ["symbolic-ref", &reference]), target);
}

fn older_adopt(anchor: &str, timestamp: &str) -> Entry {
    serde_json::from_value(serde_json::json!({
        "ts": timestamp, "owner": "older-session", "subject": RELEASE, "kind": "event",
        "anchor": anchor, "evidence": [anchor],
        "text": format!("edited {RELEASE} as {} with 2 parent(s): adopted: replaces the recorded cut aaaaaaaaaaaa; measured against the recorded cut aaaaaaaaaaaa; resolved by hand: shared.txt; added lines absent: none", &anchor[..12])
    })).expect("older event")
}

#[test]
fn retain_backfills_available_adopts_reports_absent_ones_and_is_idempotent() {
    // The old anchor is not a current release tip, and its text has no fix_files.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let anchor = commit_at(&lab, "feat/alpha").as_str().to_owned();
    let (home, _consumer) = release_test_home(&lab);
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    ledger
        .append(&older_adopt(&anchor, "2026-08-01T00:00:00Z"))
        .expect("old adopt");
    let absent = "1111111111111111111111111111111111111111";
    ledger
        .append(&older_adopt(absent, "2026-08-02T00:00:00Z"))
        .expect("absent adopt");
    for _ in 0..2 {
        let output = knives(
            &lab,
            &home,
            &["--json", "ledger", "retain", "--repo", "demo"],
        );
        assert!(output.status.success(), "{}", text(&output));
        let report: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("JSON report");
        assert_eq!(report["retained"], 1, "{report}");
        assert_eq!(report["absent"], serde_json::json!([absent]), "{report}");
        assert_eq!(report["problems"], serde_json::json!([]), "{report}");
        assert_eq!(
            git_output(
                &lab.work,
                [
                    "rev-parse",
                    "--verify",
                    &format!("refs/knives/adopts/{anchor}")
                ]
            ),
            anchor
        );
        assert_eq!(ledger.read().expect("unchanged ledger").entries.len(), 2);
    }
}

#[test]
fn retain_reports_a_ref_lock_unless_the_expected_anchor_is_already_held() {
    let lab = Lab::new();
    let anchor = commit_at(&lab, "main@origin");
    let (home, _consumer) = release_test_home(&lab);
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    ledger
        .append(&older_adopt(anchor.as_str(), "2026-08-01T00:00:00Z"))
        .expect("old adopt");
    let reference = format!("refs/knives/adopts/{anchor}");
    let lock = lab.work.join(".git").join(format!("{reference}.lock"));
    std::fs::create_dir_all(lock.parent().expect("ref directory")).expect("create ref directory");
    let held = b"held by the test\n".as_slice();
    std::fs::write(&lock, held).expect("plant the ref lock");
    let retain = || {
        knives(
            &lab,
            &home,
            &["--text", "ledger", "retain", "--repo", "demo"],
        )
    };

    let blocked = retain();
    let failure = text(&blocked);
    assert_eq!(blocked.status.code(), Some(3), "{failure}");
    assert!(failure.contains("File exists"), "{failure}");
    assert_eq!(std::fs::read(&lock).expect("ref lock untouched"), held);

    std::fs::remove_file(&lock).expect("remove the test's lock");
    let recovered = retain();
    assert!(recovered.status.success(), "{}", text(&recovered));
    assert_eq!(
        git_output(&lab.work, ["rev-parse", "--verify", &reference]),
        anchor.as_str()
    );

    std::fs::write(&lock, held).expect("plant the ref lock again");
    let already_held = retain();
    let success = text(&already_held);
    assert!(already_held.status.success(), "{success}");
    assert!(
        !success.contains("only if no Git or Jujutsu process uses"),
        "{success}"
    );
    assert_eq!(std::fs::read(&lock).expect("ref lock untouched"), held);

    let lock = lock.to_str().expect("UTF-8 lock path");
    assert!(
        failure.lines().any(|line| {
            line.contains(lock) && line.contains("only if no Git or Jujutsu process uses")
        }),
        "{failure}"
    );
}

#[test]
fn retain_does_not_report_an_unreadable_repository_as_absent_objects() {
    let root = tempfile::tempdir().expect("scratch");
    let ledger = Ledger::at(root.path().join("ledger"));
    ledger
        .append(&older_adopt(
            "1111111111111111111111111111111111111111",
            "2026-08-01T00:00:00Z",
        ))
        .expect("old adopt");
    let report = knives::ledger_retention::backfill(root.path(), &ledger).expect("read ledger");
    assert_eq!(report.retained, 0);
    assert!(report.absent.is_empty(), "{report:?}");
    assert_eq!(report.problems.len(), 1, "{report:?}");
}

#[test]
fn retain_does_not_treat_a_human_note_as_an_adopt_event() {
    let lab = Lab::new();
    let anchor = commit_at(&lab, "main@origin");
    let (home, _consumer) = release_test_home(&lab);
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    let mut note = older_adopt(anchor.as_str(), "2026-08-01T00:00:00Z");
    note.kind = knives::ledger::Kind::Note;
    ledger.append(&note).expect("human note");
    let report = knives::ledger_retention::backfill(&lab.work, &ledger).expect("read ledger");
    assert_eq!(report.retained, 0);
    assert!(report.absent.is_empty(), "{report:?}");
    assert!(report.problems.is_empty(), "{report:?}");
}

#[test]
fn backfill_does_not_overwrite_a_dangling_symbolic_retention_ref() {
    let lab = Lab::new();
    let anchor = commit_at(&lab, "main@origin");
    let (home, _consumer) = release_test_home(&lab);
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    ledger
        .append(&older_adopt(anchor.as_str(), "2026-08-01T00:00:00Z"))
        .expect("old adopt");
    let reference = format!("refs/knives/adopts/{}", anchor.as_str());
    let target = "refs/heads/missing";
    git_output(&lab.work, ["symbolic-ref", &reference, target]);
    let report = knives::ledger_retention::backfill(&lab.work, &ledger).expect("read ledger");
    assert_eq!(report.retained, 0);
    assert!(report.absent.is_empty(), "{report:?}");
    assert_eq!(report.problems.len(), 1, "{report:?}");
    assert_eq!(git_output(&lab.work, ["symbolic-ref", &reference]), target);
}

#[test]
fn a_cut_retains_its_recorded_anchor() {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let cut = knives_release(&lab, &home, &["cut", RELEASE]);
    assert!(cut.status.success(), "{}", text(&cut));
    let anchor = commit_at(&lab, RELEASE);
    let entries = Ledger::at(home.path().join("ledger/demo"))
        .read()
        .expect("recorded cut")
        .entries;
    let recorded = entries
        .iter()
        .find(|entry| entry.text.starts_with("cut "))
        .expect("cut entry");
    assert_eq!(
        recorded.evidence.first().map(String::as_str),
        Some(anchor.as_str())
    );
    assert_eq!(
        git_output(
            &lab.work,
            [
                "rev-parse",
                "--verify",
                &format!("refs/knives/cuts/{}", anchor.as_str())
            ]
        ),
        anchor.as_str()
    );
}

#[test]
fn a_cut_record_fails_before_append_if_its_retention_ref_is_blocked() {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let anchor = commit_at(&lab, "feat/alpha");
    let other = commit_at(&lab, "main@origin");
    let (home, _consumer) = release_test_home(&lab);
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    let reference = format!("refs/knives/cuts/{}", anchor.as_str());
    git_output(&lab.work, ["update-ref", &reference, other.as_str()]);
    // A recording command's writer, which keeps the write's local root
    // before it appends the event; a writer that publishes nothing touches
    // no ref.
    let writer = knives::ledger::Scribe::new(
        ledger.clone(),
        knives::ids::UpstreamName::new("demo"),
        lab.work.clone(),
        "test".to_owned(),
    )
    .publishing_to("origin");
    let cut = knives::ledger::Draft {
        evidence: vec![anchor.as_str().to_owned()],
        ..knives::ledger::Draft::event(
            Some(RELEASE),
            format!(
                "cut {RELEASE} as {} with 1 parent(s): feat/alpha",
                anchor.short()
            ),
            None,
        )
    };
    let result = writer.record(&cut);
    assert!(
        matches!(result, Err(knives::ledger::LedgerError::Retain(_))),
        "{result:?}"
    );
    assert_eq!(ledger.read().expect("ledger").entries.len(), 0);
    assert_eq!(
        git_output(&lab.work, ["rev-parse", "--verify", &reference]),
        other.as_str()
    );
}

#[test]
fn backfill_retains_an_older_cut_even_without_a_release_bookmark() {
    let lab = Lab::new();
    let anchor = commit_at(&lab, "main@origin");
    let (home, _consumer) = release_test_home(&lab);
    let ledger = Ledger::at(home.path().join("ledger/demo"));
    let mut cut = older_adopt(anchor.as_str(), "2026-08-01T00:00:00Z");
    cut.text = format!(
        "cut {RELEASE} as {} with 1 parent(s): feat/alpha",
        anchor.short()
    );
    ledger.append(&cut).expect("old cut");
    for _ in 0..2 {
        let report = knives::ledger_retention::backfill(&lab.work, &ledger).expect("read ledger");
        assert_eq!(report.retained, 1, "{report:?}");
        assert!(report.absent.is_empty(), "{report:?}");
        assert!(report.problems.is_empty(), "{report:?}");
        assert_eq!(
            git_output(
                &lab.work,
                [
                    "rev-parse",
                    "--verify",
                    &format!("refs/knives/cuts/{}", anchor.as_str())
                ]
            ),
            anchor.as_str()
        );
        assert_eq!(ledger.read().expect("ledger").entries.len(), 1);
    }
}
