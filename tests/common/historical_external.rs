//! The same disposable lab, with explicit released and focused-control binaries.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use knives::ids::CommitId;
use knives::ledger::Kind;
use serde::Deserialize;
use serde_json::Value;

use super::{CaptureCommand as _, History, INHERITED, M1, M2, RELEASE, compose, fixture, lab,
    ledger_entries, on, publication, publish, ran, replace_event, run, text};
use super::historical_cases::{Snapshot, assert_status_rows, entry_file, exact, git_facts, invoke,
    invoke_release, ordinary_sequence, raw_entries, share_history, status_fixture};
use lab::{ReleaseOutput, commit_at};

#[derive(Debug, Deserialize)]
struct Mutant {
    name: String,
    patch: PathBuf,
    patch_sha256: String,
    binary: PathBuf,
    binary_sha256: String,
}

#[derive(Debug, Deserialize)]
struct MutantManifest {
    source_sha: String,
    head_sha256: String,
    mutants: Vec<Mutant>,
}

#[derive(Debug)]
pub(super) struct ExternalBinaries {
    pub(super) old_621: PathBuf,
    pub(super) old_624: PathBuf,
    mutants: BTreeMap<String, Mutant>,
}

impl ExternalBinaries {
    pub(super) fn required() -> Self {
        let head = PathBuf::from(std::env::var_os("KNIVES_TEST_BINARY").expect("external scenario requires KNIVES_TEST_BINARY"));
        let capture = PathBuf::from(std::env::var_os("KNIVES_TEST_CAPTURE_DIR").expect("external scenario requires persistent KNIVES_TEST_CAPTURE_DIR"));
        let old_621 = super::older_binary("6.1.21", "KNIVES_TEST_OLD_621");
        let old_624 = super::older_binary("6.1.24", "KNIVES_TEST_OLD_624");
        for (binary, digest) in [
            (&old_621, "43cedcf78ec22ad8fff4fc1b4760b00db60f5104dcf44b16cce473c5cd14b645"),
            (&old_624, "343e583d4af642f9af819b0311fb40824b51cf03205b114fab3e245c46765a93"),
        ] {
            assert_eq!(lab::historical_capture::sha256(&std::fs::read(binary).expect("actual released binary")), digest);
        }
        let manifest: MutantManifest = serde_json::from_slice(&std::fs::read(capture.join("mutants.json")).expect("required focused-mutant manifest"))
            .expect("focused-mutant manifest JSON");
        assert_eq!(manifest.source_sha.len(), 40, "manifest binds the externally built source");
        assert_eq!(manifest.head_sha256, lab::historical_capture::sha256(&std::fs::read(head).expect("head binary")));
        let mut mutants = BTreeMap::new();
        for mutant in manifest.mutants {
            assert_eq!(mutant.patch_sha256, lab::historical_capture::sha256(&std::fs::read(&mutant.patch).expect("retained source patch")));
            assert_eq!(mutant.binary_sha256, lab::historical_capture::sha256(&std::fs::read(&mutant.binary).expect("required focused-control binary")));
            assert!(mutants.insert(mutant.name.clone(), mutant).is_none(), "unique mutant names");
        }
        for name in MUTANTS {
            assert!(mutants.contains_key(*name), "missing required focused control {name}");
        }
        Self { old_621, old_624, mutants }
    }
}

const MUTANTS: &[&str] = &[
    "p1-new-tip-unpinned.patch", "p3-unrelated-tip-unpinned.patch",
    "p5-below-base-unpinned.patch", "p5-ignore-ineligible.patch", "p11-scoped-tip-unpinned.patch",
    "c1-audit-unpinned.patch", "c2-gate-unpinned.patch", "c3-current-held-unpinned.patch",
    "c4-old-held-unpinned.patch", "c5-replaced-tip-unpinned.patch", "c6-adopt-held-unpinned.patch",
    "c7-adopt-superseded-unpinned.patch", "c8-members-audit-unpinned.patch", "c9-withdrawal-unpinned.patch",
];

/// Capture actual supported output first; keep its objects in a local vault
/// while restoring the pre-record state for the old binary's valid control.
fn historical_payload(history: &History) -> BTreeMap<PathBuf, Vec<u8>> {
    let before = raw_entries(history.home.path());
    let snapshot = Snapshot::take(history);
    history.record();
    let ordinary = compose(&history.lab, &[history.p2.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &ordinary);
    ran(&run(&history.lab, &history.home, &["cut", "--at", ordinary.as_str()]));
    let entry = ledger_entries(&history.home).into_iter().find(|entry| entry.evidence.first() == Some(&ordinary.to_string()) && entry.kind == Kind::Event)
        .expect("actual ordinary record following Historical");
    assert_eq!(entry.inherited_predecessor.as_deref(), Some(history.p1.as_str()));
    let payload = raw_entries(history.home.path()).into_iter().filter(|(name, bytes)| before.get(name) != Some(bytes)).collect();
    let vault = history.lab.temp_path().join("historical-payload-objects.git");
    lab::git_output(history.lab.temp_path(), ["clone", "--mirror", "--no-hardlinks", history.lab.temp_origin().to_str().expect("origin"), vault.to_str().expect("vault")]);
    snapshot.restore();
    lab::git_output(history.lab.work_path(), ["fetch", vault.to_str().expect("vault"), "+refs/knives/*:refs/knives/*"]);
    lab::git_output(history.lab.temp_path(), ["--git-dir", history.lab.temp_origin().to_str().expect("origin"), "fetch", vault.to_str().expect("vault"), "+refs/knives/*:refs/knives/*"]);
    payload
}

fn insert_payload(history: &History, payload: &BTreeMap<PathBuf, Vec<u8>>) -> String {
    let mut historical = None;
    for (name, bytes) in payload {
        let source = std::str::from_utf8(bytes).expect("actual TOML bytes");
        let header: toml::Value = source.strip_prefix("+++\n").expect("frontmatter").split_once("\n+++").expect("frontmatter close").0.parse().expect("TOML");
        if header["kind"].as_str() == Some("historical") {
            historical = Some(name.to_string_lossy().into_owned());
        }
        std::fs::write(history.home.path().join("ledger/demo").join(name), bytes).expect("introduce actual captured entry bytes");
    }
    historical.expect("payload includes the actual Historical file")
}

fn legacy_baseline(binary: &Path) -> (History, BTreeMap<PathBuf, Vec<u8>>) {
    let history = fixture(false);
    share_history(&history);
    let payload = historical_payload(&history);
    // Disposable pre-Historical control state. Commits/trees are retained,
    // including P2 in its recording root; no production ref is involved.
    history.lab.jj_work(["bookmark", "set", RELEASE, "-r", history.p1.as_str(), "--allow-backwards"]);
    lab::git_output(history.lab.temp_path(), ["--git-dir", history.lab.temp_origin().to_str().expect("origin"), "update-ref", "refs/heads/integration", history.p1.as_str()]);
    history.lab.fetch_work();
    exact(&invoke_release(&history, binary, &["include", M1]), 0);
    exact(&invoke_release(&history, binary, &["include", M2]), 0);
    lab::fast_forward(&history.lab, RELEASE);
    exact(&invoke_release(&history, binary, &["adopt", RELEASE, "--why", "fixture valid legacy baseline"]), 0);
    publish(&history.lab);
    let current = commit_at(&history.lab, RELEASE);
    publication(&history.lab, &history.home, &current);
    exact(&invoke_release(&history, binary, &["cut", "--at", current.as_str()]), 0);
    assert!(!ledger_entries(&history.home).iter().any(|entry| entry.kind == Kind::Historical));
    (history, payload)
}

#[derive(Clone, Copy, Debug)]
enum Operation { Cut, At, Corrects, Include, Drop, AdvanceM1, AdvanceK, Rebase, Adopt, OtherName }

const OPERATIONS: &[Operation] = &[Operation::Cut, Operation::At, Operation::Corrects, Operation::Include,
    Operation::Drop, Operation::AdvanceM1, Operation::AdvanceK, Operation::Rebase, Operation::Adopt, Operation::OtherName];

fn prepare_operation(binary: &Path, operation: Operation) -> (History, BTreeMap<PathBuf, Vec<u8>>, Vec<String>) {
    let (history, payload) = legacy_baseline(binary);
    let args: Vec<String> = match operation {
        Operation::Cut | Operation::At => {
            let current = commit_at(&history.lab, RELEASE);
            let next = compose(&history.lab, &[current.as_str()], &[("plain-next.txt", "ordinary next\n")]);
            publish(&history.lab);
            publication(&history.lab, &history.home, &next);
            if matches!(operation, Operation::At) { vec!["cut".into(), "--at".into(), next.to_string()] } else { vec!["cut".into()] }
        }
        Operation::Corrects => {
            let published = commit_at(&history.lab, RELEASE);
            history.lab.branch("feat/abandoned", "abandoned.txt", "unpublished\n");
            exact(&invoke_release(&history, binary, &["include", "feat/abandoned"]), 0);
            let abandoned = commit_at(&history.lab, RELEASE);
            history.lab.jj_work(["bookmark", "set", RELEASE, "-r", published.as_str(), "--allow-backwards"]);
            history.lab.jj_work(["abandon", abandoned.as_str(), "--ignore-immutable"]);
            history.lab.branch("feat/correction", "correction.txt", "replacement\n");
            compose(&history.lab, &[published.as_str(), "feat/correction"], &[]);
            publish(&history.lab);
            vec!["cut".into(), "--corrects".into(), abandoned.to_string()]
        }
        Operation::Include => {
            history.lab.branch("feat/new", "new.txt", "new member\n");
            vec!["include".into(), "feat/new".into()]
        }
        Operation::Drop => vec!["drop".into(), M2.into(), "--why".into(), "fixture drop".into()],
        Operation::AdvanceM1 | Operation::AdvanceK => {
            let branch = if matches!(operation, Operation::AdvanceM1) { M1 } else { INHERITED };
            lab::extend_branch(&history.lab, branch, "ordinary-advance.txt", "real descendant advance\n");
            vec!["advance".into(), branch.into()]
        }
        Operation::Rebase => {
            history.lab.advance_upstream("real legacy rebase target\n");
            vec!["rebase".into(), "main@upstream".into()]
        }
        Operation::Adopt => {
            lab::edit_by_hand(&history.lab, RELEASE, &[("ordinary-resolution.txt", "reviewed\n")]);
            vec!["adopt".into(), RELEASE.into(), "--why".into(), "fixture resolution".into()]
        }
        Operation::OtherName => {
            let registry = history.home.path().join("repos.toml");
            let source = std::fs::read_to_string(&registry).expect("registry");
            std::fs::write(registry, source.replace("release_branch = \"integration\"", "release_branch = \"other\"" )).expect("another fixed name on this fork");
            history.lab.jj_work(["bookmark", "forget", "--include-remotes", RELEASE]);
            vec!["cut".into()]
        }
    };
    (history, payload, args)
}

fn successful_compositions(home: &Path) -> Vec<Vec<u8>> {
    raw_entries(home).into_values().filter(|bytes| {
        let text = String::from_utf8_lossy(bytes);
        text.contains("\ncut ") || text.contains("\nedited ") || text.contains("\nrebased ")
    }).collect()
}

fn valid_operation(binary: &Path, operation: Operation) {
    let (history, _, args) = prepare_operation(binary, operation);
    let before = successful_compositions(history.home.path());
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    exact(&invoke_release(&history, binary, &args), 0);
    let after = successful_compositions(history.home.path());
    assert!(after.iter().any(|entry| !before.contains(entry)), "{operation:?} did not reach its recording operation");
    assert!(!ledger_entries(&history.home).iter().any(|entry| entry.kind == Kind::Historical));
}

pub(super) fn legacy_operation_controls() {
    let binary = lab::knives_binary();
    for operation in OPERATIONS {
        lab::historical_capture::case(&format!("valid-{operation:?}"), || valid_operation(&binary, *operation));
    }
}

pub(super) fn old_client_inventory(binary: &Path) {
    for operation in OPERATIONS {
        lab::historical_capture::case(&format!("write-{operation:?}"), || {
            let (history, payload, args) = prepare_operation(binary, *operation);
            let state = Snapshot::take(&history);
            let before = successful_compositions(history.home.path());
            let args: Vec<_> = args.iter().map(String::as_str).collect();
            exact(&invoke_release(&history, binary, &args), 0);
            assert!(successful_compositions(history.home.path()).iter().any(|entry| !before.contains(entry)), "valid {operation:?} control did not record");
            state.restore();
            let filename = insert_payload(&history, &payload);
            let before = raw_entries(history.home.path());
            let bookmarks = lab::visible_commits_and_bookmarks(history.lab.work_path());
            let refs = super::retention_refs(&history.lab);
            let output = invoke_release(&history, binary, &args);
            exact(&output, 3);
            let message = text(&output);
            assert!(message.contains(&filename) && message.contains("kind"), "not the required UnknownKind refusal: {message}");
            assert_eq!(raw_entries(history.home.path()), before, "old writer appended or changed an entry");
            assert_eq!(lab::visible_commits_and_bookmarks(history.lab.work_path()), bookmarks);
            assert_eq!(super::retention_refs(&history.lab), refs, "unknown kind was visible before preparation/publication");
        });
    }
    for args in [
        vec!["--json", "notch", RELEASE, "--repo", "demo"],
        vec!["--json", "notch", RELEASE, "--events", "--repo", "demo"],
        vec!["--json", "status", "demo"], vec!["--json", "audit", "demo"],
        vec!["--json", "release", "--repo", "demo", "members", RELEASE, "--verify"],
        vec!["--text", "sync", "demo", "--no-github"], vec!["--text", "ledger", "sweep"],
    ] {
        let (history, payload) = legacy_baseline(binary);
        let control = invoke(&history, binary, &args);
        assert!(matches!(control.status.code(), Some(0 | 1)), "invalid read control: {}", text(&control));
        let filename = insert_payload(&history, &payload);
        let before = raw_entries(history.home.path());
        let output = invoke(&history, binary, &args);
        assert!(matches!(output.status.code(), Some(0 | 1 | 3)), "invalid old read: {}", text(&output));
        assert_eq!(raw_entries(history.home.path()), before, "old reader changed the unknown entry bytes");
        let historical = payload.get(Path::new(&filename)).expect("Historical payload");
        assert_eq!(std::fs::read(history.home.path().join("ledger/demo").join(&filename)).expect("unknown bytes remain"), *historical);
        if args.contains(&"sweep") || args.contains(&"sync") {
            assert!(transport_contains(&history, &filename, historical), "old transport failed to retain/send the actual Historical bytes");
        }
    }
    // A physically separate fork with no Historical entry remains writable.
    valid_operation(binary, Operation::At);
}

fn transport_contains(history: &History, filename: &str, expected: &[u8]) -> bool {
    let remote = history.lab.temp_path().join("historical-ledger.git");
    let refs = lab::git_output(history.lab.temp_path(), ["--git-dir", remote.to_str().expect("ledger"), "for-each-ref", "--format=%(objectname)"]);
    for commit in refs.lines() {
        let paths = lab::git_output(history.lab.temp_path(), ["--git-dir", remote.to_str().expect("ledger"), "ls-tree", "-r", "--name-only", commit]);
        for path in paths.lines().filter(|path| Path::new(path).file_name().is_some_and(|name| name == filename)) {
            let output = lab::historical_capture::tool_output(Command::new("git").args(["--git-dir", remote.to_str().expect("ledger"), "show", &format!("{commit}:{path}")]).current_dir(history.lab.temp_path())).expect("read transported bytes");
            if output.status.success() && output.stdout == expected { return true; }
        }
    }
    false
}

pub(super) fn legacy_differential(old: &Path) {
    for loss in [false, true] {
        let (history, _, mut args) = prepare_operation(old, Operation::At);
        if loss {
            let borrowed: Vec<_> = args.iter().map(String::as_str).collect();
            exact(&invoke_release(&history, old, &borrowed), 0);
            let parent = commit_at(&history.lab, RELEASE);
            let subject = compose(&history.lab, &[parent.as_str()], &[("m1.txt", "m1 one\n")]);
            publish(&history.lab);
            publication(&history.lab, &history.home, &subject);
            args = vec!["cut".into(), "--at".into(), subject.to_string()];
        }
        let state = Snapshot::take(&history);
        let before = ledger_entries(&history.home);
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        let old_output = invoke_release(&history, old, &args);
        exact(&old_output, if loss { 3 } else { 0 });
        let old_after = ledger_entries(&history.home);
        let old_fields = (!loss).then(|| new_cut_fields(&history, &before));
        let old_members = loss.then(|| member_read(&history, old));
        state.restore();
        let head_output = invoke_release(&history, &lab::knives_binary(), &args);
        assert_eq!(head_output.status.code(), old_output.status.code());
        let head_after = ledger_entries(&history.home);
        if loss {
            assert_eq!(old_after, before);
            assert_eq!(head_after, before);
            assert_eq!(Some(member_read(&history, &lab::knives_binary())), old_members,
                "legacy member, base, path, kind and line identities must match completely");
            let old_text = text(&old_output);
            let head_text = text(&head_output);
            let charges = |value: &str| value.lines().filter(|line| {
                line.contains("added line lost") || line.contains("removed line restored")
            }).map(str::trim).map(str::to_owned).collect::<Vec<_>>();
            assert_eq!(charges(&head_text), charges(&old_text));
            assert!(!charges(&head_text).is_empty(), "the refusal must reach its real line gate");
            for output in [&head_text, &old_text] {
                assert!(output.contains(M1) && output.contains("m1.txt:2") && output.contains("m1 two"), "{output}");
            }
        } else {
            assert_eq!(Some(new_cut_fields(&history, &before)), old_fields,
                "ordinary structured fields match except the current recording timestamp");
        }
    }
}

pub(super) fn status_legacy_comparison(old: &Path) {
    let history = status_fixture();
    for claimed in [false, true] {
        if claimed { exact(&lab::knives_start(&history.lab, &history.home, RELEASE), 0); }
        let head = invoke(&history, &lab::knives_binary(), &["--json", "status", "demo"]);
        exact(&head, 0);
        let old_output = invoke(&history, old, &["--json", "status", "demo"]);
        exact(&old_output, 3);
        let head: Value = serde_json::from_slice(&head.stdout).expect("head status JSON");
        let mut old: Value = serde_json::from_slice(&old_output.stdout).expect("old status JSON");
        assert_status_rows(&history, &head, claimed);
        assert_status_rows(&history, &old, claimed);
        let head_problems = head["problems"].as_array().expect("head problems");
        let old_problems = old["problems"].as_array().expect("old problems");
        let extra: Vec<_> = old_problems.iter().filter(|problem| !head_problems.contains(problem)).collect();
        assert_eq!(extra.len(), 1, "only UnknownKind may differ: {old}");
        let filename = entry_file(history.home.path(), &history.event());
        let difference = extra[0].to_string();
        assert!(difference.contains(filename.file_name().expect("Historical filename").to_str().expect("UTF-8")) && difference.contains("kind"), "not solely the Historical UnknownKind: {difference}");
        old["problems"] = head["problems"].clone();
        assert_eq!(old, head, "N1 forbids every other difference, including releases, findings and branch rows");
    }
}

#[derive(Clone, Copy, Debug)]
enum Consumer { Audit, Gate, Include, Drop, OldHeld, Replaced, Adopt, Superseded, Members, Withdrawal, Off, Unrelated, Below, Mixed, Scoped, ScopedWithdrawn, ScopedHorizon }

struct Prepared {
    history: History,
    args: Vec<String>,
    expected: i32,
    target: CommitId,
}

fn prepare_consumer(consumer: Consumer) -> Prepared {
    if matches!(consumer, Consumer::Withdrawal) {
        return prepare_withdrawal();
    }
    let history = if matches!(consumer, Consumer::Audit | Consumer::Members | Consumer::Unrelated) {
        super::fixture_with_member_fix(false, true)
    } else {
        fixture(false)
    };
    let first = history.record();
    let mut target = history.m1.clone();
    let (args, expected): (Vec<String>, i32) = match consumer {
        Consumer::Audit => { history.lab.jj_work(["bookmark", "forget", "--include-remotes", RELEASE]); (vec!["cut".into()], 0) }
        Consumer::Members => (vec!["members".into(), RELEASE.into(), "--verify".into()], 0),
        Consumer::Gate | Consumer::OldHeld | Consumer::Replaced => {
            lab::extend_branch(&history.lab, M1, "inherited.txt", "kept one\n");
            if matches!(consumer, Consumer::Gate) {
                let advanced = commit_at(&history.lab, M1);
                compose(&history.lab, &[history.p2.as_str(), advanced.as_str(), history.m2.as_str()], &[("inherited.txt", "kept one\n")]);
                publish(&history.lab);
                (vec!["cut".into()], 3)
            } else { (vec!["advance".into(), M1.into()], 3) }
        }
        Consumer::Include | Consumer::Drop => {
            lab::edit_by_hand(&history.lab, RELEASE, &[("fix.txt", "reviewed replacement fix\n")]);
            ran(&run(&history.lab, &history.home, &["adopt", RELEASE, "--why", "fixture held-base fix"]));
            if matches!(consumer, Consumer::Include) {
                history.lab.branch("feat/new", "new.txt", "new\n");
                (vec!["include".into(), "feat/new".into()], 0)
            } else { (vec!["drop".into(), M2.into(), "--why".into(), "fixture drop".into()], 0) }
        }
        Consumer::Adopt => {
            lab::edit_by_hand(&history.lab, RELEASE, &[("fix.txt", "reviewed replacement fix\n")]);
            (vec!["adopt".into(), RELEASE.into(), "--why".into(), "fixture resolution".into()], 0)
        }
        Consumer::Superseded => {
            lab::extend_branch(&history.lab, M1, "m2.txt", "independent m1 addition\n");
            ran(&run(&history.lab, &history.home, &["advance", M1]));
            assert!(!history.lab.revision(history.lab.work_path(), "integration & conflicts()", "commit_id").is_empty(), "must reach an actual conflict");
            lab::edit_by_hand(&history.lab, RELEASE, &[("m2.txt", "m2 one\nm2 two\n"), ("fix.txt", "reviewed replacement fix\n")]);
            (vec!["adopt".into(), RELEASE.into(), "--why".into(), "fixture resolution".into()], 1)
        }
        Consumer::Withdrawal => return prepare_withdrawal(),
        Consumer::Off => {
            history.lab.jj_work(["rebase", "-r", M1, "-d", "main@origin", "--ignore-immutable"]);
            target = commit_at(&history.lab, M1);
            (vec!["advance".into(), M1.into()], 0)
        }
        Consumer::Unrelated => {
            // An unrelated descendant is not associated merely by ancestry.
            let unrelated = on(&history.lab, "feat/unrelated", &[history.p1.as_str()], &[("unrelated.txt", "unrelated\n")]);
            target = unrelated;
            (vec!["include".into(), "feat/unrelated".into()], 3)
        }
        Consumer::Below | Consumer::Mixed => {
            lab::extend_branch(&history.lab, M1, "advanced.txt", "advanced\n");
            let advanced = commit_at(&history.lab, M1);
            ran(&run(&history.lab, &history.home, &["advance", M1]));
            let write = commit_at(&history.lab, RELEASE);
            let parents = knives::jj::Repo::open(history.lab.work_path()).expect("fixture").parent_commits(write.as_str()).expect("actual parents");
            let root = commit_at(&history.lab, "main@upstream-");
            let references: Vec<_> = parents.iter().collect();
            super::extra_event(&history, &first, &write, &root, &references, "2099-01-01T00:00:00Z");
            if matches!(consumer, Consumer::Below) { std::fs::remove_file(entry_file(history.home.path(), &first)).expect("reader-only below-base context"); }
            let (_, reading) = history.audit(&advanced);
            let expected_base = if matches!(consumer, Consumer::Mixed) { history.p1.clone() } else { commit_at(&history.lab, "main@origin") };
            assert_eq!(reading["fork_point"], expected_base.as_str());
            on(&history.lab, "feat/change-fix", &[history.p1.as_str()], &[("fix.txt", "member replacement fix\n")]);
            target = advanced;
            (vec!["include".into(), "feat/change-fix".into()], if matches!(consumer, Consumer::Mixed) { 0 } else { 3 })
        }
        Consumer::Scoped | Consumer::ScopedWithdrawn | Consumer::ScopedHorizon => {
            let current = ordinary_sequence(&history);
            // Labelled schema-valid reader states: published Historical
            // cannot normally be withdrawn by the production --corrects route.
            if matches!(consumer, Consumer::ScopedWithdrawn) {
                let mut withdrawal = first.clone();
                withdrawal.kind = Kind::Event;
                withdrawal.historical = None;
                withdrawal.inherited_predecessor = None;
                withdrawal.ts = "2099-01-01T00:00:00Z".into();
                withdrawal.parents.clear();
                withdrawal.evidence = vec![history.p2.to_string(), current.to_string()];
                withdrawal.text = knives::release_model::withdrawal_text(
                    RELEASE, (knives::release_model::RecordedWriteKind::Cut, &history.p2),
                    ("origin", &current),
                );
                knives::ledger::Ledger::at(history.home.path().join("ledger/demo"))
                    .append(&withdrawal).expect("synthetic inactive-history reader state");
            } else {
                let mut other = first.clone();
                other.subject = Some("other-release".into());
                other.text = other.text.replacen("cut integration ", "cut other-release ", 1);
                replace_event(&history.home, &first, &other);
            }
            on(&history.lab, "feat/scoped-fix", &[history.p1.as_str()], &[("fix.txt", "reviewed replacement fix\n")]);
            if matches!(consumer, Consumer::ScopedHorizon) {
                let target = compose(&history.lab, &[current.as_str(), "feat/scoped-fix"], &[]);
                publish(&history.lab);
                publication(&history.lab, &history.home, &target);
                let future = compose(&history.lab, &[target.as_str(), history.m1.as_str(), history.m2.as_str()], &[]);
                publish(&history.lab);
                super::extra_event(&history, &first, &future, &history.p1,
                    &[&target, &history.m1, &history.m2], "2099-01-02T00:00:00Z");
                (vec!["cut".into(), "--at".into(), target.to_string()], 3)
            } else {
                (vec!["include".into(), "feat/scoped-fix".into()], 3)
            }
        }
    };
    mark(Prepared { history, args, expected, target })
}

fn mark(prepared: Prepared) -> Prepared {
    prepared.history.lab.jj_work(["bookmark", "set", "keep/historical-target", "-r", prepared.target.as_str(), "--allow-backwards"]);
    assert_eq!(commit_at(&prepared.history.lab, "keep/historical-target"), prepared.target);
    prepared
}

fn prepare_withdrawal() -> Prepared {
    let (history, abandoned, subject) = super::historical_cases::correction_fixture();
    let target = history.m1.clone();
    mark(Prepared { history, args: vec!["cut".into(), "--at".into(), subject.to_string(), "--corrects".into(), abandoned.to_string()], expected: 0, target })
}

pub(super) fn focused_mutant_comparisons(external: &ExternalBinaries) {
    for (patch, consumer, different) in [
        ("c1-audit-unpinned.patch", Consumer::Audit, true),
        ("c2-gate-unpinned.patch", Consumer::Gate, true),
        ("c3-current-held-unpinned.patch", Consumer::Include, true),
        ("c3-current-held-unpinned.patch", Consumer::Drop, true),
        ("c4-old-held-unpinned.patch", Consumer::OldHeld, true),
        ("c5-replaced-tip-unpinned.patch", Consumer::Replaced, true),
        ("c6-adopt-held-unpinned.patch", Consumer::Adopt, true),
        ("c7-adopt-superseded-unpinned.patch", Consumer::Superseded, true),
        ("c8-members-audit-unpinned.patch", Consumer::Members, true),
        ("c9-withdrawal-unpinned.patch", Consumer::Withdrawal, true),
        ("p1-new-tip-unpinned.patch", Consumer::Off, false),
        ("p3-unrelated-tip-unpinned.patch", Consumer::Unrelated, false),
        ("p5-below-base-unpinned.patch", Consumer::Below, false),
        ("p5-ignore-ineligible.patch", Consumer::Mixed, false),
        ("p11-scoped-tip-unpinned.patch", Consumer::Scoped, false),
        ("p11-scoped-tip-unpinned.patch", Consumer::ScopedWithdrawn, false),
        ("p11-scoped-tip-unpinned.patch", Consumer::ScopedHorizon, false),
    ] {
        for gate in [false, true] {
            if gate && !matches!(consumer, Consumer::Below | Consumer::Mixed | Consumer::Scoped | Consumer::ScopedWithdrawn) {
                continue;
            }
            lab::historical_capture::case(&format!("mutant-{consumer:?}-gate-{gate}"), || {
                let mut prepared = prepare_consumer(consumer);
                if gate {
                    let source = commit_at(&prepared.history.lab, RELEASE);
                    let member = prepared.args.get(1).expect("included branch").clone();
                    let subject = compose(&prepared.history.lab, &[source.as_str(), &member], &[]);
                    publish(&prepared.history.lab);
                    publication(&prepared.history.lab, &prepared.history.home, &subject);
                    prepared.args = vec!["cut".into(), "--at".into(), subject.to_string()];
                }
                let mutant = external.mutants.get(patch).expect("required named mutant");
                compare_prepared(prepared, mutant, consumer, different);
            });
        }
    }
    lab::historical_capture::case("mutant-C1-committed", || {
        let history = fixture(true);
        let args = history.args().into_iter().map(str::to_owned).collect();
        let target = history.m1.clone();
        let prepared = mark(Prepared { history, args, target, expected: 0 });
        let mutant = external.mutants.get("c1-audit-unpinned.patch").expect("C1 control");
        compare_prepared(prepared, mutant, Consumer::Audit, true);
    });
}

fn recorded_texts(after: &BTreeMap<PathBuf, Vec<u8>>, before: &BTreeMap<PathBuf, Vec<u8>>) -> Vec<String> {
    after.iter().filter(|(path, bytes)| before.get(*path) != Some(*bytes)).map(|(_, bytes)| {
        std::str::from_utf8(bytes).expect("entry UTF-8").split_once("\n+++\n").expect("entry body").1.trim().to_owned()
    }).collect()
}

fn new_cut_fields(history: &History, before: &[knives::ledger::Entry]) -> toml::Value {
    let event = ledger_entries(&history.home).into_iter()
        .find(|entry| !before.contains(entry) && entry.text.starts_with("cut "))
        .expect("actual ordinary cut event");
    let source = std::fs::read_to_string(entry_file(history.home.path(), &event))
        .expect("raw ordinary frontmatter");
    let mut header: toml::Value = source.strip_prefix("+++\n").expect("TOML opening")
        .split_once("\n+++").expect("TOML close").0.parse().expect("generic TOML");
    header.as_table_mut().expect("frontmatter table").remove("ts");
    header
}

fn current_identity(history: &History, template: &str) -> String {
    history.lab.revision(history.lab.work_path(), "present(integration)", template)
}

fn normalized_write_output(output: &std::process::Output, history: &History, before: &str) -> String {
    let mut rendered = text(output);
    let current = current_identity(history, "commit_id");
    if !current.is_empty() && current != before {
        for generated in [current, current_identity(history, "change_id")] {
            rendered = rendered.replace(&generated, "<new-write-identity>");
            if let Some(short) = generated.get(..12) {
                rendered = rendered.replace(short, "<new-write-identity>");
            }
        }
    }
    rendered
}

fn invoke_prepared(prepared: &Prepared, binary: &Path) -> std::process::Output {
    let args: Vec<_> = prepared.args.iter().map(String::as_str).collect();
    let format = if prepared.args.first().is_some_and(|argument| argument == "members") {
        ReleaseOutput::Json
    } else {
        ReleaseOutput::Text
    };
    lab::release_command_with_binary(
        &prepared.history.lab, &prepared.history.home, format, &args, binary,
    ).env("KNIVES_OWNER", "historical-recorder").captured_output().expect("focused consumer call")
}

fn compare_prepared(prepared: Prepared, mutant: &Mutant, consumer: Consumer, different: bool) {
    if matches!(consumer, Consumer::Off | Consumer::Below | Consumer::Mixed | Consumer::Scoped | Consumer::ScopedWithdrawn) {
        let head = member_read(&prepared.history, &lab::knives_binary());
        let control = member_read(&prepared.history, &mutant.binary);
        assert_eq!(head, control, "the applicable C8 requested base and complete charged identities");
    }
    let state = Snapshot::take(&prepared.history);
    let before = raw_entries(prepared.history.home.path());
    let identity = current_identity(&prepared.history, "commit_id");
    let head = invoke_prepared(&prepared, &lab::knives_binary());
    exact(&head, prepared.expected);
    let head_text = normalized_write_output(&head, &prepared.history, &identity);
    let head_events = raw_entries(prepared.history.home.path());
    state.restore();
    assert_eq!(raw_entries(prepared.history.home.path()), before, "identical ledger for the focused comparator");
    let control = invoke_prepared(&prepared, &mutant.binary);
    let control_text = normalized_write_output(&control, &prepared.history, &identity);
    let control_events = raw_entries(prepared.history.home.path());
    if different {
        let head_data = recorded_texts(&head_events, &before);
        let control_data = recorded_texts(&control_events, &before);
        assert!(head.status.code() != control.status.code() || head_text != control_text || head_data != control_data,
            "{} was not detected at {consumer:?}", mutant.name);
        if matches!(consumer, Consumer::Members) {
            let head: Value = serde_json::from_slice(&head.stdout).expect("head member JSON");
            let control: Value = serde_json::from_slice(&control.stdout).expect("control member JSON");
            assert_ne!(head["audit"]["members"], control["audit"]["members"]);
        }
        if matches!(consumer, Consumer::Withdrawal) {
            assert_ne!(head_data, control_data, "C9 must change actual dropped-member identities");
        }
    } else {
        assert_eq!(head.status.code(), control.status.code(), "{}", mutant.name);
        assert_eq!(head_text, control_text, "{}: requested base and complete charged identities", mutant.name);
    }
}

fn member_read(history: &History, binary: &Path) -> Value {
    let output = lab::release_command_with_binary(
        &history.lab, &history.home, ReleaseOutput::Json,
        &["members", RELEASE, "--verify"], binary,
    ).captured_output().expect("actual member reader");
    assert!(matches!(output.status.code(), Some(0 | 1)), "{}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).expect("actual member JSON");
    let members = report["audit"]["members"].as_array().expect("complete member readings");
    assert!(!members.is_empty(), "the comparator must reach audit_cut through gather_members");
    Value::Array(members.clone())
}
