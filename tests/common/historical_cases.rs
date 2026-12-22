//! Additional rows share the one History/Lab fixture in the integration target.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Output;

use knives::ids::CommitId;
use knives::ledger::{Entry, Kind, Ledger};
use knives::release_model::{UNCHECKED_DELIMITER, UNCHECKED_NO_MATCH, UNCHECKED_WRITE_ABSENT};
use serde_json::Value;
use tempfile::TempDir;

use super::{
    CaptureCommand as _, FixtureShape, History, INHERITED, M1, M2, RELEASE, compose, fixture,
    fixture_profile, lab, ledger_entries, on, publication, publish, ran, replace_event, run, text,
};
use lab::{Lab, ReleaseOutput, commit_at, reports_inconclusive};

pub(crate) fn invoke(history: &History, binary: &Path, args: &[&str]) -> Output {
    lab::knives_command_with_binary(
        history.lab.work_path(),
        (history.home.path(), history.lab.temp_path()),
        args,
        binary,
    )
    .env("KNIVES_OWNER", "historical-recorder")
    .env(
        "PATH",
        super::forge_shim::path_with_gh_shim(&history.lab.temp_path().join("historical-forge")),
    )
    .env("XDG_CACHE_HOME", history.home.path().join("forge-cache"))
    .captured_output()
    .expect("run the explicit binary")
}

pub(crate) fn invoke_release(history: &History, binary: &Path, args: &[&str]) -> Output {
    lab::release_command_with_binary(
        (&history.lab, &history.home),
        ReleaseOutput::Text,
        args,
        binary,
    )
    .env("KNIVES_OWNER", "historical-recorder")
    .captured_output()
    .expect("run the explicit release binary")
}

pub(crate) fn exact(output: &Output, status: i32) {
    assert_eq!(output.status.code(), Some(status), "{}", text(output));
}

pub(crate) fn raw_entries(home: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let root = lab::ledger_path(home);
    if !root.exists() {
        return BTreeMap::new();
    }
    std::fs::read_dir(&root)
        .expect("read fixture entries")
        .map(|entry| {
            let path = entry.expect("entry path").path();
            (path.file_name().expect("entry name").into(), path)
        })
        .filter(|(_, path)| path.extension().is_some_and(|extension| extension == "md"))
        .map(|(name, path)| (name, std::fs::read(path).expect("read raw entry")))
        .collect()
}

pub(crate) fn entry_file(home: &Path, event: &Entry) -> PathBuf {
    Ledger::at(lab::ledger_path(home))
        .entry_reads()
        .expect("entry paths")
        .into_iter()
        .find_map(|(path, candidate)| (candidate.expect("valid entry") == *event).then_some(path))
        .expect("the actual event file")
}

fn frontmatter(bytes: &[u8]) -> toml::Value {
    let source = std::str::from_utf8(bytes).expect("UTF-8 entry");
    let (header, _) = source
        .strip_prefix("+++\n")
        .expect("TOML frontmatter")
        .split_once("\n+++")
        .expect("closed frontmatter");
    toml::from_str(header).expect("generic TOML frontmatter")
}

fn objects_with_kind<'a>(value: &'a Value, kind: &str, into: &mut Vec<&'a Value>) {
    match value {
        Value::Object(object) => {
            if object.get("kind").and_then(Value::as_str) == Some(kind) {
                into.push(value);
            }
            for value in object.values() {
                objects_with_kind(value, kind, into);
            }
        }
        Value::Array(values) => {
            for value in values {
                objects_with_kind(value, kind, into);
            }
        }
        _ => {}
    }
}

pub(crate) fn git_facts(lab: &Lab, commit: &CommitId) -> (String, Vec<String>) {
    let facts = lab::git_output(
        lab.work_path(),
        ["show", "-s", "--format=%H %T %P", commit.as_str()],
    );
    let mut fields = facts.split_whitespace();
    assert_eq!(fields.next(), Some(commit.as_str()));
    let tree = fields.next().expect("tree ID").to_owned();
    let parents = fields.map(str::to_owned).collect();
    (tree, parents)
}

pub(crate) fn share_history(history: &History) -> PathBuf {
    let remote = history.lab.temp_path().join("historical-ledger.git");
    assert!(!remote.exists(), "each fixture owns its ledger transport");
    lab::git_output(
        history.lab.temp_path(),
        ["init", "--bare", remote.to_str().expect("ledger path")],
    );
    let registry = history.home.path().join("repos.toml");
    let source = std::fs::read_to_string(&registry).expect("registry");
    std::fs::write(&registry, format!("{source}ledger = \"acme/ledger\"\n"))
        .expect("bind the disposable ledger transport");
    lab::share(history.home.path(), "historical-first", &remote);
    remote
}

pub(crate) fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create snapshot directory");
    for entry in std::fs::read_dir(from).expect("read snapshot input") {
        let entry = entry.expect("snapshot path");
        let target = to.join(entry.file_name());
        let kind = entry.file_type().expect("snapshot file type");
        if kind.is_dir() {
            copy_tree(&entry.path(), &target);
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(entry.path()).expect("symlink"), target)
                .expect("copy fixture symlink");
        } else {
            std::fs::copy(entry.path(), target).expect("copy fixture bytes and permissions");
        }
    }
}

/// Roll back only this disposable fixture, after a completed control command.
/// Unlike H6's clone, this is a byte snapshot, never an independent-machine proof.
#[derive(Debug)]
pub(crate) struct Snapshot {
    root: TempDir,
    paths: Vec<PathBuf>,
}

impl Snapshot {
    pub(super) fn take(history: &History) -> Self {
        Self::take_in(history, history.lab.work_path())
    }

    pub(super) fn take_in(history: &History, checkout: &Path) -> Self {
        let root = tempfile::Builder::new()
            .prefix("historical-control-")
            .tempdir_in(history.lab.temp_path())
            .expect("control snapshot");
        let mut paths = vec![
            checkout.to_owned(),
            history.lab.temp_origin(),
            history.lab.upstream.clone(),
            history.home.path().to_owned(),
        ];
        let ledger = history.lab.temp_path().join("historical-ledger.git");
        if ledger.exists() {
            paths.push(ledger);
        }
        for (index, path) in paths.iter().enumerate() {
            copy_tree(path, &root.path().join(index.to_string()));
        }
        Self { root, paths }
    }

    pub(super) fn restore(&self) {
        for (index, path) in self.paths.iter().enumerate() {
            lab::historical_capture::record_before_removal(path, "control-restore");
            std::fs::remove_dir_all(path).expect("remove only the fixture path this snapshot owns");
            copy_tree(&self.root.path().join(index.to_string()), path);
        }
    }
}

/// The snapshot's copies are recorded just before its directory is removed.
/// It is not kept to its case's end: it sits in the lab's scan root.
impl Drop for Snapshot {
    fn drop(&mut self) {
        lab::historical_capture::record_before_removal(self.root.path(), "control-snapshot");
    }
}

pub(crate) fn ordinary_unknown_parent_refusal() {
    let history = fixture(false);
    let before = super::retention_refs(&history.lab);
    let output = history.untouched(&["cut", "--at", history.p2.as_str()]);
    assert!(text(&output).contains("parent"), "{}", text(&output));
    assert_eq!(super::retention_refs(&history.lab), before);
}

pub(crate) fn remaining_evidence_refusals() {
    // E5a: a real recorded write of this fixed name on a different history.
    let history = fixture(false);
    let wrong = compose(
        &history.lab,
        &[history.w0.as_str()],
        &[
            ("fix.txt", "predecessor retained fix\n"),
            ("wrong.txt", "different history\n"),
        ],
    );
    publish(&history.lab);
    publication(&history.lab, &history.home, &wrong);
    ran(&run(
        &history.lab,
        &history.home,
        &["cut", "--at", wrong.as_str()],
    ));
    history.lab.jj_work([
        "bookmark",
        "set",
        RELEASE,
        "-r",
        history.p2.as_str(),
        "--allow-backwards",
    ]);
    publish(&history.lab);
    let mut args = history.args();
    args[4] = wrong.as_str();
    let output = history.untouched(&args);
    assert!(
        text(&output).contains(wrong.as_str()) && text(&output).contains("not strictly"),
        "{}",
        text(&output)
    );
    // E5b: held and published, but no cut record of this predecessor.
    let history = fixture(false);
    publication(&history.lab, &history.home, &history.m1);
    let mut args = history.args();
    args[4] = history.m1.as_str();
    history.untouched(&args);
    // E5d: the predecessor's actual ordinary record belongs to another name.
    let history = fixture(false);
    publication(&history.lab, &history.home, &history.w0);
    let original = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| {
            entry.evidence.first() == Some(&history.w0.to_string()) && entry.kind.is_event()
        })
        .expect("W0 cut");
    let mut other = original.clone();
    other.subject = Some("other-release".to_owned());
    other.text = other
        .text
        .replacen("cut integration ", "cut other-release ", 1);
    replace_event(&history.home, &original, &other);
    let mut args = history.args();
    args[4] = history.w0.as_str();
    history.untouched(&args);
    // E7: exact set, not merely a subset, and not duplicate arguments.
    for extra in [false, true] {
        let history = fixture(false);
        let extra_member = on(
            &history.lab,
            "feat/extra",
            &[history.p1.as_str()],
            &[("extra.txt", "extra\n")],
        );
        let mut args = history.args();
        if extra {
            args.extend(["--member", extra_member.as_str()]);
        } else {
            args.drain(7..9);
        }
        history.untouched(&args);
    }
    // E8: record the real parent by the supported ordinary one-parent route.
    let history = fixture(false);
    publication(&history.lab, &history.home, &history.m1);
    ran(&run(
        &history.lab,
        &history.home,
        &["cut", "--at", history.m1.as_str()],
    ));
    let output = history.untouched(&history.args());
    assert!(
        text(&output).contains("carrier") || text(&output).contains("recorded write"),
        "{}",
        text(&output)
    );
    // E10a: the branch ref alone is not publication evidence.
    let history = fixture_profile(FixtureShape {
        p2_note: false,
        ..FixtureShape::default()
    });
    history.untouched(&history.args());
    // E10b: a note is not proof that the publish remote holds this commit.
    let history = fixture(false);
    let lookalike = compose(
        &history.lab,
        &[history.m1.as_str(), history.m2.as_str()],
        &[("unpublished.txt", "not pushed\n")],
    );
    publication(&history.lab, &history.home, &lookalike);
    let tree = git_facts(&history.lab, &lookalike).0;
    let mut args = history.args();
    args[2] = lookalike.as_str();
    args[10] = &tree;
    history.untouched(&args);
}

pub(crate) fn missing_evidence_objects() {
    for kind in ["commit", "tree", "blob"] {
        let history = fixture(false);
        let object = match kind {
            "commit" => history.p1.to_string(),
            "tree" => git_facts(&history.lab, &history.m1).0,
            "blob" => lab::git_output(
                history.lab.work_path(),
                ["rev-parse", &format!("{}:m1.txt", history.m1)],
            ),
            _ => panic!("unexpected required-object fixture kind {kind}"),
        };
        assert_eq!(
            lab::git_output(history.lab.work_path(), ["cat-file", "-t", &object]),
            kind
        );
        remove_required_object(&history, &object);
        let output = history.untouched(&history.args());
        let message = text(&output);
        assert!(
            message.contains(&object) || message.contains(&object[..12]),
            "missing {kind} identity: {message}"
        );
        assert!(
            !message.contains("added line lost"),
            "unread {kind} became invented loss: {message}"
        );
    }
}

pub(crate) fn historical_command_omission_variants() {
    for (row, file, content, cause, member) in [
        ("HL1", "inherited.txt", "kept one\n", "kept two", INHERITED),
        ("HL2", "fix.txt", "reverted fix\n", "fix.txt", ""),
        ("HL3-M1", "m1.txt", "m1 one\n", "m1 two", M1),
        ("HL3-M2", "m2.txt", "m2 one\n", "m2 two", M2),
    ] {
        lab::historical_capture::case(row, || {
            // This P2 variant is created before publication. No published P2
            // commit is rewritten to produce the omission.
            let history = fixture_profile(FixtureShape {
                p2_files: &[(file, content)],
                ..FixtureShape::default()
            });
            assert_eq!(
                git_facts(&history.lab, &history.p2).1,
                vec![history.m1.to_string(), history.m2.to_string()]
            );
            let before = super::retention_refs(&history.lab);
            let output = history.untouched(&history.args());
            let output = text(&output);
            assert!(
                output.contains(cause) && output.contains(file),
                "{row}: {output}"
            );
            assert!(
                output.contains(history.p1.short()),
                "{row}: missing reference: {output}"
            );
            if !member.is_empty() {
                let commit = if member == M1 {
                    &history.m1
                } else if member == M2 {
                    &history.m2
                } else {
                    &history.inherited
                };
                assert!(
                    output.contains(member) || output.contains(commit.short()),
                    "{row}: {output}"
                );
                assert!(
                    output.contains(&format!("{file}:2")),
                    "{row}: missing lost line identity: {output}"
                );
            }
            assert_eq!(super::retention_refs(&history.lab), before);
        });
    }
}

pub(crate) fn durable_fields_and_current_stamping() {
    let history = fixture(false);
    let mut publication_times = Vec::new();
    let current_owner = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| {
            entry.kind == Kind::Event && entry.evidence.first() == Some(&history.p1.to_string())
        })
        .expect("ordinary predecessor recording actor")
        .owner;
    for (index, note) in ledger_entries(&history.home)
        .into_iter()
        .filter(|entry| entry.kind == Kind::Note)
        .enumerate()
    {
        // Explicit reader input: publication preceded the recording actor/time.
        // The captured original CLI note is retained before this restamping.
        let mut past = note.clone();
        past.ts = format!("2001-01-01T00:00:{index:02}Z");
        "fixture-publication".clone_into(&mut past.owner);
        publication_times.push(past.ts.clone());
        replace_event(&history.home, &note, &past);
    }
    let original = git_facts(&history.lab, &history.p2);
    let before_record = jiff::Timestamp::now();
    let event = history.record();
    let after_record = jiff::Timestamp::now();
    let recorded_at: jiff::Timestamp = event.ts.parse().expect("current recording timestamp");
    assert!(before_record <= recorded_at && recorded_at <= after_record);
    assert_eq!(event.owner, current_owner);
    assert!(
        !publication_times.contains(&event.ts),
        "no publication timestamp is copied"
    );
    assert!(event.text.starts_with("cut integration as "));
    let bytes =
        std::fs::read(entry_file(history.home.path(), &event)).expect("actual Historical TOML");
    let header = frontmatter(&bytes);
    assert_eq!(header["kind"].as_str(), Some("historical"));
    assert_eq!(
        header["historical"]["predecessor"].as_str(),
        Some(history.p1.as_str())
    );
    assert_eq!(
        header["historical"]["tree"].as_str(),
        Some(history.tree.as_str())
    );
    let parents: Vec<_> = header["parents"]
        .as_array()
        .expect("real parent records")
        .iter()
        .map(|parent| parent["commit"].as_str().expect("parent ID"))
        .collect();
    assert_eq!(parents, vec![history.m1.as_str(), history.m2.as_str()]);
    assert!(!parents.contains(&history.p1.as_str()));
    assert_eq!(git_facts(&history.lab, &history.p2), original);
    let output = invoke(
        &history,
        &lab::knives_binary(),
        &["--json", "notch", RELEASE, "--events", "--repo", "demo"],
    );
    exact(&output, 0);
    let report: Value = serde_json::from_slice(&output.stdout).expect("actual notch JSON");
    let mut records = Vec::new();
    objects_with_kind(&report, "historical", &mut records);
    assert_eq!(records.len(), 1, "{report}");
    assert_eq!(records[0]["historical"]["predecessor"], history.p1.as_str());
    assert_eq!(records[0]["historical"]["tree"], history.tree);
    let notes = invoke(
        &history,
        &lab::knives_binary(),
        &["--json", "notch", "--repo", "demo"],
    );
    exact(&notes, 0);
    let notes: Value = serde_json::from_slice(&notes.stdout).expect("actual notes JSON");
    let mut historical_notes = Vec::new();
    objects_with_kind(&notes, "historical", &mut historical_notes);
    assert!(
        historical_notes.is_empty(),
        "Historical became a note: {notes}"
    );
    history.assert_base(&history.m1, &history.p1);
    history.assert_base(&history.m2, &history.p1);
}

/// Two ordinary adopts, then a published plain composition on them recorded
/// with `cut --at`, which exits `exit`: the composition and the cut's output.
pub(crate) fn ordinary_sequence(history: &History, exit: i32) -> (CommitId, Output) {
    lab::edit_by_hand(
        &history.lab,
        RELEASE,
        &[("ordinary-fix.txt", "ordinary reviewed fix\n")],
    );
    ran(&run(
        &history.lab,
        &history.home,
        &["adopt", RELEASE, "--why", "fixture ordinary resolution"],
    ));
    lab::fast_forward(&history.lab, RELEASE);
    ran(&run(
        &history.lab,
        &history.home,
        &["adopt", RELEASE, "--why", "fixture fast-forward parents"],
    ));
    let adopted = commit_at(&history.lab, RELEASE);
    let commit = compose(&history.lab, &[adopted.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &commit);
    let cut = run(
        &history.lab,
        &history.home,
        &["cut", "--at", commit.as_str()],
    );
    exact(&cut, exit);
    assert!(
        ledger_entries(&history.home).iter().any(|entry| {
            entry.kind == Kind::Event
                && entry.text.starts_with("cut ")
                && entry
                    .evidence
                    .first()
                    .is_some_and(|written| written == commit.as_str())
                && entry.inherited_predecessor.as_deref() == Some(history.p1.as_str())
        }),
        "the next composition must record a new ordinary cut, not merely return already recorded"
    );
    (commit, cut)
}

pub(crate) fn ordinary_adopt_then_cut_retains_history() {
    for (file, content, cause) in [
        ("inherited.txt", "kept one\n", "kept two"),
        ("fix.txt", "reverted\n", "fix.txt"),
    ] {
        let history = fixture(false);
        history.record();
        let before = ledger_entries(&history.home);
        let (commit, _) = ordinary_sequence(&history, 0);
        for event in ledger_entries(&history.home)
            .iter()
            .filter(|event| !before.contains(event) && event.kind.is_event())
        {
            assert_eq!(event.kind, Kind::Event);
            assert!(event.historical.is_none());
            assert_eq!(
                event.inherited_predecessor.as_deref(),
                Some(history.p1.as_str())
            );
            let written = CommitId::new(event.evidence.first().expect("ordinary recorded commit"));
            let actual = git_facts(&history.lab, &written).1;
            assert_eq!(
                event
                    .parents
                    .iter()
                    .map(|parent| parent.commit.clone())
                    .collect::<Vec<_>>(),
                actual
            );
            assert!(
                !actual.contains(&history.p1.to_string()),
                "inherited predecessor fabricated as a parent"
            );
            let header = frontmatter(
                &std::fs::read(entry_file(history.home.path(), event)).expect("ordinary TOML"),
            );
            assert_eq!(header["kind"].as_str(), Some("event"));
            assert_eq!(
                header["inherited_predecessor"].as_str(),
                Some(history.p1.as_str())
            );
        }
        history.lab.branch(
            "feat/ordinary-omission",
            "ordinary-omission.txt",
            "control\n",
        );
        let subject = compose(
            &history.lab,
            &[commit.as_str(), "feat/ordinary-omission"],
            &[(file, content)],
        );
        publish(&history.lab);
        publication(&history.lab, &history.home, &subject);
        let output = history.untouched(&["cut"]);
        assert!(text(&output).contains(cause), "{}", text(&output));
    }
}

fn command_in(history: &History, home: &TempDir, cwd: &Path, args: &[&str]) -> Output {
    lab::release_command(&history.lab, home, ReleaseOutput::Text, args)
        .current_dir(cwd)
        .env("HOME", home.path())
        .env("KNIVES_OWNER", "historical-recorder")
        .captured_output()
        .expect("run in the second machine")
}

pub(crate) fn inherited_updates_and_independent_machine() {
    let history = fixture(false);
    let remote = share_history(&history);
    let historical = history.record();
    // K grows the file its old tip added and removes none of its lines: the
    // next cut records the old tip inconclusive (exit 1), keeps it in evidence
    // for the next gate, and refuses nothing.
    lab::extend_branch(
        &history.lab,
        INHERITED,
        "inherited.txt",
        "kept one\nkept two\nkept three\n",
    );
    let advanced_k = commit_at(&history.lab, INHERITED);
    ran(&run(&history.lab, &history.home, &["advance", INHERITED]));
    // M1 advances by a file of its own, so each of its tips reads conclusively.
    lab::extend_branch(&history.lab, M1, "m1-advance.txt", "m1 three\n");
    let advanced_m1 = commit_at(&history.lab, M1);
    ran(&run(&history.lab, &history.home, &["advance", M1]));
    let (current, cut) = ordinary_sequence(&history, 1);
    assert!(
        reports_inconclusive(&cut, &history.inherited),
        "{}",
        text(&cut)
    );
    assert!(!reports_inconclusive(&cut, &history.m1), "{}", text(&cut));
    let current_record = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| {
            entry.kind == Kind::Event
                && entry
                    .evidence
                    .first()
                    .is_some_and(|write| write == current.as_str())
        })
        .expect("the first updated plain composition is recorded");
    // K's inconclusive old tip stays in evidence for the next gate to read
    // again; M1's carried old tip is kept only as a loss reference.
    for (old, unverified) in [(&history.m1, false), (&history.inherited, true)] {
        let old = old.as_str();
        assert_eq!(
            current_record.evidence.iter().any(|member| member == old),
            unverified,
            "{current_record:?}"
        );
        assert_eq!(
            current_record.loss_references.iter().any(|tip| tip == old),
            !unverified,
            "{current_record:?}"
        );
    }
    assert!(
        current_record.text.contains("; unverified: "),
        "{current_record:?}"
    );
    let clone = lab::own_store_clone(&history.lab, "historical-independent-machine");
    let second = lab::second_machine(history.home.path());
    lab::share(second.path(), "historical-second", &remote);
    let consumer = second.path().join("consumer");
    std::fs::create_dir(&consumer).expect("second local consumer");
    std::fs::write(
        second.path().join("local-consumer"),
        consumer.to_string_lossy().as_bytes(),
    )
    .expect("second consumer binding");
    lab::jj_in(
        &clone,
        &["bookmark", "track", RELEASE, "--remote", "origin"],
    );
    lab::jj_in(
        &clone,
        &["bookmark", "set", RELEASE, "-r", current.as_str()],
    );
    let sync = lab::knives_command(
        &clone,
        second.path(),
        second.path(),
        &["--text", "sync", "demo", "--no-github"],
    )
    .captured_output()
    .expect("pull the real ledger on a second machine");
    exact(&sync, 0);
    assert_eq!(raw_entries(history.home.path()), raw_entries(second.path()));
    let original = std::fs::read(entry_file(history.home.path(), &historical))
        .expect("original Historical bytes");
    assert_eq!(
        std::fs::read(entry_file(second.path(), &historical))
            .expect("transported Historical bytes"),
        original
    );
    let alternates = lab::git_output(
        &clone,
        ["rev-parse", "--git-path", "objects/info/alternates"],
    );
    let alternates = if Path::new(&alternates).is_absolute() {
        PathBuf::from(alternates)
    } else {
        clone.join(alternates)
    };
    assert!(
        !alternates.exists(),
        "independent clone must have no alternates"
    );
    let closure = lab::git_output(
        &clone,
        ["rev-list", "--objects", "--missing=print", "--all"],
    );
    assert!(
        !closure.lines().any(|line| line.starts_with('?')),
        "{closure}"
    );
    let report = lab::release_command(
        &history.lab,
        &second,
        ReleaseOutput::Json,
        &["members", RELEASE, "--verify"],
    )
    .current_dir(&clone)
    .env("HOME", second.path())
    .captured_output()
    .expect("verify transported membership");
    exact(&report, 0);
    let report: Value = serde_json::from_slice(&report.stdout).expect("second-machine member JSON");
    assert!(
        report["audit"]["members"]
            .as_array()
            .expect("readings")
            .iter()
            .any(|member| member["commit"] == advanced_k.as_str()),
        "{report}"
    );
    let parent = lab::file_at_revision_in(&clone, RELEASE, "inherited.txt");
    assert_eq!(parent, "kept one\nkept two\nkept three\n");
    // The second machine updates that already recorded K, not an unrelated member.
    lab::jj_in(
        &clone,
        &["new", "-r", advanced_k.as_str(), "-m", "second K update"],
    );
    std::fs::write(
        clone.join("inherited.txt"),
        "kept one\nkept two\nkept three\nkept four\n",
    )
    .expect("second K own delta");
    lab::jj_in(
        &clone,
        &["bookmark", "set", INHERITED, "-r", "@", "--allow-backwards"],
    );
    let second_k = history.lab.revision(&clone, INHERITED, "commit_id");
    assert_eq!(
        lab::git_output(&clone, ["show", "-s", "--format=%P", &second_k]),
        advanced_k.as_str()
    );
    lab::jj_in(&clone, &["new", "-r", "main@origin"]);
    ran(&command_in(
        &history,
        &second,
        &clone,
        &["advance", INHERITED],
    ));
    lab::jj_in(
        &clone,
        &["new", "-r", advanced_m1.as_str(), "-m", "second M1 update"],
    );
    std::fs::write(clone.join("m1-second.txt"), "m1 four\n").expect("second M1 own delta");
    lab::jj_in(
        &clone,
        &["bookmark", "set", M1, "-r", "@", "--allow-backwards"],
    );
    let second_m1 = history.lab.revision(&clone, M1, "commit_id");
    assert_eq!(
        lab::git_output(&clone, ["show", "-s", "--format=%P", &second_m1]),
        advanced_m1.as_str()
    );
    lab::jj_in(&clone, &["new", "-r", "main@origin"]);
    ran(&command_in(&history, &second, &clone, &["advance", M1]));
    assert_eq!(
        lab::file_at_revision_in(&clone, RELEASE, "fix.txt"),
        "predecessor retained fix\n"
    );
    assert_eq!(
        lab::file_at_revision_in(&clone, RELEASE, "m1-second.txt"),
        "m1 four\n"
    );
    let before = history.lab.revision(&clone, RELEASE, "commit_id");
    lab::jj_in(
        &clone,
        &[
            "rebase",
            "-r",
            RELEASE,
            "-d",
            "parents(integration) | integration@origin",
        ],
    );
    lab::jj_in(&clone, &["restore", "--from", &before, "--into", RELEASE]);
    ran(&command_in(
        &history,
        &second,
        &clone,
        &[
            "adopt",
            RELEASE,
            "--why",
            "fixture second-machine fast-forward",
        ],
    ));
    let adopted = history.lab.revision(&clone, RELEASE, "commit_id");
    lab::jj_in(
        &clone,
        &[
            "new",
            "-r",
            &adopted,
            "-m",
            "independent ordinary composition",
        ],
    );
    lab::jj_in(
        &clone,
        &["bookmark", "set", RELEASE, "-r", "@", "--allow-backwards"],
    );
    lab::jj_in(&clone, &["new", "-r", "main@origin"]);
    lab::jj_in(
        &clone,
        &["git", "push", "--remote", "origin", "--bookmark", RELEASE],
    );
    lab::jj_in(&clone, &["git", "fetch", "--remote", "origin"]);
    let recorded = history.lab.revision(&clone, RELEASE, "commit_id");
    let note = lab::knives_command(
        &clone,
        second.path(),
        second.path(),
        &[
            "--text",
            "notch",
            RELEASE,
            "--repo",
            "demo",
            "-m",
            "record: published independent update",
            "--evidence",
            &recorded,
        ],
    )
    .captured_output()
    .expect("second-machine publication evidence");
    exact(&note, 0);
    lab::jj_in(&clone, &["bookmark", "set", M2, "-r", history.m2.as_str()]);
    // Both K tips, whose added `inherited.txt` the subject holds a later version
    // of, stay inconclusive: the cut is recorded with exit 1 and refuses nothing.
    let cut = command_in(&history, &second, &clone, &["cut", "--at", &recorded]);
    exact(&cut, 1);
    for tip in [&history.inherited, &advanced_k] {
        assert!(reports_inconclusive(&cut, tip), "{}", text(&cut));
    }
    assert!(!reports_inconclusive(&cut, &advanced_m1), "{}", text(&cut));
    let updated_record = ledger_entries(&second)
        .into_iter()
        .find(|entry| {
            entry.kind == Kind::Event
                && entry.text.starts_with("cut ")
                && entry.evidence.first() == Some(&recorded)
                && entry.inherited_predecessor.as_deref() == Some(history.p1.as_str())
        })
        .expect("the independent machine must record the updated composition");
    let members: std::collections::BTreeSet<_> = updated_record
        .evidence
        .iter()
        .skip(1)
        .map(String::as_str)
        .collect();
    // The inconclusive K tips stay in evidence; M1's carried old tip is kept
    // only as a loss reference.
    assert_eq!(
        members,
        [
            history.inherited.as_str(),
            advanced_k.as_str(),
            second_m1.as_str(),
            second_k.as_str(),
            history.m2.as_str(),
        ]
        .into_iter()
        .collect()
    );
    let references: std::collections::BTreeSet<_> = updated_record
        .loss_references
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(references, std::iter::once(advanced_m1.as_str()).collect());
    let stable = Snapshot::take(&history);
    for (index, (file, content, cause, member)) in [
        (
            "inherited.txt",
            "kept one\nkept three\nkept four\n",
            "kept two",
            Some((second_k.as_str(), INHERITED)),
        ),
        ("fix.txt", "reverted\n", "fix.txt", None),
        (
            "m1.txt",
            "m1 one\n",
            "m1 two",
            Some((second_m1.as_str(), M1)),
        ),
        (
            "m2.txt",
            "m2 one\n",
            "m2 two",
            Some((history.m2.as_str(), M2)),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        stable.restore();
        let row_clone = lab::own_store_clone(&history.lab, &format!("historical-omission-{index}"));
        lab::jj_in(
            &row_clone,
            &["bookmark", "track", RELEASE, "--remote", "origin"],
        );
        let row_home = lab::second_machine(second.path());
        lab::share(
            row_home.path(),
            &format!("historical-omission-{index}"),
            &remote,
        );
        let sync = lab::knives_command(
            &row_clone,
            row_home.path(),
            row_home.path(),
            &["--text", "sync", "demo", "--no-github"],
        )
        .captured_output()
        .expect("reopen each independent omission fixture");
        exact(&sync, 0);
        lab::jj_in(
            &row_clone,
            &["new", "-r", &recorded, "-m", "published omission variant"],
        );
        std::fs::write(row_clone.join(file), content).expect("one independent omission");
        lab::jj_in(
            &row_clone,
            &["bookmark", "set", RELEASE, "-r", "@", "--allow-backwards"],
        );
        lab::jj_in(&row_clone, &["new", "-r", "main@origin"]);
        lab::jj_in(
            &row_clone,
            &["git", "push", "--remote", "origin", "--bookmark", RELEASE],
        );
        lab::jj_in(&row_clone, &["git", "fetch", "--remote", "origin"]);
        let subject = history.lab.revision(&row_clone, RELEASE, "commit_id");
        let note = lab::knives_command(
            &row_clone,
            row_home.path(),
            row_home.path(),
            &[
                "--text",
                "notch",
                RELEASE,
                "--repo",
                "demo",
                "-m",
                "record: published independent omission",
                "--evidence",
                &subject,
            ],
        )
        .captured_output()
        .expect("otherwise-valid omission publication evidence");
        exact(&note, 0);
        assert_eq!(
            lab::git_output(&row_clone, ["show", "-s", "--format=%P", &subject]),
            recorded
        );
        if member.is_some() {
            let reference = lab::file_at_revision_in(&row_clone, &recorded, file);
            assert_eq!(reference.lines().nth(1), Some(cause), "{reference}");
            assert!(
                !lab::file_at_revision_in(&row_clone, &subject, file)
                    .lines()
                    .any(|line| line == cause)
            );
        }
        let before = raw_entries(row_home.path());
        let bookmarks = lab::visible_commits_and_bookmarks(&row_clone);
        let output = command_in(&history, &row_home, &row_clone, &["cut", "--at", &subject]);
        exact(&output, 3);
        let refusal = text(&output);
        assert!(
            refusal.contains(cause) && refusal.contains(&recorded[..12]),
            "{refusal}"
        );
        if let Some((commit, label)) = member {
            assert!(
                refusal.contains(&commit[..12]) || refusal.contains(label),
                "{refusal}"
            );
            assert!(refusal.contains(&format!("{file}:2")), "{refusal}");
        } else {
            assert!(
                refusal.contains(history.p1.short()),
                "the retained fix identity must be named: {refusal}"
            );
        }
        assert_eq!(raw_entries(row_home.path()), before);
        assert_eq!(lab::visible_commits_and_bookmarks(&row_clone), bookmarks);
    }
}

pub(crate) fn correction_fixture() -> (History, CommitId, CommitId) {
    let history = fixture_profile(FixtureShape {
        restore_trunk: true,
        ..FixtureShape::default()
    });
    // M1 puts the trunk's `sensitive.txt` line back over P1's fix by hand:
    // a loss of the fix's line, which the record names and `--allow-loss`
    // records.
    history.record_losing_fix_lines(&[("sensitive.txt", "predecessor line", M1)]);
    lab::edit_by_hand(
        &history.lab,
        RELEASE,
        &[("sensitive.txt", "predecessor line\n")],
    );
    let reviewed = run(
        &history.lab,
        &history.home,
        &[
            "adopt",
            RELEASE,
            "--why",
            "fixture accounts for restored-base line",
        ],
    );
    exact(&reviewed, 1);
    lab::fast_forward(&history.lab, RELEASE);
    ran(&run(
        &history.lab,
        &history.home,
        &[
            "adopt",
            RELEASE,
            "--why",
            "fixture published reference parents",
        ],
    ));
    publish(&history.lab);
    // A newer cut must stop listing M1. Otherwise the correction's main gate
    // keeps M1, and Withdrawal::drops skips it as already carried by identity.
    ran(&run(
        &history.lab,
        &history.home,
        &["drop", M1, "--why", "fixture C9 baseline excludes M1"],
    ));
    ran(&run(
        &history.lab,
        &history.home,
        &["drop", INHERITED, "--why", "fixture C9 M2 keeps K's lines"],
    ));
    // A separate member shares P1 with M2, not M1's ancestry or change ID.
    // This keeps the baseline flat while retaining M1's ordinary file content.
    let retained_copy = on(
        &history.lab,
        "feat/c9-retained-copy",
        &[history.p1.as_str()],
        &[("m1.txt", "m1 one\nm1 two\n")],
    );
    assert_eq!(
        git_facts(&history.lab, &retained_copy).1,
        vec![history.p1.to_string()]
    );
    assert_eq!(
        lab::git_output(
            history.lab.work_path(),
            ["merge-base", retained_copy.as_str(), history.m1.as_str()],
        ),
        history.p1.as_str()
    );
    ran(&run(
        &history.lab,
        &history.home,
        &["include", "feat/c9-retained-copy"],
    ));
    lab::fast_forward(&history.lab, RELEASE);
    ran(&run(
        &history.lab,
        &history.home,
        &[
            "adopt",
            RELEASE,
            "--why",
            "fixture C9 baseline fast-forward",
        ],
    ));
    publish(&history.lab);
    // Explicit synthetic setup only. The final correction has no drop or loss waiver.
    ran(&run(
        &history.lab,
        &history.home,
        &["cut", "--allow-drop", history.m1.as_str()],
    ));
    let reference = commit_at(&history.lab, RELEASE);
    let baseline = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| {
            entry.text.starts_with("cut ") && entry.evidence.first() == Some(&reference.to_string())
        })
        .expect("the ordinary baseline cut records the stated synthetic drop");
    assert!(!baseline.evidence.contains(&history.m1.to_string()));
    assert_eq!(
        baseline.inherited_predecessor.as_deref(),
        Some(history.p1.as_str())
    );
    // Use the actual old member parents, but a fresh change ID. Rewriting the
    // published reference itself would be ineligible for --corrects.
    compose(
        &history.lab,
        &[history.m1.as_str(), history.m2.as_str()],
        &[("sensitive.txt", "base line\n")],
    );
    ran(&run(
        &history.lab,
        &history.home,
        &[
            "adopt",
            RELEASE,
            "--why",
            "fixture C9 abandoned ordinary write",
        ],
    ));
    let abandoned = commit_at(&history.lab, RELEASE);
    let ordinary = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| entry.evidence.first() == Some(&abandoned.to_string()))
        .expect("ordinary unpublished write");
    assert_eq!(ordinary.kind, Kind::Event);
    assert_eq!(
        git_facts(&history.lab, &abandoned).1,
        vec![history.m1.to_string(), history.m2.to_string()]
    );
    assert!(ordinary.evidence.contains(&history.m1.to_string()));
    assert!(
        ledger_entries(&history.home).iter().any(|entry| {
            entry.kind == Kind::Historical
                && entry.evidence.first() == Some(&history.p2.to_string())
                && entry
                    .historical
                    .as_ref()
                    .is_some_and(|evidence| evidence.predecessor == history.p1.as_str())
                && entry
                    .parents
                    .iter()
                    .any(|parent| parent.commit == history.m1.as_str())
        }),
        "the actual active Historical association must remain available to the correction"
    );
    let work = history.lab.work_path();
    let abandoned_change = history.lab.revision(work, abandoned.as_str(), "change_id");
    let reference_change = history.lab.revision(work, reference.as_str(), "change_id");
    assert_ne!(
        abandoned_change, reference_change,
        "the abandoned write must not rewrite its published reference"
    );
    history.lab.jj_work([
        "bookmark",
        "set",
        RELEASE,
        "-r",
        reference.as_str(),
        "--allow-backwards",
    ]);
    history
        .lab
        .jj_work(["abandon", abandoned.as_str(), "--ignore-immutable"]);
    on(
        &history.lab,
        "feat/corrected-next",
        &["main@origin"],
        &[
            ("corrected-next.txt", "next\n"),
            ("m1.txt", "m1 one\nm1 two\n"),
        ],
    );
    let subject = compose(
        &history.lab,
        &["feat/corrected-next", reference.as_str()],
        &[],
    );
    publish(&history.lab);
    assert_eq!(
        lab::file_at_revision(&history.lab, abandoned.as_str(), "sensitive.txt"),
        "base line\n"
    );
    assert_eq!(
        lab::file_at_revision(&history.lab, subject.as_str(), "sensitive.txt"),
        "predecessor line\n"
    );
    assert_eq!(
        lab::file_at_revision(&history.lab, subject.as_str(), "m1.txt"),
        lab::file_at_revision(&history.lab, history.m1.as_str(), "m1.txt")
    );
    let published = history
        .lab
        .revision(work, "::integration@origin", "change_id ++ \"\\n\"");
    assert!(
        !published.lines().any(|change| change == abandoned_change),
        "neither the abandoned write nor any same-change rewrite was published"
    );
    (history, abandoned, subject)
}

pub(crate) fn correction_reads_abandoned_ordinary_write() {
    let (history, abandoned, subject) = correction_fixture();
    let before = ledger_entries(&history.home);
    ran(&run(
        &history.lab,
        &history.home,
        &[
            "cut",
            "--at",
            subject.as_str(),
            "--corrects",
            abandoned.as_str(),
        ],
    ));
    let after = ledger_entries(&history.home);
    let withdrawal = after
        .iter()
        .filter(|entry| !before.contains(entry))
        .find(|entry| entry.text.starts_with("withdrew "))
        .expect("actual withdrawal event");
    assert_eq!(withdrawal.kind, Kind::Event);
    assert!(
        withdrawal.text.contains(history.m1.short()),
        "{}",
        withdrawal.text
    );
    assert!(
        withdrawal.text.contains(abandoned.short()),
        "{}",
        withdrawal.text
    );
}

pub(crate) fn completed_historical_duplicate() {
    let history = fixture(false);
    history.record();
    let refs = super::retention_refs(&history.lab);
    history.untouched(&history.args());
    assert_eq!(super::retention_refs(&history.lab), refs);
}

pub(crate) fn concurrent_historical_duplicate() {
    let history = fixture(false);
    let snapshot = Snapshot::take(&history);
    let recorded = history.record();
    let file = entry_file(history.home.path(), &recorded);
    let bytes = std::fs::read(&file).expect("actual competing Historical entry");
    snapshot.restore();
    let holding = lab::Holding::push(&history.lab.temp_origin());
    let mut command = lab::release_command(
        &history.lab,
        &history.home,
        ReleaseOutput::Text,
        &history.args(),
    );
    let child = holding
        .hold(&mut command)
        .unwrap_or_else(|output| panic!("{}", text(&output)));
    std::fs::write(&file, &bytes).expect("another writer's identical identity arrives");
    let entries = raw_entries(history.home.path());
    let output = holding.release(child);
    exact(&output, 3);
    assert_eq!(raw_entries(history.home.path()), entries);
    assert_eq!(commit_at(&history.lab, RELEASE), history.p2);
}

pub(crate) fn unread_held_base() {
    for edit in [false, true] {
        let history = fixture(false);
        history.record();
        on(
            &history.lab,
            INHERITED,
            &[history.m1.as_str()],
            &[("k-advance.txt", "K now holds M1\n")],
        );
        // K now also holds M1. Its actual inherited old tip disambiguates
        // which member advances; no ancestry safety rule needs to change.
        ran(&run(
            &history.lab,
            &history.home,
            &["advance", INHERITED, "--from", history.inherited.as_str()],
        ));
        history.lab.publish_pull(M1, 1);
        history.lab.fast_forward_pull(1);
        history.lab.advance_upstream("past the fast-forwarded M1\n");
        ran(&run(
            &history.lab,
            &history.home,
            &["rebase", "main@upstream"],
        ));
        let output = if edit {
            run(
                &history.lab,
                &history.home,
                &["drop", M2, "--why", "fixture drop"],
            )
        } else {
            lab::edit_by_hand(&history.lab, RELEASE, &[("m1.txt", "m1 one\n")]);
            run(
                &history.lab,
                &history.home,
                &["adopt", RELEASE, "--why", "fixture unread-base resolution"],
            )
        };
        exact(&output, 0);
        let output = text(&output);
        assert!(
            output.contains(&format!("{M1}: its lines are not read:")),
            "{output}"
        );
        assert!(
            !output.contains(&format!("m1.txt would lose {M1}'s lines")),
            "{output}"
        );
        assert!(!output.contains(&format!("{M1}: 1 of")), "{output}");
    }
}

fn status_boundary(history: &History) -> Value {
    let output = invoke(
        history,
        &lab::knives_binary(),
        &["--json", "status", "demo"],
    );
    exact(&output, 0);
    let report: Value = serde_json::from_slice(&output.stdout).expect("status JSON");
    assert!(!report.to_string().contains("unknown_kind"), "{report}");
    assert!(
        !report["branches"]
            .as_array()
            .expect("maintained branches")
            .iter()
            .any(|row| row["name"] == RELEASE),
        "{report}"
    );
    let mut historical_notches = Vec::new();
    objects_with_kind(&report, "historical", &mut historical_notches);
    assert!(
        historical_notches.is_empty(),
        "a release-subject Historical notch leaked: {report}"
    );
    report
}

pub(crate) fn status_fixture() -> History {
    let history = fixture(false);
    history.record();
    // Keep M2's real parent held on the local publish remote without making
    // it another maintained branch whose shared history overlaps M1's.
    history.lab.push_branch(M2);
    // K is inherited, not a real P2 parent. Its recorded identity remains.
    history.lab.jj_work(["bookmark", "forget", INHERITED, M2]);
    assert_eq!(commit_at(&history.lab, &format!("{M2}@origin")), history.m2);
    let note = invoke(
        &history,
        &lab::knives_binary(),
        &[
            "--text",
            "notch",
            M1,
            "--repo",
            "demo",
            "-m",
            "maintained member human note",
        ],
    );
    exact(&note, 0);
    let tracked = invoke(
        &history,
        &lab::knives_binary(),
        &["--text", "track", M1, "--repo", "demo", "--fork-only"],
    );
    exact(&tracked, 0);
    history
}

pub(crate) fn assert_status_rows(report: &Value, claimed: bool) {
    let rows = report["branches"].as_array().expect("branch rows");
    let member = rows
        .iter()
        .find(|row| row["name"] == M1)
        .expect("real maintained member");
    assert_eq!(member["notch"]["kind"], "note");
    assert_eq!(member["notch"]["text"], "maintained member human note");
    for row in rows {
        assert_ne!(row["notch"]["kind"], "historical", "{row}");
    }
    let release = rows.iter().find(|row| row["name"] == RELEASE);
    if claimed {
        let release = release.expect("claimed release gets a bare row");
        assert!(release.get("notch").is_none(), "{release}");
    } else {
        assert!(release.is_none(), "{report}");
    }
    assert!(
        report.get("repo_notches").is_none(),
        "a release-subject record is not a repository notch: {report}"
    );
}

pub(crate) fn report_readers_head() {
    let history = status_fixture();
    let report = status_boundary(&history);
    assert_status_rows(&report, false);
    let claimed = lab::knives_start(&history.lab, &history.home, RELEASE);
    exact(&claimed, 0);
    let output = invoke(
        &history,
        &lab::knives_binary(),
        &["--json", "status", "demo"],
    );
    exact(&output, 0);
    let report: Value = serde_json::from_slice(&output.stdout).expect("claimed status JSON");
    assert_status_rows(&report, true);
    let history = fixture(false);
    let p1 = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| {
            entry.kind.is_event() && entry.evidence.first() == Some(&history.p1.to_string())
        })
        .expect("P1 cut");
    let historical = history.record();
    assert_eq!(p1.kind, Kind::Event);
    assert_eq!(historical.kind, Kind::Historical);
    assert!(!historical.text.contains(UNCHECKED_DELIMITER));
    // Schema-valid reader-only marks, injected after the successful recording.
    let mut unchecked = p1.clone();
    unchecked.text.push_str(UNCHECKED_DELIMITER);
    unchecked.text.push_str(UNCHECKED_WRITE_ABSENT);
    replace_event(&history.home, &p1, &unchecked);
    let has_note = |notes: &[String], commit: &CommitId, kind: &str, reason: &str| {
        let identity = format!("newest recorded {kind} {}", commit.short());
        let reason = format!("({reason})");
        notes
            .iter()
            .any(|note| note.contains(&identity) && note.ends_with(&reason))
    };
    let with = audit_notes(&history);
    assert!(
        !has_note(&with, &history.p1, "cut", UNCHECKED_WRITE_ABSENT),
        "{with:?}"
    );
    let path = entry_file(history.home.path(), &historical);
    let bytes = std::fs::read(&path).expect("Historical file");
    std::fs::remove_file(&path).expect("reader-only ledger without P2");
    let without = audit_notes(&history);
    assert!(
        has_note(&without, &history.p1, "cut", UNCHECKED_WRITE_ABSENT),
        "{without:?}"
    );
    std::fs::write(path, bytes).expect("restore the actual Historical entry");
    let mut marked = historical.clone();
    marked.text.push_str(UNCHECKED_DELIMITER);
    marked.text.push_str(UNCHECKED_NO_MATCH);
    replace_event(&history.home, &historical, &marked);
    let marked_p2 = audit_notes(&history);
    assert!(
        has_note(&marked_p2, &history.p2, "historical", UNCHECKED_NO_MATCH),
        "{marked_p2:?}"
    );
}

fn audit_notes(history: &History) -> Vec<String> {
    let output = invoke(history, &lab::knives_binary(), &["--json", "audit", "demo"]);
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{}",
        text(&output)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("audit JSON");
    let findings = report["findings"].to_string();
    assert!(!findings.contains(UNCHECKED_WRITE_ABSENT));
    assert!(!findings.contains(UNCHECKED_NO_MATCH));
    report
        .get("notes")
        .map_or(&[][..], |notes| {
            notes
                .as_array()
                .expect("audit notes, not findings")
                .as_slice()
        })
        .iter()
        .map(|note| note.as_str().expect("note text").to_owned())
        .collect()
}

pub(crate) fn ordinary_event_and_note_writers() {
    let history = fixture(false);
    history.record();
    let before = ledger_entries(&history.home);
    let origin = "https://forge.invalid/acme/work.git";
    history.lab.origin_at_forge_url(origin);
    let registry = history.home.path().join("repos.toml");
    let config = std::fs::read_to_string(&registry).expect("read fixture config");
    std::fs::write(
        registry,
        config.replace(
            history.lab.temp_origin().to_str().expect("origin path"),
            origin,
        ),
    )
    .expect("restore forge-shaped origin rewritten locally");
    for args in [
        vec![
            "--text",
            "notch",
            M1,
            "--repo",
            "demo",
            "-m",
            "ordinary human note",
        ],
        vec!["--text", "track", M1, "--repo", "demo", "--fork-only"],
        vec!["--text", "depends", M1, "--repo", "demo", "--on", M2],
        vec!["--text", "depends", M1, "--repo", "demo", "--forget", M2],
    ] {
        exact(&invoke(&history, &lab::knives_binary(), &args), 0);
    }
    exact(&lab::knives_start(&history.lab, &history.home, M1), 0);
    exact(
        &invoke(
            &history,
            &lab::knives_binary(),
            &[
                "--text",
                "finish",
                M1,
                "--repo",
                "demo",
                "--force",
                "--no-cleanup",
                "--why",
                "fixture finished",
            ],
        ),
        0,
    );
    exact(
        &invoke(
            &history,
            &lab::knives_binary(),
            &["--text", "ledger", "migrate"],
        ),
        0,
    );
    let after = ledger_entries(&history.home);
    let written: Vec<_> = after
        .iter()
        .filter(|entry| !before.contains(entry))
        .collect();
    assert!(written.iter().any(|entry| entry.kind == Kind::Note));
    assert!(written.iter().any(|entry| entry.kind == Kind::Event));
    for entry in written {
        assert!(matches!(entry.kind, Kind::Event | Kind::Note));
        assert!(entry.historical.is_none());
        assert!(entry.inherited_predecessor.is_none());
    }
}

pub(crate) fn unpinned_carriage_and_release_rebase() {
    let history = super::fixture_with_member_fix(false, true);
    // M2 changes P1's `fix.txt` line: a loss of the fix's line, which the
    // record names and `--allow-loss` records.
    let event = history.record_losing_fix_lines(&[("fix.txt", "predecessor retained fix", M2)]);
    let path = entry_file(history.home.path(), &event);
    let bytes = std::fs::read(&path).expect("actual Historical bytes");
    // M1's unpinned delta includes P1's fix, which M2 changed.
    assert_eq!(
        lab::file_at_revision(&history.lab, M1, "fix.txt"),
        "predecessor retained fix\n"
    );
    assert_eq!(
        lab::file_at_revision(&history.lab, RELEASE, "fix.txt"),
        "member updated fix\n"
    );
    let forge_path =
        super::forge_shim::path_with_gh_shim(&history.lab.temp_path().join("historical-forge"));
    for args in [
        vec!["members", RELEASE, "--carries", history.m1.as_str()],
        vec!["members", "--census"],
    ] {
        let mut command =
            lab::release_command(&history.lab, &history.home, ReleaseOutput::Json, &args);
        command
            .env("PATH", &forge_path)
            .env("XDG_CACHE_HOME", history.home.path().join("forge-cache"));
        let with = command.captured_output().expect("Historical carriage");
        std::fs::remove_file(&path).expect("legacy carriage reader fixture, not a write");
        let without = command.captured_output().expect("legacy carriage");
        assert_eq!(with.status.code(), without.status.code());
        let with_json: Value = serde_json::from_slice(&with.stdout).expect("carriage JSON");
        let without_json: Value =
            serde_json::from_slice(&without.stdout).expect("legacy carriage JSON");
        assert_eq!(
            with_json, without_json,
            "carriage must not acquire member-own-line Pins"
        );
        std::fs::write(&path, &bytes).expect("restore actual Historical bytes");
        assert!(
            with_json["problems"]
                .as_array()
                .expect("carriage problems")
                .is_empty(),
            "{with_json}"
        );
        let checks = if args.contains(&"--census") {
            exact(&with, 0);
            exact(&without, 0);
            let row = with_json["rows"]
                .as_array()
                .expect("census branches")
                .iter()
                .find(|row| row["branch"] == M1)
                .expect("M1 census row");
            assert_eq!(row["tip"], history.m1.as_str(), "{with_json}");
            assert_eq!(row["in_open_pull"], false, "{with_json}");
            assert_eq!(row["orphan"], false, "{with_json}");
            &row["checks"]
        } else {
            // Merged-then-edited carriage is incomplete, not success.
            exact(&with, 3);
            exact(&without, 3);
            assert_eq!(
                with_json["checks"]
                    .as_array()
                    .expect("carriage checks")
                    .len(),
                1,
                "{with_json}"
            );
            assert_eq!(
                with_json["checks"][0]["edited_since"],
                serde_json::json!([history.m2.as_str()]),
                "{with_json}"
            );
            &with_json["checks"]
        };
        let check = checks
            .as_array()
            .expect("M1 carriage checks")
            .iter()
            .find(|check| check["commit"] == history.p2.as_str())
            .expect("M1 checked against the live release");
        assert_eq!(check["role"], "live-release", "{with_json}");
        assert_eq!(check["verdict"], "merged-then-edited", "{with_json}");
        assert_eq!(check["evidence"], history.p2.as_str(), "{with_json}");
    }
    let mut results = Vec::new();
    for historical in [true, false] {
        let history = fixture_profile(FixtureShape {
            ordinary_carrier: !historical,
            ..FixtureShape::default()
        });
        if historical {
            history.record();
        } else {
            ran(&run(
                &history.lab,
                &history.home,
                &["cut", "--at", history.p2.as_str()],
            ));
        }
        history.lab.advance_upstream("rebase fixture\n");
        ran(&run(
            &history.lab,
            &history.home,
            &["rebase", "main@upstream"],
        ));
        assert_eq!(
            lab::file_at_revision(&history.lab, RELEASE, "inherited.txt"),
            "kept one\nkept two\n"
        );
        assert_eq!(
            lab::file_at_revision(&history.lab, RELEASE, "fix.txt"),
            "predecessor retained fix\n"
        );
        let event = ledger_entries(&history.home)
            .into_iter()
            .rev()
            .find(|entry| entry.kind.is_event())
            .expect("rebase event");
        assert_eq!(event.kind, Kind::Event);
        assert_eq!(
            event.inherited_predecessor.as_deref(),
            historical.then_some(history.p1.as_str())
        );
        let commit = CommitId::new(event.evidence.first().expect("rebased write"));
        let (tree, parents) = git_facts(&history.lab, &commit);
        assert_eq!(
            event
                .parents
                .iter()
                .map(|parent| parent.commit.clone())
                .collect::<Vec<_>>(),
            parents
        );
        let members: std::collections::BTreeSet<_> = event
            .parents
            .iter()
            .flat_map(|parent| parent.branches.iter())
            .filter(|name| !name.contains("earlier write"))
            .cloned()
            .collect();
        assert!(members.contains(INHERITED), "{event:?}");
        results.push((tree, members));
    }
    assert_eq!(
        results[0], results[1],
        "the release-level rebase base remains unpinned"
    );
}

pub(crate) fn publication_tags() {
    let history = fixture(false);
    let remote = history.lab.temp_origin();
    for (tag, commit) in [("v0.1.0", &history.p1), ("v0.1.1", &history.p2)] {
        lab::git_output(
            history.lab.temp_path(),
            [
                "--git-dir",
                remote.to_str().expect("origin"),
                "tag",
                tag,
                commit.as_str(),
            ],
        );
    }
    lab::git_output(
        history.lab.work_path(),
        [
            "fetch",
            "origin",
            "refs/tags/v0.1.0:refs/tags/v0.1.0",
            "refs/tags/v0.1.1:refs/tags/v0.1.1",
        ],
    );
    history.lab.jj_work(["git", "import"]);
    history.lab.fetch_work();
    for event in ledger_entries(&history.home)
        .into_iter()
        .filter(|entry| entry.kind == Kind::Note && entry.text.starts_with("record: published"))
    {
        std::fs::remove_file(entry_file(history.home.path(), &event))
            .expect("tag-only publication evidence in the disposable ledger");
    }
    let before = git_facts(&history.lab, &history.p2);
    let event = history.record();
    assert_eq!(event.kind, Kind::Historical);
    assert_eq!(git_facts(&history.lab, &history.p2), before);
}

pub(crate) fn valid_publication_change_between_passes() {
    let history = fixture(false);
    let holding = lab::Holding::push(&history.lab.temp_origin());
    let mut command = lab::release_command(
        &history.lab,
        &history.home,
        ReleaseOutput::Text,
        &history.args(),
    );
    let child = holding.hold(&mut command).unwrap_or_else(|output| {
        panic!(
            "Historical preparation did not reach its push: {}",
            text(&output)
        )
    });
    let note = invoke(
        &history,
        &lab::knives_binary(),
        &[
            "--text",
            "notch",
            RELEASE,
            "--repo",
            "demo",
            "-m",
            "record: published a different valid fixture attestation",
            "--evidence",
            history.p2.as_str(),
        ],
    );
    exact(&note, 0);
    let entries = raw_entries(history.home.path());
    let output = holding.release(child);
    exact(&output, 3);
    assert_eq!(raw_entries(history.home.path()), entries);
    assert_eq!(commit_at(&history.lab, RELEASE), history.p2);
    let root = format!("refs/knives/cuts/{}", history.p2);
    assert_eq!(
        lab::git_output(
            history.lab.temp_path(),
            [
                "--git-dir",
                history.lab.temp_origin().to_str().expect("origin"),
                "rev-parse",
                root.as_str(),
            ]
        ),
        history.p2.as_str()
    );
}

pub(crate) fn frozen_input_becomes_unread() {
    for predecessor in [false, true] {
        let history = fixture(false);
        let holding = lab::Holding::push(&history.lab.temp_origin());
        let mut command = lab::release_command(
            &history.lab,
            &history.home,
            ReleaseOutput::Text,
            &history.args(),
        );
        let child = holding.hold(&mut command).unwrap_or_else(|output| {
            panic!(
                "valid first pass did not reach publication: {}",
                text(&output)
            )
        });
        if predecessor {
            let event = ledger_entries(&history.home)
                .into_iter()
                .find(|entry| {
                    entry.kind.is_event() && entry.evidence.first() == Some(&history.p1.to_string())
                })
                .expect("active predecessor record");
            std::fs::remove_file(entry_file(history.home.path(), &event))
                .expect("predecessor evidence disappears between passes");
        } else {
            remove_required_object(&history, history.m1.as_str());
        }
        let entries = raw_entries(history.home.path());
        let output = holding.release(child);
        exact(&output, 3);
        assert_eq!(raw_entries(history.home.path()), entries);
        assert_eq!(
            lab::git_output(
                history.lab.work_path(),
                ["rev-parse", "refs/heads/integration",]
            ),
            history.p2.as_str()
        );
        assert!(
            super::retention_refs(&history.lab)
                .iter()
                .any(|line| line.ends_with(history.p2.as_str())),
            "the already-pushed retention ref is unrecorded, not a successful composition"
        );
    }
}

pub(crate) fn remove_required_object(history: &History, object: &str) {
    let configuration = lab::git_output(history.lab.work_path(), ["config", "--list"]);
    assert!(!configuration.contains("promisor=true"), "{configuration}");
    let objects = lab::git_output(
        history.lab.work_path(),
        ["rev-parse", "--git-path", "objects"],
    );
    let root = if Path::new(&objects).is_absolute() {
        PathBuf::from(objects)
    } else {
        history.lab.work_path().join(objects)
    };
    let path = root.join(&object[..2]).join(&object[2..]);
    assert!(
        path.is_file(),
        "required synthetic object must be loose before deletion: {}",
        path.display()
    );
    lab::historical_capture::record_before_removal(history.lab.work_path(), "object-removal");
    std::fs::remove_file(path).expect("remove only the required fixture object");
    let missing = lab::historical_capture::tool_output(
        std::process::Command::new("git")
            .args(["cat-file", "-e", object])
            .current_dir(history.lab.work_path())
            .env("HOME", history.lab.temp_path()),
    )
    .expect("observe the actual missing-object prerequisite");
    assert!(
        !missing.status.success(),
        "required object remains readable, for example from a pack: {object}"
    );
}
