#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

//! The command through the real binary: both output modes, `--repo` from
//! outside the repository, and the exit codes the house rules fix.

#[path = "common/lab.rs"]
mod lab;

use std::path::Path;
use std::process::Output;

const UPSTREAM: &str = "https://forge.invalid/org/work.git";
/// Where `a-repo`'s ledger lives: [`UPSTREAM`]'s `<owner>/<name>`, not the
/// registry key, which a store refuses as a name an older knives used.
const LEDGER: &str = "org/work";

/// A config home with one managed repo, `a-repo`, known by its upstream.
fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.a-repo]\nupstream = \"{UPSTREAM}\"\norigin = \"https://forge.invalid/ours/work.git\"\n"
        ),
    )
    .expect("write registry");
    home
}

/// A directory standing in for `$HOME`, holding the one jj checkout whose
/// `upstream` remote is `a-repo`'s, so `--repo a-repo` finds it from anywhere.
fn checkout() -> tempfile::TempDir {
    let scan_root = tempfile::tempdir().expect("checkout");
    lab::jj_checkout(&scan_root.path().join("a-repo"), &[("upstream", UPSTREAM)]);
    scan_root
}

fn knives(
    home: &tempfile::TempDir,
    scan_root: &tempfile::TempDir,
    cwd: &Path,
    args: &[&str],
) -> Output {
    lab::knives_command(cwd, home.path(), scan_root.path(), args)
        .env("KNIVES_OWNER", "ses_fff688")
        .output()
        .expect("run knives")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_note_is_saved_with_a_lock_warning_when_jujutsu_cannot_find_its_anchor() {
    let lab = lab::Lab::new();
    let (home, _consumer) = lab::release_test_home(&lab);
    let branch = "feat/anchor";
    lab.branch(branch, "anchor.txt", "anchor\n");
    lab.jj_work(["new", "-m", "parent"]);
    let operation = lab.jj_work_output(["op", "log", "--limit", "1", "--no-graph", "-T", "id"]);
    lab.jj_work(["describe", "-m", "rewritten parent"]);
    lab.jj_work(["--at-op", &operation, "new", "-m", "child"]);
    lab::git_output(&lab.work, ["pack-refs", "--all"]);
    let lock = lab.work.join(".git/packed-refs.lock");
    let held = b"held by the test\n".as_slice();
    std::fs::write(&lock, held).expect("plant the packed ref lock");

    let note = "save this note even without its anchor";
    let wrote = lab::knives(
        &lab,
        &home,
        &["--text", "notch", branch, "-m", note, "--repo", "demo"],
    );
    let stderr = String::from_utf8_lossy(&wrote.stderr);
    assert!(wrote.status.success(), "{stderr}");
    let entries = lab::ledger_entries(&home);
    assert!(
        entries.iter().any(|entry| {
            entry.subject.as_deref() == Some(branch)
                && entry.text.trim() == note
                && entry.anchor.is_none()
        }),
        "{entries:?}"
    );
    assert_eq!(std::fs::read(&lock).expect("packed lock untouched"), held);

    let lock = lock.to_str().expect("UTF-8 lock path");
    assert!(
        stderr.lines().any(|line| {
            line.contains(lock) && line.contains("only if no Git or Jujutsu process uses")
        }),
        "{stderr}"
    );
}

#[test]
fn a_note_written_from_outside_the_repo_is_read_back_in_both_modes() {
    // Given: a config home naming one repo, and a cwd that is not it — the case
    // the --repo flag exists for: you learn something about the library fork
    // while standing in the consumer fork.
    let checkout = checkout();
    let home = home();
    let elsewhere = tempfile::tempdir().expect("somewhere else");

    // When: a note is written for that repo by name
    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--text",
            "notch",
            "feat/log-queue",
            "-m",
            "superseded by #1157; upstream wanted the trait approach",
            "--evidence",
            "06d778b9",
            "--repo",
            "a-repo",
        ],
    );

    // Then: it succeeded and said what it recorded
    assert_eq!(
        wrote.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&wrote.stderr)
    );
    assert_eq!(
        stdout(&wrote).trim(),
        "notched feat/log-queue",
        "was: {}",
        stdout(&wrote)
    );

    // And: the prose read shows the entry, its kind and its evidence
    let text = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--text", "notch", "--repo", "a-repo"],
    );
    let shown = stdout(&text);
    assert!(shown.contains("note"), "was: {shown}");
    assert!(shown.contains("superseded by #1157"), "was: {shown}");
    assert!(shown.contains("06d778b9"), "was: {shown}");

    // And: the JSON read carries the same facts as fields
    let json = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&json.stdout).expect("notch --json emits JSON");
    assert_eq!(parsed["repo"], "a-repo");
    assert_eq!(parsed["matched"], 1);
    assert_eq!(parsed["entries"][0]["kind"], "note");
    assert_eq!(parsed["entries"][0]["owner"], "ses_fff688");
    assert_eq!(parsed["entries"][0]["subject"], "feat/log-queue");
    assert_eq!(parsed["entries"][0]["evidence"][0], "06d778b9");
    // The checkout has no bookmark of that name, so the subject's tip does not
    // resolve and the entry says so by omission.
    assert!(parsed["entries"][0].get("anchor").is_none());
}

#[test]
fn the_machine_default_is_toon_and_decodes_to_exactly_the_json_report() {
    // Given: a written note. The machine default changed from JSON to TOON for
    // token cost; the contract is that nothing else changed — the TOON output
    // is the same report, losslessly.
    let checkout = checkout();
    let home = home();
    let wrote = knives(
        &home,
        &checkout,
        checkout.path(),
        &[
            "--text",
            "notch",
            "feat/alpha",
            "-m",
            "stopped until upstream answers",
            "--evidence",
            "06d778b9",
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0), "{wrote:?}");

    // When: the report is read with no format flag (stdout is a pipe, so the
    // machine default applies) and once more with explicit --json.
    let bare = knives(
        &home,
        &checkout,
        checkout.path(),
        &["notch", "--repo", "a-repo"],
    );
    let json = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--json", "notch", "--repo", "a-repo"],
    );

    // Then: the bare output is TOON, not JSON, and decodes to the identical value.
    let toon_text = stdout(&bare);
    assert!(
        !toon_text.trim_start().starts_with('{'),
        "the machine default still emits JSON: {toon_text}"
    );
    let from_toon: serde_json::Value =
        toon_format::decode_default(&toon_text).expect("machine default decodes as TOON");
    let from_json: serde_json::Value =
        serde_json::from_slice(&json.stdout).expect("--json emits JSON");
    assert_eq!(from_toon, from_json, "TOON and JSON reports diverged");
}

#[test]
fn a_json_write_emits_only_the_entry_it_wrote() {
    let checkout = checkout();
    let home = home();
    let elsewhere = tempfile::tempdir().expect("somewhere else");

    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "feat/alpha",
            "-m",
            "recorded a decision",
            "--repo",
            "a-repo",
        ],
    );

    assert_eq!(wrote.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&wrote.stdout).expect("JSON");
    assert_eq!(
        parsed.as_object().expect("object").len(),
        1,
        "was: {parsed}"
    );
    assert_eq!(parsed["wrote"]["text"], "recorded a decision");
    assert!(parsed.get("repo").is_none(), "was: {parsed}");
    assert!(parsed.get("entries").is_none(), "was: {parsed}");
    assert!(parsed.get("matched").is_none(), "was: {parsed}");
}

#[test]
fn a_write_pr_stamps_the_entry_and_a_pr_read_finds_it() {
    let checkout = checkout();
    let home = home();
    let elsewhere = tempfile::tempdir().expect("somewhere else");

    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "feat/alpha",
            "-m",
            "stated for this pull request",
            "--pr",
            "4891",
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0));
    let written: serde_json::Value = serde_json::from_slice(&wrote.stdout).expect("JSON");
    assert_eq!(written["wrote"]["pr"], 4891);

    let read = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", "--pr", "4891", "--repo", "a-repo"],
    );
    assert_eq!(read.status.code(), Some(0));
    let entries: serde_json::Value = serde_json::from_slice(&read.stdout).expect("JSON");
    assert_eq!(entries["matched"], 1);
    assert_eq!(entries["entries"][0]["pr"], 4891);
}

#[test]
fn a_commit_read_finds_the_entries_that_name_that_commit() {
    // A reader who has a commit id and asks the ledger about it must not be
    // told "no entries" when entries about it exist. The subject filter is an
    // exact string compare, so before this a commit id matched nothing and
    // printed matched: 0, which reads as a clean negative rather than as "I
    // looked for the wrong thing".
    let checkout = checkout();
    let home = home();
    let elsewhere = tempfile::tempdir().expect("somewhere else");
    let commit = "06d778b9c1f04e2a9b0f5e8d7c3a1b2e4f607182";

    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "feat/log-queue",
            "-m",
            "the member this release carries",
            "--evidence",
            commit,
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0), "{}", lab::text(&wrote));

    // The full commit id finds it, and so does the short form a person reads
    // from a log.
    for asked in [commit, &commit[..8]] {
        let read = knives(
            &home,
            &checkout,
            elsewhere.path(),
            &["--json", "notch", asked, "--repo", "a-repo"],
        );
        assert_eq!(read.status.code(), Some(0), "{}", lab::text(&read));
        let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).expect("JSON");
        assert_eq!(parsed["matched"], 1, "asked {asked}: {parsed}");
        assert_eq!(parsed["entries"][0]["subject"], "feat/log-queue");
        assert_eq!(parsed["read_by"], "commit", "asked {asked}: {parsed}");
    }

    // Control: a commit id no entry names still reads as nothing, so the read
    // can report an empty ledger for that commit.
    let absent = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "0123456789abcdef0123456789abcdef01234567",
            "--repo",
            "a-repo",
        ],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&absent.stdout).expect("JSON");
    assert_eq!(parsed["matched"], 0, "{parsed}");

    // Control: a branch subject still reads by subject, and says so.
    let by_subject = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", "feat/log-queue", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&by_subject.stdout).expect("JSON");
    assert_eq!(parsed["matched"], 1, "{parsed}");
    assert!(parsed.get("read_by").is_none(), "{parsed}");
}

#[test]
fn a_commit_read_matches_a_shorter_recorded_id_and_keeps_the_pull_filter() {
    // Three clauses the first version of this test left green when broken:
    // the evidence clause was the only one it exercised, the prefix test ran
    // one way only, and the commit read ignored --pr, so `notch <id> --pr 99`
    // answered with an entry stamped with another number.
    let checkout = checkout();
    let home = home();
    let elsewhere = tempfile::tempdir().expect("somewhere else");
    let commit = "06d778b9c1f04e2a9b0f5e8d7c3a1b2e4f607182";
    let short = &commit[..12];

    // Recorded SHORT, asked for in full: the reverse of the case the first
    // test covered.
    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "feat/short-evidence",
            "-m",
            "recorded with the short form",
            "--evidence",
            short,
            "--pr",
            "5",
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0), "{}", lab::text(&wrote));

    let read = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).expect("JSON");
    assert_eq!(
        parsed["matched"], 1,
        "a full id missed its short record: {parsed}"
    );
    assert_eq!(parsed["read_by"], "commit", "{parsed}");

    // The pull-request filter holds: the entry is stamped 5, so a read under
    // 99 must find nothing rather than hand back the entry it has.
    let other_pull = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--pr", "99", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&other_pull.stdout).expect("JSON");
    assert_eq!(
        parsed["matched"], 0,
        "the commit read ignored --pr: {parsed}"
    );

    // Control, so the clause above cannot pass by matching nothing ever: the
    // entry's own number finds it.
    let same_pull = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--pr", "5", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&same_pull.stdout).expect("JSON");
    assert_eq!(
        parsed["matched"], 1,
        "the entry's own number missed it: {parsed}"
    );

    // Control: a value too short to name a commit must not match a selector
    // that merely starts with it.
    let stumpy = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "feat/stumpy",
            "-m",
            "a stumpy value",
            "--evidence",
            "06d778",
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(stumpy.status.code(), Some(0), "{}", lab::text(&stumpy));
    let read = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).expect("JSON");
    assert_eq!(
        parsed["matched"], 1,
        "a six-character value named a commit: {parsed}"
    );
}

#[test]
fn a_commit_read_finds_an_entry_by_its_anchor() {
    // Deleting the anchor clause from `names_commit` left every case green:
    // all of them record the commit as EVIDENCE. This one records it
    // nowhere — the note has no evidence, so its anchor is the only place
    // the commit appears — and it needs a repository whose tip jujutsu can
    // resolve, which the plain fixture checkout has not.
    let lab = lab::Lab::new();
    let home = lab_home(&lab);
    lab.branch("feat-anchored", "anchored.txt", "a head to anchor at\n");
    let wrote = notch_in(&lab, &home, "feat-anchored", &[]);
    let anchor = written_anchor(&wrote)
        .filter(|anchor| anchor.len() >= 12)
        .expect("UNKNOWN: no anchor was written, so the anchor clause is not exercised");
    let read = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &["--json", "notch", anchor.as_str(), "--repo", "demo"],
    )
    .env("KNIVES_OWNER", "ses_fff688")
    .output()
    .expect("run knives");
    assert_eq!(read.status.code(), Some(0), "{}", lab::text(&read));
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).expect("JSON");
    assert_eq!(
        parsed["matched"], 1,
        "a read by the anchor found nothing: {parsed}"
    );
    assert_eq!(parsed["read_by"], "commit", "{parsed}");
}

#[test]
fn a_commit_read_finds_an_entry_by_its_subject_and_survives_a_value_that_is_not_ascii() {
    // Deleting the subject clause left every other case green for the same
    // reason: they all record the commit as evidence. The second case is a
    // value that is not ASCII, which the tool accepts and which a byte
    // index into it cut in half, stopping the process with a panic.
    let checkout = checkout();
    let home = home();
    let elsewhere = tempfile::tempdir().expect("somewhere else");

    // THE SUBJECT CLAUSE. An entry whose subject IS a commit id: a note
    // about one commit rather than about a branch. The subject is recorded
    // SHORT and read in full, so the ordinary exact-subject compare cannot
    // answer and only the commit path can: with the subject clause deleted
    // this read finds nothing.
    let subject_commit = "3f2a1d9e8c7b6a5f4e3d2c1b0a9f8e7d6c5b4a39";
    let short_subject = &subject_commit[..12];
    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            short_subject,
            "-m",
            "a note whose subject is a commit",
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0), "{}", lab::text(&wrote));
    let read = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", subject_commit, "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).expect("JSON");
    assert_eq!(
        parsed["matched"], 1,
        "a read by the subject commit found nothing: {parsed}"
    );
    assert_eq!(parsed["read_by"], "commit", "{parsed}");

    // A VALUE THAT IS NOT ASCII. 25 three-byte characters: 75 bytes, so a
    // byte index of 40 falls INSIDE a character. The read must answer, not
    // stop. The character matters: with `\u{3b1}` (two bytes) byte 40 is a
    // boundary, the slicing compare this row is about does not panic, and
    // the row passes against the very code it names. Measured: with the
    // pre-fix shape restored (the slicing compare, and no hexadecimal
    // guard on the recorded value) this row fails, and the process stops
    // with "end byte index 40 is not a char boundary; it is inside '€'".
    // Two guards now stand between a recorded value and that slice, so
    // both have to go before it can return.
    let wide = "\u{20ac}".repeat(25);
    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "feat/wide-evidence",
            "-m",
            "evidence that is not ASCII",
            "--evidence",
            wide.as_str(),
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0), "{}", lab::text(&wrote));
    let commit = "06d778b9c1f04e2a9b0f5e8d7c3a1b2e4f607182";
    let read = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--repo", "a-repo"],
    );
    assert_eq!(
        read.status.code(),
        Some(0),
        "a read past a value that is not ASCII did not answer: {}",
        lab::text(&read)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).expect("JSON");
    assert_eq!(
        parsed["matched"], 0,
        "a wide value named a commit: {parsed}"
    );
}

#[test]
fn a_commit_verify_checks_the_entries_that_name_the_commit() {
    // `--verify` selects by exact subject, so a commit selector selected
    // nothing and reported checked: 0 with no flags, which reads as a clean
    // verify of that commit: an empty check scoring as a pass.
    let checkout = checkout();
    let home = home();
    let elsewhere = tempfile::tempdir().expect("somewhere else");
    let commit = "06d778b9c1f04e2a9b0f5e8d7c3a1b2e4f607182";

    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "feat/verified-by-commit",
            "-m",
            "the member this release carries",
            "--evidence",
            commit,
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0), "{}", lab::text(&wrote));

    let verified = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--verify", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&verified.stdout).expect("JSON");
    assert_eq!(
        parsed["checked"], 1,
        "a commit verify checked nothing: {parsed}"
    );

    // Control: a commit no entry names still checks nothing, so the count
    // above is the entries found and not a constant.
    let absent = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "0123456789abcdef0123456789abcdef01234567",
            "--verify",
            "--repo",
            "a-repo",
        ],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&absent.stdout).expect("JSON");
    assert_eq!(parsed["checked"], 0, "{parsed}");
}

#[test]
fn a_value_that_merely_begins_with_the_commit_does_not_name_it() {
    // The two-way prefix compare answered yes for ANY recorded value that
    // starts with the id, so a note about `<id>-release` was reported as an
    // entry about that commit: a reader asking "has anyone written about
    // this commit" was told yes by a release note.
    let checkout = checkout();
    let home = home();
    let elsewhere = tempfile::tempdir().expect("somewhere else");
    let commit = "32a69f554056fcaae08219c5c531b8276cfc83d3";

    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            &format!("{commit}-release"),
            "-m",
            "a note about the release, not about the commit",
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0), "{}", lab::text(&wrote));

    let read = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--repo", "a-repo"],
    );
    assert_eq!(read.status.code(), Some(0), "{}", lab::text(&read));
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).expect("JSON");
    assert_eq!(
        parsed["matched"], 0,
        "a subject that only begins with the commit was read as naming it: {parsed}"
    );

    // Control: the same read finds an entry whose recorded value IS the
    // commit, so the zero above is this fixture and not a read that can
    // never match.
    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "feat/carries-the-commit",
            "-m",
            "the member this release carries",
            "--evidence",
            commit,
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0), "{}", lab::text(&wrote));
    let read = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).expect("JSON");
    assert_eq!(parsed["matched"], 1, "{parsed}");
    assert_eq!(parsed["read_by"], "commit", "{parsed}");
}

#[test]
fn a_commit_read_under_a_pull_request_finds_a_note_written_as_that_number() {
    // `--pr 14` on an ordinary read matches a note stamped 14 OR one whose
    // subject is `#14`. The commit read tested only the stamp, so the same
    // ledger answered one way through `notch --pr 14` and another through
    // `notch <commit> --pr 14`.
    let checkout = checkout();
    let home = home();
    let elsewhere = tempfile::tempdir().expect("somewhere else");
    let commit = "06d778b9c1f04e2a9b0f5e8d7c3a1b2e4f607182";

    let wrote = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json",
            "notch",
            "#14",
            "-m",
            "a note written about the pull request itself",
            "--evidence",
            commit,
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0), "{}", lab::text(&wrote));

    // Today's write stamps a `#14` subject with the number as well, so take
    // the stamp away: the entries this is about are the ones already on the
    // ledger, written before the stamp existed, where the number lives in
    // the subject alone. Without this the row passes against the very code
    // it names.
    let ledger = home.path().join("ledger").join(LEDGER);
    let mut unstamped = 0;
    for file in std::fs::read_dir(&ledger).expect("read ledger") {
        let path = file.expect("entry file").path();
        if path.extension().and_then(std::ffi::OsStr::to_str) != Some("md") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read entry");
        if !text.contains("subject = \"#14\"") {
            continue;
        }
        let mut without = String::new();
        for line in text.lines().filter(|line| !line.starts_with("pr = ")) {
            without.push_str(line);
            without.push('\n');
        }
        assert_ne!(without, text, "no stamp to remove in {}", path.display());
        std::fs::write(&path, without).expect("write entry");
        unstamped += 1;
    }
    assert_eq!(
        unstamped,
        1,
        "expected one `#14` entry in {}",
        ledger.display()
    );
    // The ordinary read sees it.
    let by_pr = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", "--pr", "14", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&by_pr.stdout).expect("JSON");
    assert_eq!(
        parsed["matched"], 1,
        "the ordinary read missed it: {parsed}"
    );

    // The commit read under the same number must see the same entry.
    let by_commit = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--pr", "14", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&by_commit.stdout).expect("JSON");
    assert_eq!(
        parsed["matched"], 1,
        "the commit read did not see the note the pull-request read shows: {parsed}"
    );
    assert_eq!(parsed["read_by"], "commit", "{parsed}");

    // Control: another number finds nothing, so the match above is the
    // number and not a filter that passes everything.
    let other = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--pr", "15", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&other.stdout).expect("JSON");
    assert_eq!(parsed["matched"], 0, "{parsed}");
}

#[test]
fn a_commit_verify_checks_only_the_class_the_read_shows() {
    // `--verify` built its selection from `--dispositions` alone, so
    // `--events --verify` on a commit checked the notes the read does not
    // show: 0 entries shown, 2 checked. A count the reader cannot account
    // for is the opposite of a verification.
    let checkout = checkout();
    let home = home();
    let elsewhere = tempfile::tempdir().expect("somewhere else");
    let commit = "06d778b9c1f04e2a9b0f5e8d7c3a1b2e4f607182";

    for subject in ["feat/first-member", "feat/second-member"] {
        let wrote = knives(
            &home,
            &checkout,
            elsewhere.path(),
            &[
                "--json",
                "notch",
                subject,
                "-m",
                "a note naming the commit",
                "--evidence",
                commit,
                "--repo",
                "a-repo",
            ],
        );
        assert_eq!(wrote.status.code(), Some(0), "{}", lab::text(&wrote));
    }

    // The events read of this commit shows nothing: these are notes.
    let read = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--events", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).expect("JSON");
    assert_eq!(parsed["matched"], 0, "{parsed}");

    let verified = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &[
            "--json", "notch", commit, "--events", "--verify", "--repo", "a-repo",
        ],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&verified.stdout).expect("JSON");
    assert_eq!(
        parsed["checked"], 0,
        "an events verify checked entries the events read does not show: {parsed}"
    );

    // Control: without `--events` the same verify checks both notes, so the
    // zero above is the class filter and not a verify that counts nothing.
    let verified = knives(
        &home,
        &checkout,
        elsewhere.path(),
        &["--json", "notch", commit, "--verify", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&verified.stdout).expect("JSON");
    assert_eq!(parsed["checked"], 2, "{parsed}");
}

#[test]
fn a_write_without_pr_uses_the_tracked_pull_stamp() {
    let checkout = checkout();
    let home = home();
    lab::state_on_ledger(
        home.path(),
        LEDGER,
        "feat/alpha",
        knives::statement::StatementKind::Pull,
        Some("1157"),
    );

    let wrote = knives(
        &home,
        &checkout,
        checkout.path(),
        &[
            "--json",
            "notch",
            "feat/alpha",
            "-m",
            "uses tracked pull",
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(wrote.status.code(), Some(0));
    let written: serde_json::Value = serde_json::from_slice(&wrote.stdout).expect("JSON");
    assert_eq!(written["wrote"]["pr"], 1157);
}

#[test]
fn a_subject_read_shows_that_refs_chronology_and_a_bare_read_windows_the_repo() {
    let checkout = checkout();
    let home = home();
    lab::state_on_ledger(
        home.path(),
        LEDGER,
        "feat/alpha",
        knives::statement::StatementKind::Pull,
        Some("1157"),
    );

    for index in 0..42 {
        let text = format!("entry {index}");
        let subject = if index % 2 == 0 {
            "feat/alpha"
        } else {
            "feat/beta"
        };
        let wrote = knives(
            &home,
            &checkout,
            checkout.path(),
            &["--text", "notch", subject, "-m", &text, "--repo", "a-repo"],
        );
        assert_eq!(wrote.status.code(), Some(0));
    }

    // A bare read windows to the newest 20 and says how many it did not show.
    let bare = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--json", "notch", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&bare.stdout).expect("JSON");
    // A bare read windows to the newest 20 notes and says how many it did not show.
    assert_eq!(parsed["matched"], 42);
    assert_eq!(parsed["entries"].as_array().expect("array").len(), 20);
    assert_eq!(parsed["entries"][0]["text"], "entry 22");

    // A subject read is not windowed: it is that ref's whole chronology.
    let subject = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--json", "notch", "feat/alpha", "--repo", "a-repo"],
    );
    // The statement event is part of feat/alpha's chronology too.
    let parsed: serde_json::Value = serde_json::from_slice(&subject.stdout).expect("JSON");
    assert_eq!(parsed["matched"], 22);
    assert_eq!(parsed["entries"].as_array().expect("array").len(), 22);

    // A pull-request read is not windowed either: it is that pull request's
    // whole chronology.
    let pull_request = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--json", "notch", "--pr", "1157", "--repo", "a-repo"],
    );
    // The statement event itself is unstamped, so the pull request's chronology
    // is the 21 notes it stamped.
    let parsed: serde_json::Value = serde_json::from_slice(&pull_request.stdout).expect("JSON");
    assert_eq!(parsed["matched"], 21);
    assert_eq!(parsed["entries"].as_array().expect("array").len(), 21);
}

#[test]
fn an_unreadable_ledger_is_incomplete_and_an_unknown_repo_is_usage() {
    let checkout = checkout();
    let home = home();

    // Given: a ledger directory holding a file that is not an entry
    let ledger = home.path().join("ledger").join(LEDGER);
    std::fs::create_dir_all(&ledger).expect("ledger directory");
    std::fs::write(
        ledger.join("20260815T221403.000000000Z-0000.md"),
        "not a ledger entry at all\n",
    )
    .expect("corrupt entry");

    // When / Then: reading it cannot answer, and says so with exit 3
    let broken = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--text", "notch", "--repo", "a-repo"],
    );
    assert_eq!(broken.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&broken.stderr).contains("0000.md"),
        "the error must name the entry file; was: {}",
        String::from_utf8_lossy(&broken.stderr)
    );

    // And: a repo nobody manages is a usage error, naming the ones we do
    let unknown = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--text", "notch", "--repo", "nope"],
    );
    assert_eq!(unknown.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("a-repo"),
        "was: {}",
        String::from_utf8_lossy(&unknown.stderr)
    );
}

#[test]
fn a_verify_past_an_entry_it_cannot_read_is_incomplete_and_names_it() {
    // Given: a note, and an entry of a kind a newer knives writes.
    let checkout = checkout();
    let home = home();
    let wrote = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--text", "notch", "--repo", "a-repo", "-m", "a note"],
    );
    assert!(wrote.status.success(), "{}", stdout(&wrote));
    let unknown = "20990101T000000.000000000Z-0000.md";
    std::fs::write(
        home.path().join("ledger").join(LEDGER).join(unknown),
        "+++\nts = \"2099-01-01T00:00:00Z\"\nowner = \"x\"\nkind = \"verdict\"\n+++\nv\n",
    )
    .expect("an entry of an unknown kind");

    for format in ["--json", "--text"] {
        // When: the ledger's evidence is verified.
        let verified = knives(
            &home,
            &checkout,
            checkout.path(),
            &[format, "notch", "--repo", "a-repo", "--verify"],
        );

        // Then: it did not check everything, and says which file it passed.
        let out = stdout(&verified);
        assert_eq!(verified.status.code(), Some(3), "{format}: {out}");
        assert!(out.contains(unknown), "{format}: {out}");
    }
    let verified = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--json", "notch", "--repo", "a-repo", "--verify"],
    );
    let report: serde_json::Value = serde_json::from_slice(&verified.stdout).expect("JSON");
    assert_eq!(report["checked"], 1, "{report}");
    assert_eq!(
        report["problems"].as_array().map(Vec::len),
        Some(1),
        "{report}"
    );
}

#[test]
fn only_a_note_about_a_branch_reads_the_ledger_for_its_stated_pull_request() {
    // Given: a ledger holding a file that is not an entry
    let checkout = checkout();
    let home = home();
    let ledger = home.path().join("ledger").join(LEDGER);
    std::fs::create_dir_all(&ledger).expect("ledger directory");
    std::fs::write(
        ledger.join("20260815T221403.000000000Z-0000.md"),
        "not a ledger entry at all\n",
    )
    .expect("corrupt entry");
    let write = |args: &[&str]| knives(&home, &checkout, checkout.path(), args);

    // When / Then: a note that asks nothing about a branch's statements is an
    // append, and an append reads no entry
    for args in [
        &[
            "--text",
            "notch",
            "--repo",
            "a-repo",
            "-m",
            "about the fork",
        ][..],
        &[
            "--text",
            "notch",
            "#1157",
            "--repo",
            "a-repo",
            "-m",
            "about a pull request",
        ][..],
        &[
            "--text",
            "notch",
            "feat/alpha",
            "--pr",
            "1157",
            "--repo",
            "a-repo",
            "-m",
            "numbered",
        ][..],
    ] {
        let written = write(args);
        assert_eq!(
            written.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&written.stderr)
        );
    }

    // And: a note about a branch with no number asks for its stated pull
    // request, so it cannot answer and says which file stopped it
    let branch = write(&[
        "--text",
        "notch",
        "feat/alpha",
        "--repo",
        "a-repo",
        "-m",
        "about a branch",
    ]);
    assert_eq!(branch.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&branch.stderr).contains("0000.md"),
        "the error must name the entry file; was: {}",
        String::from_utf8_lossy(&branch.stderr)
    );
}

#[test]
fn a_read_of_a_repo_with_no_ledger_yet_is_success_and_says_so() {
    let checkout = checkout();
    let home = home();
    let empty = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--text", "notch", "--repo", "a-repo"],
    );
    assert_eq!(empty.status.code(), Some(0));
    assert!(
        stdout(&empty).contains("no notches"),
        "was: {}",
        stdout(&empty)
    );
}

#[test]
fn a_read_never_asks_who_is_reading_and_a_write_is_stopped_by_an_unreadable_state() {
    // Resolving who is acting reads state.json (a terminal user inside a fork
    // is named by the fork's claims). A read writes nothing in anyone's name,
    // so an unreadable state file is not its problem; a write is stopped by it.
    let checkout = checkout();
    let home = home();
    std::fs::write(home.path().join("state.json"), "{not json").expect("corrupt state");
    let anonymous = |args: &[&str]| {
        lab::knives_command(
            &checkout.path().join("a-repo"),
            home.path(),
            checkout.path(),
            args,
        )
        .output()
        .expect("run knives")
    };

    for read in [
        &["--text", "notch"][..],
        &["--text", "notch", "--verify"],
        &["--text", "notch", "--events"],
    ] {
        let output = anonymous(read);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{read:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains("state.json"),
            "{read:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let write = anonymous(&["--text", "notch", "feat/alpha", "-m", "a note"]);
    assert_eq!(write.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&write.stderr).contains("state.json"),
        "was: {}",
        String::from_utf8_lossy(&write.stderr)
    );
}

#[test]
fn an_empty_subject_is_usage_and_does_not_write_a_nameless_entry() {
    let checkout = checkout();
    let home = home();

    let empty_read = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--text", "notch", "", "--repo", "a-repo"],
    );
    assert_eq!(empty_read.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&empty_read.stderr).contains("subject"),
        "was: {}",
        String::from_utf8_lossy(&empty_read.stderr)
    );

    let empty_write = knives(
        &home,
        &checkout,
        checkout.path(),
        &[
            "--text",
            "notch",
            "",
            "-m",
            "must name a branch",
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(empty_write.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&empty_write.stderr).contains("subject"),
        "was: {}",
        String::from_utf8_lossy(&empty_write.stderr)
    );

    let whitespace_write = knives(
        &home,
        &checkout,
        checkout.path(),
        &[
            "--text",
            "notch",
            " ",
            "-m",
            "must name a branch",
            "--repo",
            "a-repo",
        ],
    );
    assert_eq!(whitespace_write.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&whitespace_write.stderr).contains("subject"),
        "was: {}",
        String::from_utf8_lossy(&whitespace_write.stderr)
    );

    let ledger = knives(
        &home,
        &checkout,
        checkout.path(),
        &["--json", "notch", "--repo", "a-repo"],
    );
    let parsed: serde_json::Value = serde_json::from_slice(&ledger.stdout).expect("JSON");
    assert_eq!(parsed["matched"], 0);
}

#[test]
fn an_empty_message_is_usage_and_does_not_write_a_note_with_no_text() {
    // Given: a repo whose ledger holds nothing yet.
    let checkout = checkout();
    let home = home();
    let note = |message: &str| {
        knives(
            &home,
            &checkout,
            checkout.path(),
            &[
                "--text",
                "notch",
                "feat/log-queue",
                "--evidence",
                "06d778b9",
                "-m",
                message,
                "--repo",
                "a-repo",
            ],
        )
    };
    let matched = || {
        let ledger = knives(
            &home,
            &checkout,
            checkout.path(),
            &["--json", "notch", "--repo", "a-repo"],
        );
        let parsed: serde_json::Value = serde_json::from_slice(&ledger.stdout).expect("JSON");
        parsed["matched"].clone()
    };

    for blank in ["", "   ", "\n"] {
        // When: a note is written with evidence and a message that is empty
        // or only whitespace, as `-m "$(cat file)"` passes after a `cat`
        // that failed.
        let output = note(blank);

        // Then: a usage error that names the flag, and no note is written:
        // its evidence and anchor would say what it is about, and nothing
        // would say what happened.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{blank:?}: {stderr}");
        assert!(
            stderr.contains("--message")
                && stderr.contains("a note must hold text, not be empty or only whitespace"),
            "{blank:?}: {stderr}"
        );
        assert_eq!(matched(), 0, "{blank:?}");
    }

    // When (control): the same command with text.
    let output = note("pushed round 6");

    // Then: the note is written with that text.
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(matched(), 1);
    let shown = stdout(&knives(
        &home,
        &checkout,
        checkout.path(),
        &["--text", "notch", "--repo", "a-repo"],
    ));
    assert!(shown.contains("pushed round 6"), "was: {shown}");
}

/// A registry naming the lab's fork `demo` by its upstream.
fn lab_home(lab: &lab::Lab) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\n",
            lab.upstream.display()
        ),
    )
    .expect("write registry");
    home
}

/// `knives --json notch <subject> -m … [--evidence <each>] --repo demo`, run in
/// the lab's work checkout.
fn notch_in(lab: &lab::Lab, home: &tempfile::TempDir, subject: &str, evidence: &[&str]) -> Output {
    let mut args = vec![
        "--json",
        "notch",
        subject,
        "-m",
        "PR head pushed",
        "--repo",
        "demo",
    ];
    for &item in evidence {
        args.extend(["--evidence", item]);
    }
    lab::knives_command(&lab.work, home.path(), lab.temp_path(), &args)
        .env("KNIVES_OWNER", "ses_fff688")
        .output()
        .expect("run knives")
}

/// The anchor of the entry a successful JSON write reports; `None` when the
/// entry has none.
fn written_anchor(output: &Output) -> Option<String> {
    assert_eq!(output.status.code(), Some(0), "{}", lab::text(output));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON");
    parsed["wrote"]
        .get("anchor")
        .map(|anchor| anchor.as_str().expect("an anchor is a string").to_owned())
}

/// `fix-stale` here at one commit and on origin at another that no ancestry
/// joins: what a clone's bookmark keeps when another clone rewrote the branch
/// and pushed it, and this clone fetched without moving its own. Its commit
/// here, then on origin.
fn stale_bookmark(lab: &lab::Lab) -> (String, String) {
    lab.branch("fix-stale", "stale.txt", "the head this clone last made\n");
    lab.foreign_origin_branch(
        "main@origin",
        "fix-stale",
        "the head another clone pushed\n",
    );
    lab.jj_work(["git", "fetch", "--remote", "origin"]);
    let here = lab::commit_at(lab, "fix-stale").as_str().to_owned();
    let origin = lab::commit_at(lab, "fix-stale@origin").as_str().to_owned();
    assert_ne!(here, origin, "the fixture's bookmark is not stale");
    (here, origin)
}

/// `fix-gone` only on origin, with no local bookmark: a branch another clone
/// pushed, fetched here and never tracked. Its commit on origin.
fn origin_only_bookmark(lab: &lab::Lab) -> String {
    lab.foreign_origin_branch("main@origin", "fix-gone", "pushed by another clone\n");
    lab.jj_work(["git", "fetch", "--remote", "origin"]);
    lab::commit_at(lab, "fix-gone@origin").as_str().to_owned()
}

#[test]
fn a_note_on_a_stale_bookmark_is_anchored_at_the_origin_head_its_evidence_names() {
    // Given: a local bookmark left behind origin by another clone's push.
    let lab = lab::Lab::new();
    let home = lab_home(&lab);
    let (here, origin) = stale_bookmark(&lab);

    for evidence in [origin.as_str(), &origin[..8]] {
        // When: a note names origin's head as its evidence, whole or as the
        // short id a note's text quotes.
        let wrote = notch_in(&lab, &home, "fix-stale", &[evidence]);

        // Then: the note is anchored at that head, not at the stale local
        // bookmark, and the write warns of nothing.
        assert_eq!(
            written_anchor(&wrote).as_deref(),
            Some(origin.as_str()),
            "{evidence}: anchored behind origin (local is {here}): {}",
            lab::text(&wrote)
        );
        assert!(wrote.stderr.is_empty(), "{evidence}: {}", lab::text(&wrote));
    }

    // When: a note names the local head as its evidence instead.
    let wrote = notch_in(&lab, &home, "fix-stale", &[here.as_str()]);

    // Then: it is anchored there, and nothing is warned: the writer chose that
    // head, so origin's other one is not news.
    assert_eq!(
        written_anchor(&wrote).as_deref(),
        Some(here.as_str()),
        "{}",
        lab::text(&wrote)
    );
    assert!(wrote.stderr.is_empty(), "{}", lab::text(&wrote));
}

#[test]
fn a_note_on_a_branch_only_origin_holds_is_anchored_at_the_head_its_evidence_names() {
    // Given: a branch this clone has only as `fix-gone@origin`.
    let lab = lab::Lab::new();
    let home = lab_home(&lab);
    let origin = origin_only_bookmark(&lab);

    // When: a note names origin's head as its evidence.
    let wrote = notch_in(&lab, &home, "fix-gone", &[origin.as_str()]);

    // Then: the note is anchored at that head rather than left with none.
    assert_eq!(
        written_anchor(&wrote).as_deref(),
        Some(origin.as_str()),
        "{}",
        lab::text(&wrote)
    );
    assert!(wrote.stderr.is_empty(), "{}", lab::text(&wrote));
}

#[test]
fn a_note_without_evidence_keeps_the_local_anchor_and_says_what_origin_holds() {
    // Given: a stale bookmark, a branch only origin holds, and (the control) a
    // branch whose local bookmark is what it pushed to origin.
    let lab = lab::Lab::new();
    let home = lab_home(&lab);
    let (here, origin) = stale_bookmark(&lab);
    let gone = origin_only_bookmark(&lab);
    lab.branch("fix-pushed", "pushed.txt", "pushed\n");
    lab.push_branch("fix-pushed");
    let pushed = lab::commit_at(&lab, "fix-pushed").as_str().to_owned();

    // When: a note on the stale bookmark names no evidence.
    let stale = notch_in(&lab, &home, "fix-stale", &[]);

    // Then: it is anchored at the local bookmark, as before, and the write
    // warns that origin holds another head, and how to anchor there.
    assert_eq!(
        written_anchor(&stale).as_deref(),
        Some(here.as_str()),
        "{}",
        lab::text(&stale)
    );
    let warned = String::from_utf8_lossy(&stale.stderr);
    assert!(
        warned.contains(&format!(
            "warning: fix-stale is at {} here but on origin at {}, so this note is anchored at \
             {}; name the head it is about with --evidence to anchor it there",
            &here[..12],
            &origin[..12],
            &here[..12]
        )),
        "{warned}"
    );

    // When: a note on the branch only origin holds names no evidence.
    let missing = notch_in(&lab, &home, "fix-gone", &[]);

    // Then: it has no anchor, as before, and the write says so.
    assert_eq!(written_anchor(&missing), None, "{}", lab::text(&missing));
    let warned = String::from_utf8_lossy(&missing.stderr);
    assert!(
        warned.contains(&format!(
            "warning: fix-gone resolves to no commit here but is on origin at {}, so this note \
             has no anchor; name the head it is about with --evidence to anchor it there",
            &gone[..12]
        )),
        "{warned}"
    );

    // When (control): a note on the branch whose local bookmark origin holds.
    let agreed = notch_in(&lab, &home, "fix-pushed", &[]);

    // Then: anchored at its tip, with nothing to warn of.
    assert_eq!(
        written_anchor(&agreed).as_deref(),
        Some(pushed.as_str()),
        "{}",
        lab::text(&agreed)
    );
    assert!(agreed.stderr.is_empty(), "{}", lab::text(&agreed));
}

#[test]
fn evidence_that_is_no_head_of_the_subject_does_not_anchor_the_note() {
    // Given: a stale bookmark, and a branch whose local bookmark origin holds.
    let lab = lab::Lab::new();
    let home = lab_home(&lab);
    let (here, origin) = stale_bookmark(&lab);
    lab.branch("fix-pushed", "pushed.txt", "pushed\n");
    lab.push_branch("fix-pushed");
    let pushed = lab::commit_at(&lab, "fix-pushed").as_str().to_owned();
    // The commit a placement note cites: the trunk a reproduction ran on,
    // which every branch here holds and none is at.
    let trunk = lab::commit_at(&lab, "main@origin").as_str().to_owned();

    // When: a note on each cites the trunk commit as its evidence.
    let stale = notch_in(&lab, &home, "fix-stale", &[trunk.as_str()]);
    let agreed = notch_in(&lab, &home, "fix-pushed", &[trunk.as_str()]);

    // Then: neither is anchored at the trunk. The stale one keeps its local
    // anchor and warns that origin holds another head; the other is anchored
    // at its tip with nothing to warn of.
    assert_eq!(
        written_anchor(&stale).as_deref(),
        Some(here.as_str()),
        "{}",
        lab::text(&stale)
    );
    assert!(
        String::from_utf8_lossy(&stale.stderr).contains(&format!(
            "warning: fix-stale is at {} here but on origin at {}",
            &here[..12],
            &origin[..12]
        )),
        "{}",
        lab::text(&stale)
    );
    assert_eq!(
        written_anchor(&agreed).as_deref(),
        Some(pushed.as_str()),
        "{}",
        lab::text(&agreed)
    );
    assert!(agreed.stderr.is_empty(), "{}", lab::text(&agreed));
}

/// `knives --json notch <subject> --verify --repo demo` in the lab's work
/// checkout: its exit code, how many entries it checked, and the `what` of
/// each flag it raised.
fn verified(
    lab: &lab::Lab,
    home: &tempfile::TempDir,
    subject: &str,
) -> (Option<i32>, u64, Vec<String>) {
    verify_outcome(
        &verify_command(lab, home, subject)
            .output()
            .expect("run knives"),
    )
}

/// The unrun command [`verified`] runs.
fn verify_command(
    lab: &lab::Lab,
    home: &tempfile::TempDir,
    subject: &str,
) -> std::process::Command {
    let args = ["--json", "notch", subject, "--verify", "--repo", "demo"];
    lab::knives_command(&lab.work, home.path(), lab.temp_path(), &args)
}

/// What [`verified`] reads of a verify's `output`.
fn verify_outcome(output: &Output) -> (Option<i32>, u64, Vec<String>) {
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("verify emits JSON ({error}): {}", lab::text(output)));
    let flags: Vec<String> = report["flags"]
        .as_array()
        .expect("a verify report lists its flags")
        .iter()
        .map(|flag| flag["what"].as_str().expect("a flag says what").to_owned())
        .collect();
    let checked = report["checked"].as_u64().expect("a verify report counts");
    (output.status.code(), checked, flags)
}

#[test]
fn a_verify_flags_what_one_state_shows_while_a_rewrite_lands_during_it() {
    // Given: a note on a branch only the local bookmark holds, whose evidence
    // names its tip, where the note is anchored. It verifies. The sol
    // reviewer's INFRA-10245 finding: verify listed the visible commits at
    // one operation and read the subject's tips at another.
    let lab = lab::Lab::new();
    let home = lab_home(&lab);
    lab.branch("fix-reworded", "reworded.txt", "reworded\n");
    let head = lab::commit_at(&lab, "fix-reworded").as_str().to_owned();
    let noted = notch_in(&lab, &home, "fix-reworded", &[head.as_str()]);
    assert_eq!(written_anchor(&noted).as_deref(), Some(head.as_str()));
    let before = verified(&lab, &home, "fix-reworded");
    assert_eq!(before, (Some(0), 1, Vec::new()));

    // When: a verify has listed the visible commits, and before it goes on,
    // the tip is reworded: the anchor is hidden, and the bookmark is at the
    // rewrite.
    let holding = lab::Holding::after_query("all()");
    let child = holding
        .hold(&mut verify_command(&lab, &home, "fix-reworded"))
        .unwrap_or_else(|output| {
            panic!(
                "the verify ended before it listed the visible commits: {}",
                lab::text(&output)
            )
        });
    lab.jj_work(["describe", "fix-reworded", "-m", "fix-reworded, reworded"]);
    let during = verify_outcome(&holding.release(child));

    // Then: it flags what one state shows: nothing, as before the rewrite,
    // or the evidence and the anchor gone, as after it. The bookmark's move
    // alone is what no state shows: the anchor visible beside the rewrite.
    let after = verified(&lab, &home, "fix-reworded");
    assert_eq!(
        after,
        (
            Some(1),
            1,
            vec![
                format!("evidence {head} not found in this repository"),
                format!("anchor {head} vanished"),
            ]
        )
    );
    assert!(
        during == before || during == after,
        "the verify mixed two states: it gave {during:?}, where the state before the rewrite \
         gives {before:?} and the state after it gives {after:?}"
    );
}

#[test]
fn a_fresh_note_at_the_origin_head_verifies_while_no_ref_moves() {
    // Given: a note its evidence anchored at origin's head, beside a stale
    // local bookmark. The reviewer's
    // `sol193_fresh_remote_tip_note_verifies_without_moving_refs`.
    let lab = lab::Lab::new();
    let home = lab_home(&lab);
    let (_, origin) = stale_bookmark(&lab);
    let wrote = notch_in(&lab, &home, "fix-stale", &[origin.as_str()]);
    assert_eq!(
        written_anchor(&wrote).as_deref(),
        Some(origin.as_str()),
        "{}",
        lab::text(&wrote)
    );
    // The entry records the ref its evidence chose: origin's.
    let parsed: serde_json::Value = serde_json::from_slice(&wrote.stdout).expect("JSON");
    assert_eq!(
        parsed["wrote"]["anchor_ref"], "fix-stale@origin",
        "{parsed}"
    );

    // When: it is verified at once, with no ref moved.
    let (code, checked, flags) = verified(&lab, &home, "fix-stale");

    // Then: it verifies. Origin's head, where the note is anchored, is where
    // it was; the local bookmark was elsewhere when the note was written.
    assert_eq!((code, checked), (Some(0), 1), "{flags:?}");
    assert!(flags.is_empty(), "{flags:?}");
}

#[test]
fn a_note_fails_verify_once_the_tip_it_was_anchored_at_moves() {
    // Given: a note its evidence anchored at origin's head beside a stale
    // local bookmark, and a note with no evidence on a pushed branch, which
    // is anchored at its local bookmark. Each verifies.
    let lab = lab::Lab::new();
    let home = lab_home(&lab);
    let (_, origin) = stale_bookmark(&lab);
    lab.branch("fix-pushed", "pushed.txt", "pushed\n");
    lab.push_branch("fix-pushed");
    let pushed = lab::commit_at(&lab, "fix-pushed").as_str().to_owned();
    let noted = notch_in(&lab, &home, "fix-stale", &[origin.as_str()]);
    assert_eq!(written_anchor(&noted).as_deref(), Some(origin.as_str()));
    let noted = notch_in(&lab, &home, "fix-pushed", &[]);
    assert_eq!(written_anchor(&noted).as_deref(), Some(pushed.as_str()));
    assert_eq!(verified(&lab, &home, "fix-stale"), (Some(0), 1, Vec::new()));
    assert_eq!(
        verified(&lab, &home, "fix-pushed"),
        (Some(0), 1, Vec::new())
    );

    // When: another clone pushes fix-stale on past the head the note names,
    // and this clone fetches it.
    let second = &lab.second;
    lab::jj(second, ["new", "fix-stale", "-m", "origin moves on"]);
    std::fs::write(second.join("moved.txt"), "moved\n").expect("write the next head");
    lab::jj(second, ["bookmark", "set", "fix-stale", "-r", "@"]);
    lab::jj(second, ["new"]);
    lab::jj(
        second,
        [
            "git",
            "push",
            "--remote",
            "origin",
            "--bookmark",
            "fix-stale",
        ],
    );
    lab.jj_work(["git", "fetch", "--remote", "origin"]);
    let moved = lab::commit_at(&lab, "fix-stale@origin").as_str().to_owned();
    assert_ne!(moved, origin, "origin did not move");

    // Then: that note's anchor moved, and the flag names origin's tip, which
    // the note was anchored at.
    let expected = format!("anchor moved: {origin} -> {moved} (fix-stale@origin)");
    assert_eq!(
        verified(&lab, &home, "fix-stale"),
        (Some(1), 1, vec![expected])
    );

    // When: fix-pushed's local bookmark moves on, not pushed yet.
    lab::extend_branch(&lab, "fix-pushed", "more.txt", "more\n");
    let advanced = lab::commit_at(&lab, "fix-pushed").as_str().to_owned();

    // Then: the note anchored at the local bookmark moved, though origin
    // still holds the commit it is anchored at.
    let expected = format!("anchor moved: {pushed} -> {advanced} (fix-pushed)");
    assert_eq!(
        verified(&lab, &home, "fix-pushed"),
        (Some(1), 1, vec![expected])
    );
}

#[test]
fn a_note_whose_evidence_named_the_local_tip_fails_verify_once_that_bookmark_moves() {
    // Given: a pushed branch, and two notes on it: one whose evidence names
    // its tip, which the local bookmark and origin both hold, and one with no
    // evidence. The reviewer's
    // `sol2_full_local_tip_evidence_must_not_hide_a_real_local_move`.
    let lab = lab::Lab::new();
    let home = lab_home(&lab);
    lab.branch("fix-explicit", "explicit.txt", "explicit\n");
    lab.push_branch("fix-explicit");
    let head = lab::commit_at(&lab, "fix-explicit").as_str().to_owned();
    let explicit = notch_in(&lab, &home, "fix-explicit", &[head.as_str()]);
    assert_eq!(written_anchor(&explicit).as_deref(), Some(head.as_str()));
    let automatic = notch_in(&lab, &home, "fix-explicit", &[]);
    assert_eq!(written_anchor(&automatic).as_deref(), Some(head.as_str()));
    // The evidence chose the local bookmark, the first of the refs at its
    // commit.
    let parsed: serde_json::Value = serde_json::from_slice(&explicit.stdout).expect("JSON");
    assert_eq!(parsed["wrote"]["anchor_ref"], "fix-explicit", "{parsed}");
    assert_eq!(
        verified(&lab, &home, "fix-explicit"),
        (Some(0), 2, Vec::new())
    );

    // When: the local bookmark moves on, not pushed; origin still holds the
    // head both notes are anchored at.
    lab::extend_branch(&lab, "fix-explicit", "more.txt", "more\n");
    let advanced = lab::commit_at(&lab, "fix-explicit").as_str().to_owned();

    // Then: both notes are flagged, the one its evidence anchored too.
    let expected = format!("anchor moved: {head} -> {advanced} (fix-explicit)");
    assert_eq!(
        verified(&lab, &home, "fix-explicit"),
        (Some(1), 2, vec![expected.clone(), expected])
    );
}

#[test]
fn a_note_on_a_local_only_branch_fails_verify_once_it_moves_past_what_it_pushed() {
    // Given: two notes, with evidence and without, on a branch only the
    // local bookmark holds. The reviewer's
    // `sol2_unique_local_anchor_must_not_switch_to_a_later_pushed_remote`.
    let lab = lab::Lab::new();
    let home = lab_home(&lab);
    lab.branch("fix-unique", "unique.txt", "unique\n");
    let head = lab::commit_at(&lab, "fix-unique").as_str().to_owned();
    let explicit = notch_in(&lab, &home, "fix-unique", &[head.as_str()]);
    assert_eq!(written_anchor(&explicit).as_deref(), Some(head.as_str()));
    let automatic = notch_in(&lab, &home, "fix-unique", &[]);
    assert_eq!(written_anchor(&automatic).as_deref(), Some(head.as_str()));

    // When: the branch is pushed, then its local bookmark moves on.
    lab.push_branch("fix-unique");
    lab::extend_branch(&lab, "fix-unique", "more.txt", "more\n");
    let advanced = lab::commit_at(&lab, "fix-unique").as_str().to_owned();

    // Then: both notes are flagged. Origin's later copy of the head does not
    // stand in for the local bookmark they were read from.
    let expected = format!("anchor moved: {head} -> {advanced} (fix-unique)");
    assert_eq!(
        verified(&lab, &home, "fix-unique"),
        (Some(1), 2, vec![expected.clone(), expected])
    );
}
