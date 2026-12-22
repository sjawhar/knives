//! The same disposable lab, with explicit released and focused-control binaries.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use knives::commands::release::{CarriedFrom, carried_row};
use knives::ids::CommitId;
use knives::ledger::{Entry, Kind};
use serde::Deserialize;
use serde_json::Value;

use super::historical_cases::{
    Snapshot, assert_status_rows, entry_file, exact, git_facts, invoke, invoke_release,
    ordinary_sequence, raw_entries, share_history, status_fixture,
};
use super::{
    CaptureCommand as _, History, INHERITED, M1, M2, RELEASE, compose, fixture, lab,
    ledger_entries, on, publication, publish, ran, replace_event, run, text,
};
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
pub(crate) struct ExternalBinaries {
    pub(super) old_621: PathBuf,
    pub(super) old_624: PathBuf,
    mutants: BTreeMap<String, Mutant>,
}

impl ExternalBinaries {
    pub(super) fn required() -> Self {
        let head = PathBuf::from(
            std::env::var_os("KNIVES_TEST_BINARY")
                .expect("external scenario requires KNIVES_TEST_BINARY"),
        );
        let capture = PathBuf::from(
            std::env::var_os("KNIVES_TEST_CAPTURE_DIR")
                .expect("external scenario requires persistent KNIVES_TEST_CAPTURE_DIR"),
        );
        let old_621 = super::older_binary("6.1.21", "KNIVES_TEST_OLD_621");
        let old_624 = super::older_binary("6.1.24", "KNIVES_TEST_OLD_624");
        for (binary, digest) in [
            (
                &old_621,
                "43cedcf78ec22ad8fff4fc1b4760b00db60f5104dcf44b16cce473c5cd14b645",
            ),
            (
                &old_624,
                "343e583d4af642f9af819b0311fb40824b51cf03205b114fab3e245c46765a93",
            ),
        ] {
            assert_eq!(
                lab::historical_capture::file_sha256(binary).expect("actual released binary"),
                digest
            );
        }
        let manifest: MutantManifest = serde_json::from_slice(
            &std::fs::read(capture.join("mutants.json")).expect("required focused-mutant manifest"),
        )
        .expect("focused-mutant manifest JSON");
        assert!(
            manifest.source_sha.len() == 40
                && manifest
                    .source_sha
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit()),
            "manifest binds the externally built full source SHA"
        );
        assert_eq!(
            manifest.head_sha256,
            lab::historical_capture::file_sha256(&head).expect("head binary")
        );
        let mut mutants = BTreeMap::new();
        for mutant in manifest.mutants {
            assert_eq!(
                mutant.patch_sha256,
                lab::historical_capture::sha256(
                    &std::fs::read(&mutant.patch).expect("retained source patch")
                )
            );
            assert_eq!(
                mutant.binary_sha256,
                lab::historical_capture::file_sha256(&mutant.binary)
                    .expect("required focused-control binary")
            );
            assert!(
                mutants.insert(mutant.name.clone(), mutant).is_none(),
                "unique mutant names"
            );
        }
        for name in MUTANTS {
            assert!(
                mutants.contains_key(*name),
                "missing required focused control {name}"
            );
        }
        Self {
            old_621,
            old_624,
            mutants,
        }
    }
}

const MUTANTS: &[&str] = &[
    "p1-new-tip-unpinned.patch",
    "p3-unrelated-tip-unpinned.patch",
    "p5-below-base-unpinned.patch",
    "p5-ignore-ineligible.patch",
    "p11-scoped-tip-unpinned.patch",
    "c1-audit-unpinned.patch",
    "c2-gate-unpinned.patch",
    "c3-current-held-unpinned.patch",
    "c4-old-held-unpinned.patch",
    "c5-replaced-tip-unpinned.patch",
    "c6-adopt-held-unpinned.patch",
    "c7-adopt-superseded-unpinned.patch",
    "c8-members-audit-unpinned.patch",
    "c9-withdrawal-unpinned.patch",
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
    ran(&run(
        &history.lab,
        &history.home,
        &["cut", "--at", ordinary.as_str()],
    ));
    let entry = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| {
            entry.evidence.first() == Some(&ordinary.to_string()) && entry.kind == Kind::Event
        })
        .expect("actual ordinary record following Historical");
    assert_eq!(
        entry.inherited_predecessor.as_deref(),
        Some(history.p1.as_str())
    );
    let payload = raw_entries(history.home.path())
        .into_iter()
        .filter(|(name, bytes)| before.get(name) != Some(bytes))
        .collect();
    let vault = history
        .lab
        .temp_path()
        .join("historical-payload-objects.git");
    lab::git_output(
        history.lab.temp_path(),
        [
            "clone",
            "--mirror",
            "--no-hardlinks",
            history.lab.temp_origin().to_str().expect("origin"),
            vault.to_str().expect("vault"),
        ],
    );
    snapshot.restore();
    lab::git_output(
        history.lab.work_path(),
        [
            "fetch",
            vault.to_str().expect("vault"),
            "+refs/knives/*:refs/knives/*",
        ],
    );
    lab::git_output(
        history.lab.temp_path(),
        [
            "--git-dir",
            history.lab.temp_origin().to_str().expect("origin"),
            "fetch",
            vault.to_str().expect("vault"),
            "+refs/knives/*:refs/knives/*",
        ],
    );
    payload
}

fn insert_payload(history: &History, payload: &BTreeMap<PathBuf, Vec<u8>>) -> String {
    let mut historical = None;
    for (name, bytes) in payload {
        let source = std::str::from_utf8(bytes).expect("actual TOML bytes");
        let frontmatter = source
            .strip_prefix("+++\n")
            .expect("frontmatter")
            .split_once("\n+++")
            .expect("frontmatter close")
            .0;
        let header: toml::Value = toml::from_str(frontmatter).expect("TOML");
        if header["kind"].as_str() == Some("historical") {
            historical = Some(name.to_string_lossy().into_owned());
        }
        std::fs::write(lab::ledger_path(history.home.path()).join(name), bytes)
            .expect("introduce actual captured entry bytes");
    }
    historical.expect("payload includes the actual Historical file")
}

fn legacy_baseline(binary: &Path, with_payload: bool) -> (History, BTreeMap<PathBuf, Vec<u8>>) {
    let history = fixture(false);
    share_history(&history);
    let payload = if with_payload {
        historical_payload(&history)
    } else {
        BTreeMap::new()
    };
    // Disposable pre-Historical control state. Commits/trees are retained,
    // including P2 in its recording root; no production ref is involved.
    history.lab.jj_work([
        "bookmark",
        "set",
        RELEASE,
        "-r",
        history.p1.as_str(),
        "--allow-backwards",
    ]);
    lab::git_output(
        history.lab.temp_path(),
        [
            "--git-dir",
            history.lab.temp_origin().to_str().expect("origin"),
            "update-ref",
            "refs/heads/integration",
            history.p1.as_str(),
        ],
    );
    history.lab.fetch_work();
    // Fresh trunk-based members leave the captured Historical objects alone.
    // The ordinary baseline explicitly merges P1 as a carrier, not as a member.
    let m1 = on(
        &history.lab,
        M1,
        &["main@origin"],
        &[("m1.txt", "m1 one\nm1 two\n")],
    );
    let m2 = on(
        &history.lab,
        M2,
        &["main@origin"],
        &[("m2.txt", "m2 one\nm2 two\n")],
    );
    let current = compose(
        &history.lab,
        &[
            m1.as_str(),
            m2.as_str(),
            history.inherited.as_str(),
            history.p1.as_str(),
        ],
        &[],
    );
    assert_eq!(
        git_facts(&history.lab, &current).1,
        vec![
            m1.to_string(),
            m2.to_string(),
            history.inherited.to_string(),
            history.p1.to_string(),
        ]
    );
    publish(&history.lab);
    publication(&history.lab, &history.home, &current);
    exact(
        &invoke_release(&history, binary, &["cut", "--at", current.as_str()]),
        0,
    );
    assert!(
        !ledger_entries(&history.home)
            .iter()
            .any(|entry| entry.kind == Kind::Historical)
    );
    (history, payload)
}

#[derive(Clone, Copy, Debug)]
enum Operation {
    Cut,
    At,
    Corrects,
    Include,
    Drop,
    AdvanceM1,
    AdvanceK,
    Rebase,
    Adopt,
    OtherName,
}

const OPERATIONS: &[Operation] = &[
    Operation::Cut,
    Operation::At,
    Operation::Corrects,
    Operation::Include,
    Operation::Drop,
    Operation::AdvanceM1,
    Operation::AdvanceK,
    Operation::Rebase,
    Operation::Adopt,
    Operation::OtherName,
];

fn prepare_operation(
    binary: &Path,
    operation: Operation,
    with_payload: bool,
) -> (History, BTreeMap<PathBuf, Vec<u8>>, Vec<String>) {
    let (history, payload) = legacy_baseline(binary, with_payload);
    let args: Vec<String> = match operation {
        Operation::Cut | Operation::At => {
            let current = commit_at(&history.lab, RELEASE);
            let next = compose(
                &history.lab,
                &[current.as_str()],
                &[("plain-next.txt", "ordinary next\n")],
            );
            publish(&history.lab);
            publication(&history.lab, &history.home, &next);
            if matches!(operation, Operation::At) {
                vec!["cut".into(), "--at".into(), next.to_string()]
            } else {
                vec!["cut".into()]
            }
        }
        Operation::Corrects => {
            let published = commit_at(&history.lab, RELEASE);
            history
                .lab
                .branch("feat/abandoned", "abandoned.txt", "unpublished\n");
            exact(
                &invoke_release(&history, binary, &["include", "feat/abandoned"]),
                0,
            );
            let abandoned = commit_at(&history.lab, RELEASE);
            history.lab.jj_work([
                "bookmark",
                "set",
                RELEASE,
                "-r",
                published.as_str(),
                "--allow-backwards",
            ]);
            history
                .lab
                .jj_work(["abandon", abandoned.as_str(), "--ignore-immutable"]);
            history
                .lab
                .branch("feat/correction", "correction.txt", "replacement\n");
            compose(
                &history.lab,
                &["feat/abandoned", "feat/correction", published.as_str()],
                &[],
            );
            publish(&history.lab);
            vec!["cut".into(), "--corrects".into(), abandoned.to_string()]
        }
        Operation::Include => {
            history.lab.branch("feat/new", "new.txt", "new member\n");
            vec!["include".into(), "feat/new".into()]
        }
        Operation::Drop => vec![
            "drop".into(),
            M2.into(),
            "--why".into(),
            "fixture drop".into(),
        ],
        Operation::AdvanceM1 | Operation::AdvanceK => {
            let branch = if matches!(operation, Operation::AdvanceM1) {
                M1
            } else {
                INHERITED
            };
            lab::extend_branch(
                &history.lab,
                branch,
                "ordinary-advance.txt",
                "real descendant advance\n",
            );
            vec!["advance".into(), branch.into()]
        }
        Operation::Rebase => {
            history.lab.advance_upstream("real legacy rebase target\n");
            vec!["rebase".into(), "main@upstream".into()]
        }
        Operation::Adopt => {
            lab::edit_by_hand(
                &history.lab,
                RELEASE,
                &[("ordinary-resolution.txt", "reviewed\n")],
            );
            vec![
                "adopt".into(),
                RELEASE.into(),
                "--why".into(),
                "fixture resolution".into(),
            ]
        }
        Operation::OtherName => {
            let registry = history.home.path().join("repos.toml");
            let source = std::fs::read_to_string(&registry).expect("registry");
            std::fs::write(
                registry,
                source.replace(
                    "release_branch = \"integration\"",
                    "release_branch = \"other\"",
                ),
            )
            .expect("another fixed name on this fork");
            history
                .lab
                .jj_work(["bookmark", "forget", "--include-remotes", RELEASE]);
            vec!["cut".into()]
        }
    };
    (history, payload, args)
}

fn valid_operation(binary: &Path, operation: Operation) {
    let (history, _, args) = prepare_operation(binary, operation, false);
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    run_valid_operation(&history, binary, operation, &args);
}

fn run_valid_operation(history: &History, binary: &Path, operation: Operation, args: &[&str]) {
    let before = ledger_entries(&history.home);
    let selected = match operation {
        Operation::Include => Some(("feat/new", true)),
        Operation::Drop => Some((M2, false)),
        Operation::AdvanceM1 => Some((M1, true)),
        Operation::AdvanceK => Some((INHERITED, true)),
        _ => None,
    }
    .map(|(name, included)| (commit_at(&history.lab, name), included));
    exact(&invoke_release(history, binary, args), 0);
    let name = if matches!(operation, Operation::OtherName) {
        "other"
    } else {
        RELEASE
    };
    let written = commit_at(&history.lab, name);
    let after = ledger_entries(&history.home);
    let event = after
        .iter()
        .find(|entry| {
            !before.contains(entry)
                && entry.kind == Kind::Event
                && entry
                    .evidence
                    .first()
                    .is_some_and(|commit| commit == written.as_str())
                && (entry.text.starts_with("cut ") || entry.text.starts_with("edited "))
        })
        .expect("the intended operation records its actual resulting write");
    assert!(event.historical.is_none());
    let (_, parents) = git_facts(&history.lab, &written);
    assert_eq!(
        event
            .parents
            .iter()
            .map(|parent| parent.commit.clone())
            .collect::<Vec<_>>(),
        parents
    );
    if let Some((member, included)) = selected {
        assert_eq!(
            parents.contains(&member.to_string()),
            included,
            "{operation:?}"
        );
    }
    if matches!(operation, Operation::Rebase) {
        let target = commit_at(&history.lab, "main@upstream");
        assert_eq!(
            lab::git_output(
                history.lab.work_path(),
                ["merge-base", target.as_str(), written.as_str(),]
            ),
            target.as_str()
        );
    }
    if matches!(operation, Operation::Adopt) {
        assert_eq!(
            lab::file_at_revision(&history.lab, RELEASE, "ordinary-resolution.txt"),
            "reviewed\n"
        );
    }
    if matches!(operation, Operation::Corrects) {
        let corrected = args[2];
        assert!(
            after.iter().any(|entry| {
                !before.contains(entry)
                    && entry.kind == Kind::Event
                    && entry.text.starts_with("withdrew")
                    && entry.text.contains(&corrected[..12])
            }),
            "the valid correction must actually withdraw the named ordinary write"
        );
    }
    assert!(!after.iter().any(|entry| entry.kind == Kind::Historical));
}

pub(crate) fn legacy_operation_controls() {
    let binary = lab::knives_binary();
    for operation in OPERATIONS {
        lab::historical_capture::case(&format!("valid-{operation:?}"), || {
            valid_operation(&binary, *operation);
        });
    }
}

pub(crate) fn old_client_inventory(binary: &Path) {
    for operation in OPERATIONS {
        lab::historical_capture::case(&format!("write-{operation:?}"), || {
            let (history, payload, args) = prepare_operation(binary, *operation, true);
            let state = Snapshot::take(&history);
            let args: Vec<_> = args.iter().map(String::as_str).collect();
            run_valid_operation(&history, binary, *operation, &args);
            state.restore();
            let filename = insert_payload(&history, &payload);
            let before = raw_entries(history.home.path());
            let bookmarks = lab::visible_commits_and_bookmarks(history.lab.work_path()).1;
            let refs = super::retention_refs(&history.lab);
            let output = invoke_release(&history, binary, &args);
            exact(&output, 3);
            let message = text(&output);
            assert!(
                message.contains(&filename) && message.contains("kind"),
                "not the required UnknownKind refusal: {message}"
            );
            let after = raw_entries(history.home.path());
            for (path, bytes) in &before {
                assert_eq!(
                    after.get(path),
                    Some(bytes),
                    "old transport must preserve existing entry bytes"
                );
            }
            for (path, bytes) in &after {
                if !before.contains_key(path) {
                    let body = std::str::from_utf8(bytes)
                        .expect("entry UTF-8")
                        .split_once("\n+++\n")
                        .expect("entry body")
                        .1
                        .trim();
                    assert!(
                        !body.starts_with("cut ") && !body.starts_with("edited "),
                        "an older client must append no successful release record: {body}"
                    );
                }
            }
            assert_eq!(
                lab::visible_commits_and_bookmarks(history.lab.work_path()).1,
                bookmarks
            );
            assert_eq!(
                super::retention_refs(&history.lab),
                refs,
                "unknown kind was visible before preparation/publication"
            );
        });
    }
    for args in [
        vec!["--json", "notch", RELEASE, "--repo", "demo"],
        vec!["--json", "notch", RELEASE, "--events", "--repo", "demo"],
        vec!["--json", "status", "demo"],
        vec!["--json", "audit", "demo"],
        vec![
            "--json", "release", "--repo", "demo", "members", RELEASE, "--verify",
        ],
        vec!["--text", "ledger", "sweep"],
    ] {
        let (history, payload) = legacy_baseline(binary, true);
        let control = invoke(&history, binary, &args);
        assert!(
            matches!(control.status.code(), Some(0 | 1)),
            "invalid read control: {}",
            text(&control)
        );
        let filename = insert_payload(&history, &payload);
        let historical = payload
            .get(Path::new(&filename))
            .expect("Historical payload");
        if args.contains(&"sweep") {
            assert!(
                !transport_contains(&history, &filename, historical),
                "Historical bytes were already in the transport before old sweep"
            );
        }
        let before = raw_entries(history.home.path());
        let output = invoke(&history, binary, &args);
        assert!(
            matches!(output.status.code(), Some(0 | 1 | 3)),
            "invalid old read: {}",
            text(&output)
        );
        assert_eq!(
            raw_entries(history.home.path()),
            before,
            "old reader changed the unknown entry bytes"
        );
        assert_eq!(
            std::fs::read(lab::ledger_path(history.home.path()).join(&filename))
                .expect("unknown bytes remain"),
            *historical
        );
        if args.contains(&"sweep") {
            assert!(
                transport_contains(&history, &filename, historical),
                "old transport failed to retain/send the actual Historical bytes"
            );
        }
    }
    lab::historical_capture::case("sync-receive", || {
        let (history, payload) = legacy_baseline(binary, true);
        let remote = history.lab.temp_path().join("historical-ledger.git");
        let clone = lab::own_store_clone(&history.lab, "historical-old-sync-receiver");
        let receiver = lab::second_machine(history.home.path());
        lab::share(receiver.path(), "historical-old-receiver", &remote);
        let sync = || {
            lab::knives_command_with_binary(
                &clone,
                (receiver.path(), history.lab.temp_path()),
                &["--text", "sync", "demo", "--no-github"],
                binary,
            )
            .env("KNIVES_OWNER", "historical-recorder")
            .env(
                "PATH",
                super::forge_shim::path_with_gh_shim(
                    &history.lab.temp_path().join("historical-forge"),
                ),
            )
            .env("XDG_CACHE_HOME", receiver.path().join("forge-cache"))
            .captured_output()
            .expect("run old sync on the receiver")
        };
        let control = sync();
        assert!(
            matches!(control.status.code(), Some(0 | 1)),
            "invalid incoming sync control: {}",
            text(&control)
        );
        let filename = insert_payload(&history, &payload);
        let historical = payload
            .get(Path::new(&filename))
            .expect("Historical payload");
        assert!(!lab::ledger_path(receiver.path()).join(&filename).exists());
        let published = invoke(
            &history,
            &lab::knives_binary(),
            &["--text", "ledger", "sweep"],
        );
        exact(&published, 0);
        assert!(transport_contains(&history, &filename, historical));
        assert!(!lab::ledger_path(receiver.path()).join(&filename).exists());
        let pulled = sync();
        assert!(
            matches!(pulled.status.code(), Some(0 | 1 | 3)),
            "invalid old incoming sync: {}",
            text(&pulled)
        );
        let message = text(&pulled);
        assert!(
            message.contains(&filename) && message.contains("kind"),
            "not the required UnknownKind finding: {message}"
        );
        assert_eq!(
            std::fs::read(lab::ledger_path(receiver.path()).join(&filename))
                .expect("old sync received actual Historical bytes"),
            *historical
        );
        assert!(transport_contains(&history, &filename, historical));
        let before_repeat = raw_entries(receiver.path());
        let repeated = sync();
        assert!(
            matches!(repeated.status.code(), Some(0 | 1 | 3)),
            "invalid repeated old sync: {}",
            text(&repeated)
        );
        assert_eq!(raw_entries(receiver.path()), before_repeat);
        assert_eq!(
            std::fs::read(lab::ledger_path(receiver.path()).join(&filename))
                .expect("unknown bytes remain after repeat sync"),
            *historical
        );
    });
    // A physically separate fork with no Historical entry remains writable.
    ordinary_other_fork_control(binary);
}

fn transport_contains(history: &History, filename: &str, expected: &[u8]) -> bool {
    let remote = history.lab.temp_path().join("historical-ledger.git");
    let refs = lab::git_output(
        history.lab.temp_path(),
        [
            "--git-dir",
            remote.to_str().expect("ledger"),
            "for-each-ref",
            "--format=%(objectname)",
        ],
    );
    for commit in refs.lines() {
        let paths = lab::git_output(
            history.lab.temp_path(),
            [
                "--git-dir",
                remote.to_str().expect("ledger"),
                "ls-tree",
                "-r",
                "--name-only",
                commit,
            ],
        );
        for path in paths.lines().filter(|path| {
            Path::new(path)
                .file_name()
                .is_some_and(|name| name == filename)
        }) {
            let output = lab::historical_capture::tool_output(
                Command::new("git")
                    .args([
                        "--git-dir",
                        remote.to_str().expect("ledger"),
                        "show",
                        &format!("{commit}:{path}"),
                    ])
                    .current_dir(history.lab.temp_path()),
            )
            .expect("read transported bytes");
            if output.status.success() && output.stdout == expected {
                return true;
            }
        }
    }
    false
}

pub(crate) fn legacy_differential(old: &Path) {
    for loss in [false, true] {
        let (history, _, mut args) = prepare_operation(old, Operation::At, false);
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
            assert_eq!(
                Some(member_read(&history, &lab::knives_binary())),
                old_members,
                "legacy member, base, path, kind and line identities must match completely"
            );
            let old_text = text(&old_output);
            let head_text = text(&head_output);
            assert_eq!(line_charges(&head_text), line_charges(&old_text));
            assert!(
                !line_charges(&head_text).is_empty(),
                "the refusal must reach its real line gate"
            );
            for output in [&head_text, &old_text] {
                assert!(
                    output.contains(M1) && output.contains("m1.txt:2") && output.contains("m1 two"),
                    "{output}"
                );
            }
        } else {
            assert_eq!(
                Some(new_cut_fields(&history, &before)),
                old_fields,
                "ordinary structured fields match except the current recording timestamp"
            );
        }
    }
    legacy_inconclusive_differential(old);
}

fn legacy_inconclusive_differential(old: &Path) {
    // The third case grows the member's added file in the advance itself and
    // keeps that listing write: it holds the subject's non-blank lines there.
    for (name, absent, same_lines) in [
        ("inconclusive-listing-absent-false", false, false),
        ("inconclusive-listing-absent-true", true, false),
        ("inconclusive-listing-held-same-lines", false, true),
    ] {
        lab::historical_capture::case(name, || {
            let (history, _) = legacy_baseline(old, false);
            let member = commit_at(&history.lab, M1);
            let trunk = commit_at(&history.lab, "main@upstream");
            let base = lab::git_output(
                history.lab.work_path(),
                ["merge-base", member.as_str(), trunk.as_str()],
            );
            let _ = git_facts(&history.lab, &member);
            let (advance_path, advance_text) = if same_lines {
                ("m1.txt", "m1 one\nm1 two\nm1 three\n")
            } else {
                ("advance.txt", "ordinary advance\n")
            };
            lab::extend_branch(&history.lab, M1, advance_path, advance_text);
            exact(&invoke_release(&history, old, &["advance", M1]), 0);
            let listing = commit_at(&history.lab, RELEASE);
            let listing_event = ledger_entries(&history.home)
                .into_iter()
                .find(|event| event.evidence.first() == Some(&listing.to_string()))
                .expect("the real ordinary advance record");
            assert!(listing_event.loss_references.contains(&member.to_string()));
            history
                .lab
                .branch("feat/after", "after.txt", "ordinary member\n");
            exact(
                &invoke_release(&history, old, &["include", "feat/after"]),
                0,
            );
            let newest = commit_at(&history.lab, RELEASE);
            let newest_event = ledger_entries(&history.home)
                .into_iter()
                .find(|event| event.evidence.first() == Some(&newest.to_string()))
                .expect("the real later ordinary edit");
            assert!(!newest_event.loss_references.contains(&member.to_string()));
            let files: &[(&str, &str)] = if same_lines {
                &[("reviewed.txt", "reviewed addition\n")]
            } else {
                &[("m1.txt", "m1 one\nm1 two\nreviewed addition\n")]
            };
            let subject = compose(&history.lab, &[newest.as_str()], files);
            if same_lines {
                assert_eq!(
                    lab::file_at_revision(&history.lab, listing.as_str(), "m1.txt"),
                    lab::file_at_revision(&history.lab, subject.as_str(), "m1.txt"),
                    "the held listing write holds the subject's lines of the member's file"
                );
            }
            publish(&history.lab);
            publication(&history.lab, &history.home, &subject);
            if absent {
                lab::unpublish(&history.lab, &listing);
            }
            let checkout = lab::own_store_clone(&history.lab, "legacy-inconclusive");
            let mut sync = lab::knives_command_with_binary(
                &checkout,
                (history.home.path(), history.lab.temp_path()),
                &["--text", "sync", "demo", "--no-github"],
                old,
            );
            exact(
                &sync
                    .captured_output()
                    .expect("ordinary independent-clone sync"),
                0,
            );
            let opened = knives::jj::Repo::open(&checkout).expect("independent legacy clone");
            assert!(opened.resolve_commit(member.as_str()).is_ok());
            assert!(opened.resolve_commit(&base).is_ok());
            assert!(opened.resolve_commit(newest.as_str()).is_ok());
            assert_eq!(opened.resolve_commit(listing.as_str()).is_err(), absent);
            drop(opened);
            let object = lab::historical_capture::tool_output(
                Command::new("git")
                    .args(["cat-file", "-e", listing.as_str()])
                    .current_dir(&checkout)
                    .env("HOME", history.lab.temp_path()),
            )
            .expect("capture actual listing-object availability");
            assert_eq!(object.status.success(), !absent);
            let entries = ledger_entries(&history.home);
            assert!(entries.iter().all(|event| event.kind != Kind::Historical));
            assert!(
                entries
                    .iter()
                    .all(|event| event.inherited_predecessor.is_none())
            );
            eprintln!(
                "P6 inconclusive member={member} base={base} listing={listing} newest={newest} \
                 subject={subject} listing_absent={absent} listing_event={listing_event:?}"
            );
            let state = Snapshot::take_in(&history, &checkout);
            let execute = |binary: &Path| {
                lab::release_command_with_binary(
                    (&history.lab, &history.home),
                    ReleaseOutput::Text,
                    &["cut", "--at", subject.as_str()],
                    binary,
                )
                .current_dir(&checkout)
                .captured_output()
                .expect("real no-Historical inconclusive recording")
            };
            let old_output = execute(old);
            let old_entries = ledger_entries(&history.home);
            let old_fields = matches!(old_output.status.code(), Some(0 | 1))
                .then(|| new_cut_fields(&history, &entries));
            state.restore();
            let head_output = execute(&lab::knives_binary());
            eprintln!(
                "P6 inconclusive old exit={:?}\n{}\nhead exit={:?}\n{}",
                old_output.status.code(),
                text(&old_output),
                head_output.status.code(),
                text(&head_output)
            );
            assert!(
                matches!(old_output.status.code(), Some(0 | 1)),
                "the legacy control must record the inconclusive member, not refuse: {}",
                text(&old_output)
            );
            assert!(
                text(&old_output).lines().any(|line| {
                    line.contains(member.short()) && line.contains("carry check inconclusive")
                }),
                "the old control must read the requested old tip as inconclusive: {}",
                text(&old_output)
            );
            assert!(old_entries.iter().any(|event| {
                !entries.contains(event)
                    && event.kind == Kind::Event
                    && event.text.starts_with("cut ")
                    && event.evidence.first() == Some(&subject.to_string())
            }));
            assert_eq!(
                head_output.status.code(),
                old_output.status.code(),
                "P6 must preserve a valid legacy inconclusive recording"
            );
            assert!(ledger_entries(&history.home).iter().any(|event| {
                !entries.contains(event)
                    && event.kind == Kind::Event
                    && event.text.starts_with("cut ")
                    && event.evidence.first() == Some(&subject.to_string())
            }));
            assert_eq!(
                Some(new_cut_fields(&history, &entries)),
                old_fields,
                "P6 keeps the ordinary event fields, except the recording timestamp"
            );
            assert_eq!(
                line_charges(&text(&head_output)),
                line_charges(&text(&old_output))
            );
        });
    }
}

pub(crate) fn status_legacy_comparison(old: &Path) {
    let history = status_fixture();
    for claimed in [false, true] {
        if claimed {
            exact(&lab::knives_start(&history.lab, &history.home, RELEASE), 0);
        }
        let head = invoke(
            &history,
            &lab::knives_binary(),
            &["--json", "status", "demo"],
        );
        exact(&head, 0);
        let old_output = invoke(&history, old, &["--json", "status", "demo"]);
        exact(&old_output, 3);
        let mut head: Value = serde_json::from_slice(&head.stdout).expect("head status JSON");
        let mut old: Value = serde_json::from_slice(&old_output.stdout).expect("old status JSON");
        assert_status_rows(&head, claimed);
        assert_status_rows(&old, claimed);
        let head_problems = head.get("problems").map_or(&[][..], |problems| {
            problems.as_array().expect("head problems").as_slice()
        });
        let mut old_problems = old["problems"].as_array().expect("old problems").clone();
        let unknown = old_problems
            .iter()
            .position(|problem| !head_problems.contains(problem))
            .expect("the old reader must report the Historical UnknownKind");
        let difference = old_problems.remove(unknown).to_string();
        assert_eq!(
            old_problems.as_slice(),
            head_problems,
            "only UnknownKind may differ: {old}"
        );
        let filename = entry_file(history.home.path(), &history.event());
        assert!(
            difference.contains(
                filename
                    .file_name()
                    .expect("Historical filename")
                    .to_str()
                    .expect("UTF-8")
            ) && difference.contains("kind"),
            "not solely the Historical UnknownKind: {difference}"
        );
        if let Some(problems) = head.get("problems") {
            old["problems"] = problems.clone();
        } else {
            old.as_object_mut()
                .expect("status object")
                .remove("problems");
        }
        // Raw captures keep both measured durations. Only this exact timing
        // key is outside N1's semantic comparison.
        for report in [&mut head, &mut old] {
            assert!(
                report["forge"]["elapsed_ms"].as_u64().is_some(),
                "the raw forge duration must be a whole number: {report}"
            );
            report["forge"]
                .as_object_mut()
                .expect("forge status")
                .remove("elapsed_ms");
        }
        assert_eq!(
            old, head,
            "N1 forbids every other difference, including releases, findings and branch rows"
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum Consumer {
    Audit,
    AuditCommitted,
    Gate,
    Include,
    Drop,
    DropSensitive,
    OldHeld,
    Replaced,
    Adopt,
    Superseded,
    Members,
    Withdrawal,
    Off,
    Unrelated,
    Below,
    Mixed,
    Scoped,
    ScopedWithdrawn,
    ScopedHorizon,
}

struct Prepared {
    history: History,
    args: Vec<String>,
    expected: i32,
    target: CommitId,
    audit_revision: Option<CommitId>,
}

fn prepare_consumer(consumer: Consumer, gate: bool) -> Prepared {
    if matches!(consumer, Consumer::DropSensitive) {
        return prepare_sensitive_drop();
    }
    if matches!(consumer, Consumer::Withdrawal) {
        return prepare_withdrawal();
    }
    let history = match consumer {
        Consumer::OldHeld | Consumer::ScopedHorizon => {
            super::fixture_profile(super::FixtureShape {
                restore_trunk: true,
                ..super::FixtureShape::default()
            })
        }
        Consumer::Audit | Consumer::AuditCommitted | Consumer::Members => {
            super::fixture_with_member_fix(false, true)
        }
        _ => fixture(false),
    };
    let first = match consumer {
        // M1 puts the trunk's `sensitive.txt` line back over P1's fix by
        // hand: a loss of the fix's line, which `--allow-loss` records.
        Consumer::OldHeld | Consumer::ScopedHorizon => {
            history.record_losing_fix_lines(&[("sensitive.txt", "predecessor line", M1)])
        }
        // M2 changes P1's `fix.txt` line: a loss of the fix's line, which
        // `--allow-loss` records.
        Consumer::Audit | Consumer::AuditCommitted | Consumer::Members => {
            history.record_losing_fix_lines(&[("fix.txt", "predecessor retained fix", M2)])
        }
        _ => history.record(),
    };
    let mut target = history.m1.clone();
    let mut audit_revision = None;
    let (args, expected): (Vec<String>, i32) = match consumer {
        Consumer::Audit => {
            history
                .lab
                .jj_work(["bookmark", "forget", "--include-remotes", RELEASE]);
            (vec!["cut".into()], 0)
        }
        Consumer::AuditCommitted => {
            // The committed path: `cut --at` of a published merge of P2, its
            // carrier, M1 and M2, with P2's tree. P2 holds M1, so the unpinned
            // reader does not lift M1's base to P1.
            let merged = [
                history.p2.as_str(),
                history.m1.as_str(),
                history.m2.as_str(),
            ];
            let subject = compose(&history.lab, &merged, &[]);
            let (tree, parents) = git_facts(&history.lab, &subject);
            assert_eq!(tree, history.tree, "the subject must hold P2's tree");
            assert_eq!(parents, merged);
            publish(&history.lab);
            publication(&history.lab, &history.home, &subject);
            (vec!["cut".into(), "--at".into(), subject.to_string()], 0)
        }
        Consumer::Members => (vec!["members".into(), RELEASE.into(), "--verify".into()], 0),
        Consumer::Gate | Consumer::Replaced => {
            lab::extend_branch(&history.lab, M1, "inherited.txt", "kept one\n");
            if matches!(consumer, Consumer::Gate) {
                // The advanced M1's own change, read from P1, the base the
                // Historical record gives it, takes `kept two` out of
                // `feat/inherited`'s lines: the gate carries that line by
                // M1's change, and the record goes ahead. Read from its
                // ordinary base, the trunk, M1's change holds no such line.
                let advanced = commit_at(&history.lab, M1);
                let subject = compose(
                    &history.lab,
                    &[history.p2.as_str(), advanced.as_str(), history.m2.as_str()],
                    &[("inherited.txt", "kept one\n")],
                );
                publish(&history.lab);
                publication(&history.lab, &history.home, &subject);
                (vec!["cut".into()], 0)
            } else {
                (vec!["advance".into(), M1.into()], 3)
            }
        }
        Consumer::OldHeld => {
            lab::edit_by_hand(
                &history.lab,
                RELEASE,
                &[("sensitive.txt", "predecessor line\n")],
            );
            exact(
                &run(
                    &history.lab,
                    &history.home,
                    &[
                        "adopt",
                        RELEASE,
                        "--why",
                        "fixture accounts for restored-base line",
                    ],
                ),
                1,
            );
            lab::extend_branch(&history.lab, M1, "advanced.txt", "advanced\n");
            (vec!["advance".into(), M1.into()], 0)
        }
        Consumer::Include => {
            ran(&run(
                &history.lab,
                &history.home,
                &["drop", M1, "--why", "fixture temporarily excludes M1"],
            ));
            // K is still an inherited member after dropping M1. Remove its
            // redundant membership through the supported drop operation,
            // while M2 continues to hold every K line through P1.
            ran(&run(
                &history.lab,
                &history.home,
                &["drop", INHERITED, "--why", "fixture M2 retains K's lines"],
            ));
            assert_eq!(
                lab::file_at_revision(&history.lab, RELEASE, "inherited.txt"),
                "kept one\nkept two\n"
            );
            lab::edit_by_hand(
                &history.lab,
                RELEASE,
                &[("fix.txt", "reviewed replacement fix\n")],
            );
            ran(&run(
                &history.lab,
                &history.home,
                &["adopt", RELEASE, "--why", "fixture held-base fix"],
            ));
            (vec!["include".into(), M1.into()], 0)
        }
        Consumer::Drop => (
            vec![
                "drop".into(),
                M2.into(),
                "--why".into(),
                "fixture drop".into(),
            ],
            0,
        ),
        Consumer::Adopt => {
            lab::edit_by_hand(
                &history.lab,
                RELEASE,
                &[("fix.txt", "reviewed replacement fix\n")],
            );
            (
                vec![
                    "adopt".into(),
                    RELEASE.into(),
                    "--why".into(),
                    "fixture resolution".into(),
                ],
                0,
            )
        }
        Consumer::Superseded => {
            lab::extend_branch(&history.lab, M1, "m2.txt", "independent m1 addition\n");
            ran(&run(&history.lab, &history.home, &["advance", M1]));
            assert!(
                !history
                    .lab
                    .revision(
                        history.lab.work_path(),
                        "integration & conflicts()",
                        "commit_id"
                    )
                    .is_empty(),
                "must reach an actual conflict"
            );
            lab::edit_by_hand(
                &history.lab,
                RELEASE,
                &[
                    ("m2.txt", "m2 one\nm2 two\n"),
                    ("fix.txt", "reviewed replacement fix\n"),
                ],
            );
            (
                vec![
                    "adopt".into(),
                    RELEASE.into(),
                    "--why".into(),
                    "fixture resolution".into(),
                ],
                1,
            )
        }
        Consumer::Withdrawal => return prepare_withdrawal(),
        Consumer::Off => {
            history.lab.jj_work([
                "rebase",
                "-s",
                M1,
                "-d",
                "main@origin",
                "--ignore-immutable",
            ]);
            target = commit_at(&history.lab, M1);
            audit_revision = Some(commit_at(&history.lab, RELEASE));
            history.lab.jj_work([
                "bookmark",
                "set",
                RELEASE,
                "-r",
                history.p2.as_str(),
                "--allow-backwards",
            ]);
            (vec!["advance".into(), M1.into()], 0)
        }
        Consumer::Unrelated => {
            // An unrelated descendant is not associated merely by ancestry.
            // Otherwise K's ancestry makes include refuse as a member advance,
            // before the requested new-tip HeldBase reader can run.
            ran(&run(
                &history.lab,
                &history.home,
                &["drop", INHERITED, "--why", "fixture M1 and M2 retain K"],
            ));
            lab::edit_by_hand(
                &history.lab,
                RELEASE,
                &[("fix.txt", "reviewed replacement fix\n")],
            );
            ran(&run(
                &history.lab,
                &history.home,
                &["adopt", RELEASE, "--why", "fixture retained hand fix"],
            ));
            let unrelated = on(
                &history.lab,
                "feat/unrelated",
                &[history.p1.as_str()],
                &[("unrelated.txt", "unrelated\n")],
            );
            let current = commit_at(&history.lab, RELEASE);
            audit_revision = Some(compose(
                &history.lab,
                &[current.as_str(), unrelated.as_str()],
                &[],
            ));
            history.lab.jj_work([
                "bookmark",
                "set",
                RELEASE,
                "-r",
                current.as_str(),
                "--allow-backwards",
            ]);
            target = unrelated;
            (vec!["include".into(), "feat/unrelated".into()], 3)
        }
        Consumer::Below | Consumer::Mixed => {
            lab::extend_branch(&history.lab, M1, "advanced.txt", "advanced\n");
            let advanced = commit_at(&history.lab, M1);
            ran(&run(&history.lab, &history.home, &["advance", M1]));
            let write = commit_at(&history.lab, RELEASE);
            let parents = knives::jj::Repo::open(history.lab.work_path())
                .expect("fixture")
                .parent_commits(write.as_str())
                .expect("actual parents");
            let root = super::trunk_parent(&history.lab);
            let references: Vec<_> = parents.iter().collect();
            super::extra_event(
                (&history, &first),
                (&write, &root),
                &references,
                "2099-01-01T00:00:00Z",
            );
            if matches!(consumer, Consumer::Below) {
                std::fs::remove_file(entry_file(history.home.path(), &first))
                    .expect("reader-only below-base context");
                // No event records P2 now, so while it is integration@origin
                // every edit refuses before it reads a member
                // (`unrecorded_published_refusal`): publish the recorded advance.
                publish(&history.lab);
            }
            let (_, reading) = history.audit(&advanced);
            let expected_base = if matches!(consumer, Consumer::Mixed) {
                history.p1.clone()
            } else {
                commit_at(&history.lab, "main@origin")
            };
            assert_eq!(reading["fork_point"], expected_base.as_str());
            on(
                &history.lab,
                "feat/change-fix",
                &["main@origin"],
                &[("new.txt", "new member\n")],
            );
            target = advanced;
            if gate {
                let subject = compose(
                    &history.lab,
                    &[write.as_str(), "feat/change-fix"],
                    &[("m2.txt", "m2 one\n")],
                );
                publish(&history.lab);
                publication(&history.lab, &history.home, &subject);
                // `members --verify` does not read a carrier, and the subject
                // merges `write` as one: the target is a member of `write`.
                audit_revision = Some(write);
                (vec!["cut".into(), "--at".into(), subject.to_string()], 3)
            } else {
                (vec!["include".into(), "feat/change-fix".into()], 0)
            }
        }
        Consumer::Scoped | Consumer::ScopedWithdrawn | Consumer::ScopedHorizon => {
            if matches!(consumer, Consumer::ScopedHorizon) {
                assert_eq!(
                    lab::file_at_revision(&history.lab, M1, "sensitive.txt"),
                    lab::file_at_revision(&history.lab, "main@upstream", "sensitive.txt")
                );
                assert_ne!(
                    lab::file_at_revision(&history.lab, M1, "sensitive.txt"),
                    lab::file_at_revision(&history.lab, history.p1.as_str(), "sensitive.txt")
                );
            }
            let (current, _) = ordinary_sequence(&history, 0);
            if !gate && !matches!(consumer, Consumer::ScopedHorizon) {
                // K's ancestry would make the new tip look like a member advance.
                // M1 and M2 keep its lines without its editable membership.
                ran(&run(
                    &history.lab,
                    &history.home,
                    &["drop", INHERITED, "--why", "fixture M1 and M2 retain K"],
                ));
                lab::edit_by_hand(
                    &history.lab,
                    RELEASE,
                    &[("fix.txt", "reviewed replacement fix\n")],
                );
                ran(&run(
                    &history.lab,
                    &history.home,
                    &["adopt", RELEASE, "--why", "fixture retained hand fix"],
                ));
            }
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
                    RELEASE,
                    (knives::release_model::RecordedWriteKind::Cut, &history.p2),
                    ("origin", &current),
                );
                knives::ledger::Ledger::at(lab::ledger_path(history.home.path()))
                    .append(&withdrawal)
                    .expect("synthetic inactive-history reader state");
            } else {
                let mut other = first.clone();
                other.subject = Some("other-release".into());
                other.text = other
                    .text
                    .replacen("cut integration ", "cut other-release ", 1);
                replace_event(&history.home, &first, &other);
            }
            let files = if gate && !matches!(consumer, Consumer::ScopedHorizon) {
                vec![("fix.txt", "reviewed replacement fix\n")]
            } else {
                vec![("new.txt", "unrelated member\n")]
            };
            on(
                &history.lab,
                "feat/scoped-fix",
                &[history.p1.as_str()],
                &files,
            );
            if gate || matches!(consumer, Consumer::ScopedHorizon) {
                let losses = if matches!(consumer, Consumer::ScopedHorizon) {
                    vec![
                        ("m1.txt", "m1 one\n"),
                        ("sensitive.txt", "predecessor line\n"),
                    ]
                } else {
                    Vec::new()
                };
                let target = compose(
                    &history.lab,
                    &[current.as_str(), "feat/scoped-fix"],
                    &losses,
                );
                publish(&history.lab);
                publication(&history.lab, &history.home, &target);
                if gate {
                    // `members --verify` does not read a carrier, and the cut
                    // subject merges `current` as one: read M1 where P2 merges it.
                    audit_revision = Some(history.p2.clone());
                }
                if matches!(consumer, Consumer::ScopedHorizon) {
                    let future = compose(
                        &history.lab,
                        &[target.as_str(), history.m1.as_str(), history.m2.as_str()],
                        &[],
                    );
                    publish(&history.lab);
                    super::extra_event(
                        (&history, &first),
                        (&future, &history.p1),
                        &[&target, &history.m1, &history.m2],
                        "2099-01-02T00:00:00Z",
                    );
                }
                (vec!["cut".into(), "--at".into(), target.to_string()], 3)
            } else {
                (vec!["include".into(), "feat/scoped-fix".into()], 3)
            }
        }
        Consumer::DropSensitive => return prepare_sensitive_drop(),
    };
    mark(Prepared {
        history,
        args,
        expected,
        target,
        audit_revision,
    })
}

fn prepare_sensitive_drop() -> Prepared {
    // Reuse the R11 duplicate-log drop shape with a change and revert.
    // K removes trunk's A before P1, then M1 restores A and M2's block holds A.
    // The synthetic Historical record explicitly accounts for K's removal
    // being undone. No waiver is supplied to the drop under comparison.
    // Dropping M2 loses M1's P1-based restoration; trunk-to-M1 has no such delta.
    let m1 = "# Changelog\n- restored entry\n## [1.0.0]\n- old 1\n- old 2\n";
    let p1 = "# Changelog\n## [1.0.0]\n- old 1\n- old 2\n";
    let m2 = "# Changelog\n- drop entry\n- restored entry\n## [1.0.0]\n- old 1\n- old 2\n";
    let history = super::fixture_profile(super::FixtureShape {
        trunk_files: &[("CHANGELOG.md", m1)],
        inherited_files: &[("CHANGELOG.md", p1)],
        m1_files: &[("CHANGELOG.md", m1)],
        m2_files: &[("CHANGELOG.md", m2)],
        p2_files: &[("CHANGELOG.md", m2)],
        ..super::FixtureShape::default()
    });
    let recorded = run(&history.lab, &history.home, &history.args());
    exact(&recorded, 0);
    // M1, built on P1, puts back the line K removed: the record carries it
    // by M1's change (the gate's rewrite rule), with no waiver, and records
    // no loss.
    let carried = format!(
        "{INHERITED}@{}: 1 line(s) carried as rewritten by {M1}@{}",
        history.inherited.short(),
        history.m1.short(),
    );
    assert!(text(&recorded).contains(&carried), "{}", text(&recorded));
    assert!(
        !text(&recorded).contains("removed line put back ‹- restored entry›"),
        "{}",
        text(&recorded)
    );
    let event = history.event();
    assert_eq!(event.kind, Kind::Historical);
    assert!(!event.text.contains("; lost:"), "{event:?}");
    assert_eq!(
        lab::file_at_revision(&history.lab, "main@origin", "CHANGELOG.md"),
        lab::file_at_revision(&history.lab, M1, "CHANGELOG.md"),
        "the ordinary delta has no restored entry"
    );
    assert!(
        !lab::file_at_revision(&history.lab, history.p1.as_str(), "CHANGELOG.md")
            .contains("- restored entry"),
        "the predecessor-to-member delta must restore that line"
    );
    let target = history.m1.clone();
    mark(Prepared {
        history,
        args: vec![
            "drop".into(),
            M2.into(),
            "--why".into(),
            "fixture drop".into(),
        ],
        expected: 3,
        target,
        audit_revision: None,
    })
}

fn mark(prepared: Prepared) -> Prepared {
    prepared.history.lab.jj_work([
        "bookmark",
        "set",
        "keep/historical-target",
        "-r",
        prepared.target.as_str(),
        "--allow-backwards",
    ]);
    assert_eq!(
        commit_at(&prepared.history.lab, "keep/historical-target"),
        prepared.target
    );
    prepared
}

fn prepare_withdrawal() -> Prepared {
    let (history, abandoned, subject) = super::historical_cases::correction_fixture();
    let target = history.m1.clone();
    mark(Prepared {
        history,
        args: vec![
            "cut".into(),
            "--at".into(),
            subject.to_string(),
            "--corrects".into(),
            abandoned.to_string(),
        ],
        expected: 0,
        target,
        audit_revision: None,
    })
}

/// Every focused comparison row runs, whatever an earlier one did: each row
/// builds its own fixture and only reads the binaries, and its capture case
/// restores the capture scope as it unwinds. The test then fails naming each
/// failed row with its panic message.
pub(crate) fn focused_mutant_comparisons(external: &ExternalBinaries) {
    let mut failed = Vec::new();
    for (patch, consumer, different) in [
        ("c1-audit-unpinned.patch", Consumer::Audit, true),
        ("c2-gate-unpinned.patch", Consumer::Gate, true),
        ("c3-current-held-unpinned.patch", Consumer::Include, true),
        ("c3-current-held-unpinned.patch", Consumer::Drop, true),
        ("c4-old-held-unpinned.patch", Consumer::OldHeld, true),
        ("c5-replaced-tip-unpinned.patch", Consumer::Replaced, true),
        ("c6-adopt-held-unpinned.patch", Consumer::Adopt, true),
        (
            "c7-adopt-superseded-unpinned.patch",
            Consumer::Superseded,
            true,
        ),
        ("c8-members-audit-unpinned.patch", Consumer::Members, true),
        ("c9-withdrawal-unpinned.patch", Consumer::Withdrawal, true),
        ("p1-new-tip-unpinned.patch", Consumer::Off, false),
        (
            "p3-unrelated-tip-unpinned.patch",
            Consumer::Unrelated,
            false,
        ),
        ("p5-below-base-unpinned.patch", Consumer::Below, false),
        ("p5-ignore-ineligible.patch", Consumer::Mixed, false),
        ("p11-scoped-tip-unpinned.patch", Consumer::Scoped, false),
        (
            "p11-scoped-tip-unpinned.patch",
            Consumer::ScopedWithdrawn,
            false,
        ),
        (
            "p11-scoped-tip-unpinned.patch",
            Consumer::ScopedHorizon,
            false,
        ),
    ] {
        for gate in [false, true] {
            if gate
                && !matches!(
                    consumer,
                    Consumer::Below
                        | Consumer::Mixed
                        | Consumer::Scoped
                        | Consumer::ScopedWithdrawn
                )
            {
                continue;
            }
            comparison_row(
                &mut failed,
                &format!("mutant-{consumer:?}-gate-{gate}"),
                || {
                    let prepared = prepare_consumer(consumer, gate);
                    let mutant = external.mutants.get(patch).expect("required named mutant");
                    compare_prepared(&prepared, mutant, consumer, different);
                    if matches!(consumer, Consumer::Drop) {
                        let sensitive = prepare_consumer(Consumer::DropSensitive, false);
                        compare_prepared(&sensitive, mutant, Consumer::DropSensitive, true);
                    }
                },
            );
        }
    }
    comparison_row(&mut failed, "mutant-C1-committed", || {
        let prepared = prepare_consumer(Consumer::AuditCommitted, false);
        let mutant = external
            .mutants
            .get("c1-audit-unpinned.patch")
            .expect("C1 control");
        compare_prepared(&prepared, mutant, Consumer::AuditCommitted, true);
    });
    assert!(
        failed.is_empty(),
        "{} focused comparison row(s) failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Run one focused comparison row as its capture case `name`. A panic ends
/// this row only: its message joins `failed`, and the caller runs the next.
fn comparison_row(failed: &mut Vec<String>, name: &str, run: impl FnOnce()) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lab::historical_capture::case(name, run);
    }));
    if let Err(payload) = outcome {
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("a panic with no text message");
        failed.push(format!("{name}: {message}"));
    }
}

fn recorded_texts(
    after: &BTreeMap<PathBuf, Vec<u8>>,
    before: &BTreeMap<PathBuf, Vec<u8>>,
) -> Vec<String> {
    after
        .iter()
        .filter(|(path, bytes)| before.get(*path) != Some(*bytes))
        .map(|(_, bytes)| {
            std::str::from_utf8(bytes)
                .expect("entry UTF-8")
                .split_once("\n+++\n")
                .expect("entry body")
                .1
                .trim()
                .to_owned()
        })
        .collect()
}

fn new_cut_fields(history: &History, before: &[knives::ledger::Entry]) -> toml::Value {
    let event = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| !before.contains(entry) && entry.text.starts_with("cut "))
        .expect("actual ordinary cut event");
    let source = std::fs::read_to_string(entry_file(history.home.path(), &event))
        .expect("raw ordinary frontmatter");
    let frontmatter = source
        .strip_prefix("+++\n")
        .expect("TOML opening")
        .split_once("\n+++")
        .expect("TOML close")
        .0;
    let mut header: toml::Value = toml::from_str(frontmatter).expect("generic TOML");
    header
        .as_table_mut()
        .expect("frontmatter table")
        .remove("ts");
    header
}

fn current_identity(history: &History, template: &str) -> String {
    history
        .lab
        .revision(history.lab.work_path(), "present(integration)", template)
}

fn normalized_write_output(
    output: &std::process::Output,
    history: &History,
    before: &str,
) -> String {
    let mut rendered = text(output);
    if !matches!(output.status.code(), Some(0 | 1)) {
        return rendered;
    }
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
    let format = if prepared
        .args
        .first()
        .is_some_and(|argument| argument == "members")
    {
        ReleaseOutput::Json
    } else {
        ReleaseOutput::Text
    };
    lab::release_command_with_binary(
        (&prepared.history.lab, &prepared.history.home),
        format,
        &args,
        binary,
    )
    .env("KNIVES_OWNER", "historical-recorder")
    .captured_output()
    .expect("focused consumer call")
}

fn compare_prepared(prepared: &Prepared, mutant: &Mutant, consumer: Consumer, different: bool) {
    if matches!(
        consumer,
        Consumer::Off
            | Consumer::Unrelated
            | Consumer::Below
            | Consumer::Mixed
            | Consumer::Scoped
            | Consumer::ScopedWithdrawn
    ) {
        let scope = prepared
            .audit_revision
            .as_ref()
            .map(|_| Snapshot::take(&prepared.history));
        if let Some(revision) = &prepared.audit_revision {
            prepared.history.lab.jj_work([
                "bookmark",
                "set",
                RELEASE,
                "-r",
                revision.as_str(),
                "--allow-backwards",
            ]);
        }
        let head = member_read(&prepared.history, &lab::knives_binary());
        let control = member_read(&prepared.history, &mutant.binary);
        assert_eq!(
            head, control,
            "the applicable C8 requested base and complete charged identities"
        );
        assert_requested_base(prepared, consumer, &head);
        if let Some(scope) = scope {
            scope.restore();
        }
    }
    let state = Snapshot::take(&prepared.history);
    let before = raw_entries(prepared.history.home.path());
    let identity = current_identity(&prepared.history, "commit_id");
    let head = invoke_prepared(prepared, &lab::knives_binary());
    exact(&head, prepared.expected);
    let head_text = normalized_write_output(&head, &prepared.history, &identity);
    assert_ineligible_outcome(prepared, consumer, &head_text, (&identity, &before));
    let head_events =
        matches!(consumer, Consumer::Withdrawal).then(|| raw_entries(prepared.history.home.path()));
    let head_tree = matches!(consumer, Consumer::Drop).then(|| {
        git_facts(
            &prepared.history.lab,
            &commit_at(&prepared.history.lab, RELEASE),
        )
        .0
    });
    if matches!(consumer, Consumer::AuditCommitted) {
        assert_recorded_subject(prepared, &before);
    }
    state.restore();
    assert_eq!(
        raw_entries(prepared.history.home.path()),
        before,
        "identical ledger for the focused comparator"
    );
    let control = invoke_prepared(prepared, &mutant.binary);
    let control_text = normalized_write_output(&control, &prepared.history, &identity);
    assert_ineligible_outcome(prepared, consumer, &control_text, (&identity, &before));
    let control_events =
        matches!(consumer, Consumer::Withdrawal).then(|| raw_entries(prepared.history.home.path()));
    if !different {
        assert_eq!(head.status.code(), control.status.code(), "{}", mutant.name);
        assert_eq!(
            head_text, control_text,
            "{}: requested base and complete charged identities",
            mutant.name
        );
        return;
    }
    let expected_control = match consumer {
        Consumer::Audit | Consumer::Adopt | Consumer::Members => 1,
        Consumer::AuditCommitted
        | Consumer::Drop
        | Consumer::DropSensitive
        | Consumer::Withdrawal => 0,
        _ => 3,
    };
    exact(&control, expected_control);
    match consumer {
        Consumer::Audit | Consumer::Include => {
            assert!(
                control_text.contains(M1) && control_text.contains("fix.txt"),
                "{control_text}"
            );
            assert!(
                control_text.contains("predecessor retained fix"),
                "{control_text}"
            );
        }
        // Unpinned, the control charges P1's fix.txt line to M1, and the adopt
        // reporter summarizes that whole-file loss without the line's text.
        Consumer::Adopt => {
            assert!(
                control_text.contains(M1) && control_text.contains("fix.txt"),
                "{control_text}"
            );
            let p1 = prepared.history.p1.as_str();
            let reading = format!("{M1}: read from {p1}, the base a Historical record gives it");
            assert!(
                head_text.contains(&reading) && !control_text.contains(&reading),
                "only the head reads {M1} from P1 {p1}:\n{head_text}\n{control_text}"
            );
            let work = prepared.history.lab.work_path();
            let first_parent = format!("{p1}^1");
            let diff = lab::git_output(
                work,
                [
                    "diff",
                    "--no-color",
                    "--unified=0",
                    &first_parent,
                    p1,
                    "--",
                    "fix.txt",
                ],
            );
            let added: Vec<&str> = diff
                .lines()
                .skip_while(|line| !line.starts_with("@@"))
                .filter_map(|line| line.strip_prefix('+'))
                .filter(|line| !line.trim().is_empty())
                .collect();
            assert!(
                !added.is_empty(),
                "P1 must add a fix.txt line over its first parent: {diff}"
            );
            let tip = prepared.history.m1.as_str();
            let range = lab::git_output(work, ["diff", "--no-color", p1, tip, "--", "fix.txt"]);
            assert!(
                range.is_empty(),
                "{M1}'s own range must add no fix.txt line: {range}"
            );
            let resolution = lab::file_at_revision(&prepared.history.lab, RELEASE, "fix.txt");
            assert!(
                !resolution.lines().any(|line| added.contains(&line)),
                "the adopted fix.txt must hold none of {added:?}: {resolution:?}"
            );
            let n = added.len();
            let commit = commit_at(&prepared.history.lab, RELEASE);
            let (_, parents) = git_facts(&prepared.history.lab, &commit);
            let entries = ledger_entries(&prepared.history.home);
            let recorded = assert_recorded_composition(&entries, &commit, &parents);
            assert_new_entry_file(&prepared.history, recorded, &before);
            let fix: Vec<_> = recorded_losses(&recorded.text)
                .into_iter()
                .filter(|&(_, _, _, file)| file == "fix.txt")
                .collect();
            assert_eq!(
                fix,
                [(M1, n, n, "fix.txt")],
                "the recorded adoption must charge {M1} all {n} of P1's fix.txt lines: {}",
                recorded.text
            );
            let absent = " added line(s) of fix.txt absent from the resolution";
            let summary = format!("!! {M1}: {n} of {n}{absent}");
            assert!(
                control_text
                    .lines()
                    .any(|line| line.trim().starts_with(&summary)),
                "the control must summarize {M1}'s whole fix.txt loss: {control_text}"
            );
            let charged = format!("{M1}: ");
            assert!(
                !head_text
                    .lines()
                    .any(|line| line.contains(&charged) && line.contains(absent)),
                "the head must charge {M1} no fix.txt loss: {head_text}"
            );
        }
        Consumer::Drop => {
            let base = format!(
                "read from {}, the base a Historical record gives it",
                prepared.history.p1
            );
            assert!(head_text.contains(&base) && !control_text.contains(&base));
            let (control_tree, parents) = git_facts(
                &prepared.history.lab,
                &commit_at(&prepared.history.lab, RELEASE),
            );
            assert_eq!(head_tree.as_ref(), Some(&control_tree));
            assert!(!parents.contains(&prepared.history.m2.to_string()));
        }
        Consumer::DropSensitive => {
            assert_eq!(
                line_charges(&head_text),
                vec!["CHANGELOG.md:2: added line lost ‹- restored entry›"]
            );
            assert!(
                head_text.contains(&format!("CHANGELOG.md would lose {M1}'s lines"))
                    && head_text.contains(&format!("edit reference {RELEASE} at {identity}")),
                "{head_text}"
            );
            assert!(line_charges(&control_text).is_empty(), "{control_text}");
            assert_eq!(
                raw_entries(prepared.history.home.path()).len(),
                before.len() + 1
            );
            let commit = commit_at(&prepared.history.lab, RELEASE);
            let (_, parents) = git_facts(&prepared.history.lab, &commit);
            assert!(!parents.contains(&prepared.history.m2.to_string()));
            assert!(
                !lab::file_at_revision(&prepared.history.lab, RELEASE, "CHANGELOG.md")
                    .contains("- restored entry"),
                "the mutant must perform the real lossy drop"
            );
        }
        Consumer::OldHeld => {
            assert!(
                control_text.contains(M1)
                    && control_text.contains("sensitive.txt:1")
                    && control_text.contains("base line"),
                "{control_text}"
            );
        }
        Consumer::Gate | Consumer::Replaced => {
            assert!(control_text.contains("inherited.txt:2") && control_text.contains("kept two"));
            assert!(
                control_text.contains(prepared.target.short()),
                "{control_text}"
            );
            assert_ne!(
                head_text, control_text,
                "the additional requested member charge must differ"
            );
        }
        Consumer::Superseded => {
            assert!(
                control_text.contains("fix.txt")
                    && control_text.contains(prepared.target.short())
                    && control_text.contains("predecessor retained fix"),
                "{control_text}"
            );
        }
        Consumer::Members => {
            let head: Value = serde_json::from_slice(&head.stdout).expect("head member JSON");
            let control: Value =
                serde_json::from_slice(&control.stdout).expect("control member JSON");
            // The requested member's reading, and the audit's finding keys
            // that list it by its label; `unresolved` lists it first in each
            // pair.
            let select = |report: &Value| {
                let member = report["audit"]["members"]
                    .as_array()
                    .expect("member readings")
                    .iter()
                    .find(|member| member["commit"] == prepared.target.as_str())
                    .expect("requested member")
                    .clone();
                let findings = ["missing", "inconclusive", "unresolved"]
                    .into_iter()
                    .filter(|key| {
                        report["audit"][*key]
                            .as_array()
                            .expect("audit finding list")
                            .iter()
                            .any(|entry| *entry == member["label"] || entry[0] == member["label"])
                    })
                    .collect::<Vec<_>>();
                (member, findings)
            };
            let (head, head_findings) = select(&head);
            let (control, control_findings) = select(&control);
            assert_eq!(head["fork_point"], prepared.history.p1.as_str());
            assert_ne!(head["fork_point"], control["fork_point"]);
            assert_eq!(head["lost"], serde_json::json!([]));
            assert_eq!(head["reading"], "carried");
            assert!(head_findings.is_empty(), "{head_findings:?}");
            assert!(control["lost"].as_array().expect("lost lines").iter().any(
                |lost| lost["path"] == "fix.txt"
                    && lost["line"] == 1
                    && lost["text"] == "predecessor retained fix"
            ));
            // Either `carried_forward` value is the unpinned reader's own
            // classification of its stale charge; the reading and the
            // finding are what a consumer sees.
            assert_ne!(control["reading"], "carried");
            assert!(!control_findings.is_empty(), "{control}");
        }
        Consumer::Withdrawal => {
            let head = recorded_texts(
                head_events.as_ref().expect("head withdrawal entries"),
                &before,
            )
            .into_iter()
            .find(|body| body.starts_with("withdrew "))
            .expect("head withdrawal");
            let control = recorded_texts(
                control_events.as_ref().expect("control withdrawal entries"),
                &before,
            )
            .into_iter()
            .find(|body| body.starts_with("withdrew "))
            .expect("control withdrawal");
            assert!(
                head.matches(prepared.target.short()).count()
                    > control.matches(prepared.target.short()).count(),
                "C9 must change the actual withdrawal's dropped member, not an incidental message"
            );
        }
        // The committed path prints a row only for a member it does not read
        // carried (`report_cut_audit`). Pinned at P1, M1 is carried. Read
        // unpinned, it lacks P1's fix line, which P2, its listing write, lacks
        // too, so the control carries that loss forward.
        Consumer::AuditCommitted => {
            assert_recorded_subject(prepared, &before);
            for from in [
                CarriedFrom::Recorded,
                CarriedFrom::Unchecked,
                CarriedFrom::Unledgered,
                CarriedFrom::NewestWrite,
                CarriedFrom::Followed,
            ] {
                let row = carried_row(M1, from);
                assert!(
                    !head_text.lines().any(|line| line == row),
                    "the head must read {M1} carried, not {row:?}: {head_text}"
                );
            }
            assert!(
                !line_charges(&head_text)
                    .iter()
                    .any(|charge| charge.starts_with("fix.txt")),
                "the head must charge no fix.txt line: {head_text}"
            );
            let carried = carried_row(M1, CarriedFrom::NewestWrite);
            assert!(
                control_text.lines().any(|line| line == carried),
                "the control must carry {M1}'s unpinned fix.txt loss forward: {control_text}"
            );
        }
        _ => panic!("a non-discriminating row was marked discriminating"),
    }
}

fn member_read(history: &History, binary: &Path) -> Value {
    let output = lab::release_command_with_binary(
        (&history.lab, &history.home),
        ReleaseOutput::Json,
        &["members", RELEASE, "--verify"],
        binary,
    )
    .captured_output()
    .expect("actual member reader");
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{}",
        text(&output)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("actual member JSON");
    let members = report["audit"]["members"]
        .as_array()
        .expect("complete member readings");
    assert!(
        !members.is_empty(),
        "the comparator must reach audit_cut through gather_members"
    );
    Value::Array(members.clone())
}

fn ordinary_other_fork_control(binary: &Path) {
    let lab = lab::trunk_with(&[("control-base.txt", "separate fork\n")]);
    lab.branch("feat/control", "control.txt", "ordinary member\n");
    let home = lab::fixed_home(&lab, RELEASE);
    let registry = home.path().join("repos.toml");
    let source = std::fs::read_to_string(&registry).expect("separate-fork registry");
    std::fs::write(
        registry,
        source.replace(
            "https://forge.invalid/acme/work.git",
            lab.temp_origin().to_str().expect("local separate fork"),
        ),
    )
    .expect("local-only separate-fork configuration");
    let output =
        lab::release_command_with_binary((&lab, &home), ReleaseOutput::Text, &["cut"], binary)
            .captured_output()
            .expect("unchanged ordinary writer on another fork");
    exact(&output, 0);
    let entries = ledger_entries(&home);
    assert!(
        entries
            .iter()
            .any(|entry| entry.kind == Kind::Event && entry.text.starts_with("cut "))
    );
    assert!(!entries.iter().any(|entry| entry.kind == Kind::Historical));
}

pub(crate) fn ineligible_control_head(row: &str, unrelated: bool) {
    let consumer = if unrelated {
        Consumer::Unrelated
    } else {
        Consumer::Off
    };
    lab::historical_capture::case(row, || {
        let prepared = prepare_consumer(consumer, false);
        if matches!(consumer, Consumer::Off) {
            let scope = Snapshot::take(&prepared.history);
            let revision = prepared
                .audit_revision
                .as_ref()
                .expect("off-P1 audit composition");
            prepared.history.lab.jj_work([
                "bookmark",
                "set",
                RELEASE,
                "-r",
                revision.as_str(),
                "--allow-backwards",
            ]);
            let members = member_read(&prepared.history, &lab::knives_binary());
            assert_requested_base(&prepared, consumer, &members);
            scope.restore();
        }
        assert_head_outcome(&prepared, consumer);
    });
}

pub(crate) fn consumer_inventory() {
    for (row, consumer) in [
        ("C1-candidate", Consumer::Audit),
        ("C2", Consumer::Gate),
        ("C3-include", Consumer::Include),
        ("C3-drop", Consumer::Drop),
        ("C4", Consumer::OldHeld),
        ("C5", Consumer::Replaced),
        ("C6", Consumer::Adopt),
        ("C7", Consumer::Superseded),
        ("C8", Consumer::Members),
        ("C9", Consumer::Withdrawal),
    ] {
        lab::historical_capture::case(row, || {
            let prepared = prepare_consumer(consumer, false);
            assert_head_outcome(&prepared, consumer);
            if matches!(consumer, Consumer::Drop) {
                let sensitive = prepare_consumer(Consumer::DropSensitive, false);
                assert_head_outcome(&sensitive, Consumer::DropSensitive);
            }
        });
    }
    lab::historical_capture::case("C1-committed", || {
        let history = fixture(true);
        let args = history.args().into_iter().map(str::to_owned).collect();
        let target = history.m1.clone();
        let prepared = Prepared {
            history,
            args,
            target,
            expected: 0,
            audit_revision: None,
        };
        assert_head_outcome(&prepared, Consumer::Audit);
    });
}

fn assert_head_outcome(prepared: &Prepared, consumer: Consumer) {
    let before = raw_entries(prepared.history.home.path());
    let bookmarks = lab::visible_commits_and_bookmarks(prepared.history.lab.work_path());
    let identity = matches!(consumer, Consumer::Unrelated | Consumer::ScopedHorizon)
        .then(|| current_identity(&prepared.history, "commit_id"));
    let output = invoke_prepared(prepared, &lab::knives_binary());
    exact(&output, prepared.expected);
    if let Some(identity) = identity {
        assert_ineligible_outcome(prepared, consumer, &text(&output), (&identity, &before));
    }
    if matches!(consumer, Consumer::DropSensitive) {
        assert_eq!(
            line_charges(&text(&output)),
            vec!["CHANGELOG.md:2: added line lost ‹- restored entry›"]
        );
        assert!(
            text(&output).contains(&format!("CHANGELOG.md would lose {M1}'s lines")),
            "{}",
            text(&output)
        );
    }
    if prepared.expected == 3 || matches!(consumer, Consumer::Members) {
        if !matches!(consumer, Consumer::Unrelated | Consumer::ScopedHorizon) {
            assert_eq!(raw_entries(prepared.history.home.path()), before);
        }
        assert_eq!(
            lab::visible_commits_and_bookmarks(prepared.history.lab.work_path()),
            bookmarks
        );
    } else {
        let commit = commit_at(&prepared.history.lab, RELEASE);
        let (_, parents) = git_facts(&prepared.history.lab, &commit);
        let entries = ledger_entries(&prepared.history.home);
        // C2's plain cut of the published subject lists its members, then P2,
        // its carrier (`cut_event` in `src/release_cut.rs`).
        let listed: Vec<String> = if matches!(consumer, Consumer::Gate) {
            let carrier = prepared.history.p2.to_string();
            let (carriers, members): (Vec<String>, Vec<String>) = parents
                .iter()
                .cloned()
                .partition(|parent| *parent == carrier);
            members.into_iter().chain(carriers).collect()
        } else {
            parents.clone()
        };
        let recorded = assert_recorded_composition(&entries, &commit, &listed);
        let historical = prepared
            .args
            .iter()
            .any(|argument| argument == "--predecessor");
        assert_eq!(
            recorded.kind,
            if historical {
                Kind::Historical
            } else {
                Kind::Event
            }
        );
        assert_eq!(recorded.historical.is_some(), historical);
        if matches!(consumer, Consumer::Drop) {
            assert!(!parents.contains(&prepared.history.m2.to_string()));
        }
        if matches!(consumer, Consumer::Withdrawal) {
            let withdrawal = entries
                .iter()
                .find(|entry| {
                    entry.text.starts_with("withdrew ")
                        && entry.evidence.first() == prepared.args.get(4)
                })
                .expect("C9 must reach and record the actual withdrawal");
            assert_eq!(withdrawal.kind, Kind::Event);
            assert_eq!(
                withdrawal.evidence,
                vec![prepared.args[4].clone(), commit.to_string()]
            );
            assert!(withdrawal.text.contains(prepared.target.short()));
            assert!(!recorded.evidence.contains(&prepared.target.to_string()));
            assert_new_entry_file(&prepared.history, withdrawal, &before);
        }
        if matches!(consumer, Consumer::Superseded) {
            let advanced = commit_at(&prepared.history.lab, M1);
            assert!(parents.contains(&advanced.to_string()));
            assert_eq!(
                recorded.loss_references,
                vec![prepared.history.m1.to_string()]
            );
            assert_new_entry_file(&prepared.history, recorded, &before);
            assert_eq!(
                recorded.inherited_predecessor.as_deref(),
                Some(prepared.history.p1.as_str())
            );
            assert_eq!(
                lab::git_output(
                    prepared.history.lab.work_path(),
                    ["show", &format!("{advanced}:m2.txt")],
                ),
                "independent m1 addition"
            );
            assert_eq!(
                lab::git_output(
                    prepared.history.lab.work_path(),
                    ["show", &format!("{commit}:m2.txt")],
                ),
                "m2 one\nm2 two"
            );
            let rendered = text(&output);
            assert!(
                rendered.contains(&format!(
                    "{M1}: 1 of 1 added line(s) of m2.txt absent from the resolution"
                )),
                "{rendered}"
            );
            assert!(
                rendered.contains(&format!(
                    "{M1}: read from {}, the base a Historical record gives it",
                    prepared.history.p1
                )),
                "{rendered}"
            );
        }
    }
    if matches!(consumer, Consumer::Gate) {
        // The credit names P1 as M1's base: the gate read the advanced M1
        // from the base the Historical record gives it, and the commit of
        // M1's that it credits.
        let rendered = text(&output);
        let carried = format!(
            "{INHERITED}@{}: 1 line(s) carried as rewritten by {M1}@{}, whose own commit ",
            prepared.history.inherited.short(),
            commit_at(&prepared.history.lab, M1).short(),
        );
        let on = format!(
            " on {} deleted or replaced them",
            prepared.history.p1.short()
        );
        assert!(
            rendered
                .lines()
                .any(|line| line.contains(&carried) && line.ends_with(&on)),
            "{rendered}"
        );
        assert!(!rendered.contains("added line lost"), "{rendered}");
    }
    if matches!(consumer, Consumer::Replaced) {
        let rendered = text(&output);
        assert!(
            rendered.contains("inherited.txt:2") && rendered.contains("kept two"),
            "{rendered}"
        );
        assert!(
            rendered.contains(prepared.history.inherited.short()),
            "{rendered}"
        );
    }
}

fn assert_recorded_composition<'a>(
    entries: &'a [Entry],
    commit: &CommitId,
    parents: &[String],
) -> &'a Entry {
    let recorded = entries
        .iter()
        .rev()
        .find(|entry| {
            entry.kind.is_event()
                && entry
                    .evidence
                    .first()
                    .is_some_and(|id| id == commit.as_str())
        })
        .expect("actual resulting composition record");
    assert!(
        recorded
            .parents
            .iter()
            .map(|parent| parent.commit.as_str())
            .eq(parents.iter().map(String::as_str)),
        "{recorded:?}"
    );
    recorded
}

/// The record a committed `cut --at` makes of the subject it names
/// (`prepared.args[2]`): the ledger's newest event, which the cut appended,
/// an ordinary event of the release whose first evidence is the subject. It
/// lists the subject's members, M1 and M2, then P2, its carrier (`cut_event`
/// in `src/release_cut.rs`).
fn assert_recorded_subject(prepared: &Prepared, before: &BTreeMap<PathBuf, Vec<u8>>) {
    let history = &prepared.history;
    let entries = ledger_entries(&history.home);
    let recorded = entries
        .iter()
        .rev()
        .find(|entry| entry.kind.is_event())
        .expect("the record's event");
    assert_eq!(
        recorded.evidence.first(),
        prepared.args.get(2),
        "the newest event must record the subject: {recorded:?}"
    );
    assert_eq!(recorded.kind, Kind::Event, "{recorded:?}");
    assert_eq!(recorded.subject.as_deref(), Some(RELEASE), "{recorded:?}");
    assert!(
        recorded
            .parents
            .iter()
            .map(|parent| parent.commit.as_str())
            .eq([
                history.m1.as_str(),
                history.m2.as_str(),
                history.p2.as_str()
            ]),
        "{recorded:?}"
    );
    assert_new_entry_file(history, recorded, before);
}

fn assert_new_entry_file(history: &History, entry: &Entry, before: &BTreeMap<PathBuf, Vec<u8>>) {
    assert!(
        entry_file(history.home.path(), entry)
            .file_name()
            .is_some_and(|name| !before.contains_key(Path::new(name))),
        "the record must append a new ledger file: {entry:?}"
    );
}

fn assert_requested_base(prepared: &Prepared, consumer: Consumer, members: &Value) {
    let member = members
        .as_array()
        .expect("member array")
        .iter()
        .find(|member| member["commit"] == prepared.target.as_str())
        .expect("requested member was actually read");
    let expected = if matches!(consumer, Consumer::Mixed) {
        prepared.history.p1.to_string()
    } else {
        let trunk = commit_at(&prepared.history.lab, "main@upstream");
        lab::git_output(
            prepared.history.lab.work_path(),
            ["merge-base", prepared.target.as_str(), trunk.as_str()],
        )
    };
    assert_eq!(
        member["fork_point"], expected,
        "the requested member must use its actual eligible base"
    );
}

fn line_charges(rendered: &str) -> Vec<&str> {
    rendered
        .lines()
        .filter(|line| line.contains("added line lost") || line.contains("removed line put back"))
        .map(str::trim)
        .collect()
}

/// The member losses an adopt event's text records, as `adopted_text` in
/// `src/release_adopt.rs` writes them: after `added lines absent: `, items
/// `<member> <lost> of <counted> in <file>` joined by `, `, up to the next
/// `;` or the line's end.
fn recorded_losses(body: &str) -> Vec<(&str, usize, usize, &str)> {
    let mut losses = Vec::new();
    for line in body.lines() {
        let Some((_, rest)) = line.split_once("added lines absent: ") else {
            continue;
        };
        let listed = rest.split_once(';').map_or(rest, |(items, _)| items);
        for item in listed.split(", ") {
            let Some(parsed) = recorded_loss(item) else {
                panic!("an unreadable recorded loss {item:?} in {body:?}");
            };
            losses.push(parsed);
        }
    }
    losses
}

/// One `<member> <lost> of <counted> in <file>` item of [`recorded_losses`].
fn recorded_loss(item: &str) -> Option<(&str, usize, usize, &str)> {
    let (member_lost, tail) = item.split_once(" of ")?;
    let (member, lost) = member_lost.rsplit_once(' ')?;
    let (counted, file) = tail.split_once(" in ")?;
    Some((member, lost.parse().ok()?, counted.parse().ok()?, file))
}

fn assert_ineligible_outcome(
    prepared: &Prepared,
    consumer: Consumer,
    rendered: &str,
    (reference, before): (&str, &BTreeMap<PathBuf, Vec<u8>>),
) {
    if matches!(
        consumer,
        Consumer::Unrelated
            | Consumer::Below
            | Consumer::Mixed
            | Consumer::Scoped
            | Consumer::ScopedWithdrawn
            | Consumer::ScopedHorizon
    ) && prepared.expected == 3
    {
        assert_eq!(raw_entries(prepared.history.home.path()), *before);
        assert_eq!(current_identity(&prepared.history, "commit_id"), reference);
    }
    match consumer {
        Consumer::Unrelated | Consumer::Scoped | Consumer::ScopedWithdrawn
            if prepared.args[0] == "include" =>
        {
            let member = &prepared.args[1];
            let expected_reference = format!("{member}: edit reference {RELEASE} at {reference}");
            assert_eq!(
                line_charges(rendered),
                vec!["fix.txt:1: added line lost ‹predecessor retained fix›"],
                "the requested new tip must reach edit_losses: {rendered}"
            );
            assert!(
                rendered.contains(&format!("fix.txt would lose {member}'s lines"))
                    && rendered.contains(&expected_reference),
                "{rendered}"
            );
        }
        Consumer::Below | Consumer::Mixed if prepared.expected == 0 => {
            assert!(line_charges(rendered).is_empty(), "{rendered}");
            let commit = commit_at(&prepared.history.lab, RELEASE);
            assert_ne!(commit.as_str(), reference, "{rendered}");
            let after = raw_entries(prepared.history.home.path());
            assert_eq!(after.len(), before.len() + 1);
            for (path, bytes) in before {
                assert_eq!(after.get(path), Some(bytes), "{path:?}");
            }
            let entries = ledger_entries(&prepared.history.home);
            let (_, parents) = git_facts(&prepared.history.lab, &commit);
            let recorded = assert_recorded_composition(&entries, &commit, &parents);
            assert_eq!(recorded.kind, Kind::Event);
            assert!(recorded.historical.is_none());
            let member = &prepared.args[1];
            assert!(recorded.text.contains(&format!("included {member}")));
            assert_new_entry_file(&prepared.history, recorded, before);
            let added = commit_at(&prepared.history.lab, member);
            for member in [&prepared.target, &prepared.history.m2, &added] {
                assert!(
                    parents.iter().any(|id| id == member.as_str()),
                    "{recorded:?}"
                );
            }
            for (path, content) in [
                ("new.txt", "new member\n"),
                ("advanced.txt", "advanced\n"),
                ("m1.txt", "m1 one\nm1 two\n"),
                ("m2.txt", "m2 one\nm2 two\n"),
                ("fix.txt", "predecessor retained fix\n"),
            ] {
                assert_eq!(
                    lab::file_at_revision(&prepared.history.lab, RELEASE, path),
                    content,
                    "{path}"
                );
            }
        }
        Consumer::Below | Consumer::Mixed | Consumer::Scoped | Consumer::ScopedWithdrawn => {
            let below = matches!(consumer, Consumer::Below | Consumer::Mixed);
            let line = if below {
                "m2.txt:2: added line lost ‹m2 two›"
            } else {
                "fix.txt:1: added line lost ‹predecessor retained fix›"
            };
            let charges = line_charges(rendered);
            assert!(
                !charges.is_empty() && charges.iter().all(|charge| charge.starts_with(line)),
                "the cut must reach its applicable member-line gate: {rendered}"
            );
            let entries = ledger_entries(&prepared.history.home);
            for (name, member) in [(M1, &prepared.history.m1), (M2, &prepared.history.m2)] {
                if below && name == M1 {
                    continue;
                }
                let listing = entries
                    .iter()
                    .rev()
                    .find(|entry| {
                        entry.kind.is_event()
                            && entry.subject.as_deref() == Some(RELEASE)
                            && entry
                                .evidence
                                .iter()
                                .skip(1)
                                .any(|id| id == member.as_str())
                    })
                    .and_then(|entry| entry.evidence.first())
                    .expect("the applicable recorded member listing");
                let listing = knives::ids::short_id(listing);
                let label = format!("{name}@{}", member.short());
                assert!(
                    rendered
                        .lines()
                        .any(|row| row.contains(&label) && row.contains(listing)),
                    "the charge must name its member and listing reference: {rendered}"
                );
            }
        }
        Consumer::ScopedHorizon => {
            let listing = ledger_entries(&prepared.history.home)
                .into_iter()
                .rev()
                .find(|event| event.kind == Kind::Event && event.text.starts_with("cut "))
                .and_then(|event| event.evidence.into_iter().next())
                .expect("the newest applicable ordinary listing write");
            // The subject merges M1 through its carrier, so the gate names the
            // line as lost in the subject itself (`lost_release_lines`).
            let lost = format!(
                "m1.txt:2: added line lost ‹m1 two› (lost in {})",
                knives::ids::short_id(&prepared.args[2])
            );
            assert_eq!(
                line_charges(rendered),
                vec![lost.as_str()],
                "the horizon-scoped gate must read the requested member: {rendered}"
            );
            assert!(
                rendered.contains(prepared.target.short())
                    && rendered.contains(listing.get(..12).expect("full listing reference")),
                "the charge must name the requested member and its listing reference: {rendered}"
            );
            assert!(
                !rendered.contains("base line"),
                "an out-of-horizon pin must not add the restored-trunk charge: {rendered}"
            );
        }
        _ => {}
    }
}
