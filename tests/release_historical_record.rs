//! Historical recording and each member-own-line consumer, through the real CLI.
//! Ambiguous or inactive ledger evidence uses the existing ledger encoder.
//! Commands, not Pins helper results, decide every assertion.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]
#![allow(
    clippy::too_many_lines,
    reason = "real CLI scenarios keep their complete setup and assertions together"
)]

#[path = "common/lab.rs"]
mod lab;

#[path = "common/historical_cases.rs"]
pub mod historical_cases;

#[path = "common/historical_external.rs"]
pub mod historical_external;

#[path = "common/forge_shim.rs"]
mod forge_shim;

use historical_external::{
    ExternalBinaries, focused_mutant_comparisons, legacy_differential, legacy_operation_controls,
    old_client_inventory, status_legacy_comparison,
};

use historical_cases::{
    completed_historical_duplicate, concurrent_historical_duplicate,
    correction_reads_abandoned_ordinary_write, durable_fields_and_current_stamping,
    historical_command_omission_variants, inherited_updates_and_independent_machine,
    missing_evidence_objects, ordinary_adopt_then_cut_retains_history,
    ordinary_event_and_note_writers, ordinary_unknown_parent_refusal, publication_tags,
    remaining_evidence_refusals, report_readers_head, unpinned_carriage_and_release_rebase,
    unread_held_base,
};

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use knives::ids::CommitId;
use knives::ledger::{Entry, Historical, Kind, Ledger};
use lab::{Lab, ReleaseOutput, commit_at, ledger_entries, ledger_path, text};
use tempfile::TempDir;

const RELEASE: &str = "integration";
const M1: &str = "feat/m1";
const M2: &str = "feat/m2";
const INHERITED: &str = "feat/inherited";

struct History {
    lab: Lab,
    home: TempDir,
    w0: CommitId,
    p1: CommitId,
    p2: CommitId,
    m1: CommitId,
    m2: CommitId,
    inherited: CommitId,
    tree: String,
}

trait CaptureCommand {
    fn captured_output(&mut self) -> Result<Output, String>;
}

impl CaptureCommand for Command {
    fn captured_output(&mut self) -> Result<Output, String> {
        lab::historical_capture::output(self)
    }
}

fn run(lab: &Lab, home: &TempDir, args: &[&str]) -> Output {
    lab::release_command(lab, home, ReleaseOutput::Text, args)
        .env("KNIVES_OWNER", "historical-recorder")
        .captured_output()
        .expect("run the selected knives binary")
}

fn ran(output: &Output) {
    assert_eq!(output.status.code(), Some(0), "{}", text(output));
}

fn on(lab: &Lab, name: &str, parents: &[&str], files: &[(&str, &str)]) -> CommitId {
    let mut args = vec!["new"];
    for parent in parents {
        args.extend(["-r", *parent]);
    }
    args.extend(["-m", name]);
    lab::jj_in(lab.work_path(), &args);
    for (file, content) in files {
        std::fs::write(lab.work_path().join(file), content).expect("write fixture file");
    }
    lab.jj_work(["bookmark", "set", name, "-r", "@", "--allow-backwards"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, name)
}

fn compose(lab: &Lab, parents: &[&str], files: &[(&str, &str)]) -> CommitId {
    on(lab, RELEASE, parents, files)
}

fn publish(lab: &Lab) {
    lab.push_branch(RELEASE);
    lab.fetch_work();
}

fn publication(lab: &Lab, home: &TempDir, commit: &CommitId) {
    let output = lab::knives_command(
        lab.work_path(),
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "notch",
            RELEASE,
            "-m",
            "record: published fixture",
            "--evidence",
            commit.as_str(),
            "--repo",
            "demo",
        ],
    )
    .env("KNIVES_OWNER", "fixture-publication")
    .captured_output()
    .expect("record the publication note");
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
}

fn git_tree(lab: &Lab, commit: &CommitId) -> String {
    let remote = lab.temp_origin();
    let revision = format!("{commit}^{{tree}}");
    lab::git_output(
        lab.temp_path(),
        [
            "--git-dir",
            remote.to_str().expect("remote path"),
            "rev-parse",
            &revision,
        ],
    )
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "named, independent synthetic fixture dimensions"
)]
#[derive(Clone, Copy)]
struct FixtureShape<'a> {
    non_first_parent: bool,
    member_merges_trunk: bool,
    member_changes_fix: bool,
    restore_trunk: bool,
    trunk_files: &'a [(&'a str, &'a str)],
    inherited_files: &'a [(&'a str, &'a str)],
    m1_files: &'a [(&'a str, &'a str)],
    m2_files: &'a [(&'a str, &'a str)],
    p2_files: &'a [(&'a str, &'a str)],
    p2_note: bool,
    ordinary_carrier: bool,
}

impl Default for FixtureShape<'_> {
    fn default() -> Self {
        Self {
            non_first_parent: false,
            member_merges_trunk: false,
            member_changes_fix: false,
            restore_trunk: false,
            trunk_files: &[],
            inherited_files: &[],
            m1_files: &[],
            m2_files: &[],
            p2_files: &[],
            p2_note: true,
            ordinary_carrier: false,
        }
    }
}

/// All write destinations are local bare repositories before the first CLI write.
fn fixture(non_first_parent: bool) -> History {
    fixture_with_member_fix(non_first_parent, false)
}

fn fixture_with_member_fix(non_first_parent: bool, member_changes_fix: bool) -> History {
    fixture_profile(FixtureShape {
        non_first_parent,
        member_changes_fix,
        ..FixtureShape::default()
    })
}

fn fixture_profile(shape: FixtureShape<'_>) -> History {
    let lab = if !shape.trunk_files.is_empty() {
        lab::trunk_with(shape.trunk_files)
    } else if shape.restore_trunk {
        lab::trunk_with(&[("sensitive.txt", "base line\n")])
    } else {
        // A real Git ancestor below the ordinary member base is needed by P5.
        lab::trunk_with(&[("fixture-base.txt", "shared trunk base\n")])
    };
    // Forge identity is stable across machines. Git still reaches only the
    // local bare upstream through the lab's existing insteadOf rewrite.
    lab.upstream_at_forge_url(lab::UPSTREAM);
    let forge = lab.temp_path().join("historical-forge");
    std::fs::create_dir(&forge).expect("create the local forge shim");
    forge_shim::install_snapshot_gh(&forge, "[]", &[]);
    lab.branch(INHERITED, "inherited.txt", "kept one\nkept two\n");
    for (path, content) in shape.inherited_files {
        lab::extend_branch(&lab, INHERITED, path, content);
    }
    let inherited = commit_at(&lab, INHERITED);
    let home = lab::fixed_home(&lab, RELEASE);
    let registry = home.path().join("repos.toml");
    let config = std::fs::read_to_string(&registry).expect("read fixture config");
    std::fs::write(
        registry,
        config
            .replace(&lab.upstream.display().to_string(), lab::UPSTREAM)
            .replace(
                "https://forge.invalid/acme/work.git",
                lab.temp_origin().to_str().expect("origin path"),
            ),
    )
    .expect("use only local destinations");
    ran(&run(&lab, &home, &["cut"]));
    let w0 = commit_at(&lab, RELEASE);
    publish(&lab);
    let mut predecessor_files = vec![("fix.txt", "predecessor retained fix\n")];
    if shape.restore_trunk {
        predecessor_files.push(("sensitive.txt", "predecessor line\n"));
    }
    let p1 = compose(&lab, &[w0.as_str()], &predecessor_files);
    publish(&lab);
    publication(&lab, &home, &p1);
    ran(&run(&lab, &home, &["cut", "--at", p1.as_str()]));
    let mut first_files = vec![("m1.txt", "m1 one\nm1 two\n")];
    if shape.restore_trunk {
        first_files.push(("sensitive.txt", "base line\n"));
    }
    first_files.extend_from_slice(shape.m1_files);
    let m1 = if shape.non_first_parent {
        let side = on(
            &lab,
            "feat/side",
            &["main@origin"],
            &[("side.txt", "side\n")],
        );
        on(&lab, M1, &[side.as_str(), p1.as_str()], &first_files)
    } else if shape.member_merges_trunk {
        // A real merge with no unique side line beyond the trunk. The
        // one-member topology row must not also be a stacked-history row.
        on(&lab, M1, &[p1.as_str(), "main@origin"], &first_files)
    } else {
        on(&lab, M1, &[p1.as_str()], &first_files)
    };
    let mut files = vec![("m2.txt", "m2 one\nm2 two\n")];
    if shape.member_changes_fix {
        files.push(("fix.txt", "member updated fix\n"));
    }
    files.extend_from_slice(shape.m2_files);
    let m2 = on(&lab, M2, &[p1.as_str()], &files);
    let parents = if shape.ordinary_carrier {
        vec![p1.as_str(), m1.as_str(), m2.as_str(), inherited.as_str()]
    } else {
        vec![m1.as_str(), m2.as_str()]
    };
    let p2 = compose(&lab, &parents, shape.p2_files);
    publish(&lab);
    if shape.p2_note {
        publication(&lab, &home, &p2);
    }
    let tree = git_tree(&lab, &p2);
    History {
        lab,
        home,
        w0,
        p1,
        p2,
        m1,
        m2,
        inherited,
        tree,
    }
}

impl History {
    fn args(&self) -> Vec<&str> {
        vec![
            "cut",
            "--at",
            self.p2.as_str(),
            "--predecessor",
            self.p1.as_str(),
            "--member",
            self.m1.as_str(),
            "--member",
            self.m2.as_str(),
            "--tree",
            &self.tree,
        ]
    }

    fn record(&self) -> Entry {
        let before = ledger_entries(&self.home).len();
        let result = run(&self.lab, &self.home, &self.args());
        ran(&result);
        assert_eq!(
            ledger_entries(&self.home).len(),
            before + 1,
            "{}",
            text(&result)
        );
        self.event()
    }

    /// [`Self::record`] where a member's own commit changed a line of P1's
    /// fix by hand that P2 lacks: each of `lost` names a file of the fix,
    /// the fix's line there that P2 lacks, and the member whose commit
    /// changed it. The record without a reason refuses, naming each line
    /// and member, and writes nothing. Run again with `--allow-loss` and a
    /// reason that names each member, it records P2, each line lost and
    /// charged to its member.
    fn record_losing_fix_lines(&self, lost: &[(&str, &str, &str)]) -> Entry {
        let refused = self.untouched(&self.args());
        let out = text(&refused);
        for (file, line, member) in lost {
            assert!(
                out.contains(&format!("{file}:1: added line lost ‹{line}›")),
                "{out}"
            );
            assert!(out.contains(&format!("    {member}@")), "{out}");
        }
        let members: Vec<&str> = lost.iter().map(|(_, _, member)| *member).collect();
        let reason = format!("{} change P1's fix by hand on purpose", members.join(", "));
        let mut args = self.args();
        args.extend(["--allow-loss", reason.as_str()]);
        let before = ledger_entries(&self.home).len();
        let result = run(&self.lab, &self.home, &args);
        ran(&result);
        assert_eq!(
            ledger_entries(&self.home).len(),
            before + 1,
            "{}",
            text(&result)
        );
        let event = self.event();
        for (file, _, member) in lost {
            assert!(
                event.text.contains(&format!("; lost: {file}:1")),
                "{event:?}"
            );
            assert!(event.text.contains(&format!("({member}@")), "{event:?}");
        }
        assert!(
            event.text.contains(&format!("; why lost: {reason}")),
            "{event:?}"
        );
        event
    }

    fn event(&self) -> Entry {
        ledger_entries(&self.home)
            .into_iter()
            .rev()
            .find(|entry| {
                entry.kind.is_event()
                    && entry
                        .evidence
                        .first()
                        .is_some_and(|id| id == self.p2.as_str())
            })
            .expect("P2 record")
    }

    fn untouched(&self, command: &[&str]) -> Output {
        let entries = ledger_entries(&self.home);
        let bookmark = commit_at(&self.lab, RELEASE);
        let output = run(&self.lab, &self.home, command);
        assert_eq!(
            output.status.code(),
            Some(3),
            "{command:?}: {}",
            text(&output)
        );
        assert_eq!(ledger_entries(&self.home), entries, "{}", text(&output));
        assert_eq!(commit_at(&self.lab, RELEASE), bookmark, "{}", text(&output));
        output
    }

    fn audit(&self, member: &CommitId) -> (i32, serde_json::Value) {
        let output = lab::release_command(
            &self.lab,
            &self.home,
            ReleaseOutput::Json,
            &["members", RELEASE, "--verify"],
        )
        .captured_output()
        .expect("run JSON audit");
        assert_ne!(output.status.code(), Some(3), "{}", text(&output));
        let report: serde_json::Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{error}: {}", text(&output)));
        let reading = report["audit"]["members"]
            .as_array()
            .expect("audit members")
            .iter()
            .find(|reading| reading["commit"] == member.as_str())
            .unwrap_or_else(|| panic!("no reading of {member}: {report}"));
        (output.status.code().expect("exit code"), reading.clone())
    }

    fn assert_base(&self, member: &CommitId, expected: &CommitId) {
        let (_, reading) = self.audit(member);
        assert_eq!(reading["fork_point"], expected.as_str(), "{reading}");
    }
}

fn replace_event(home: &TempDir, original: &Entry, changed: &Entry) {
    let ledger = Ledger::at(ledger_path(home.path()));
    let path = ledger
        .entry_reads()
        .expect("read entry files")
        .into_iter()
        .find_map(|(path, entry)| (entry.expect("entry") == *original).then_some(path))
        .expect("original event");
    std::fs::remove_file(path).expect("remove fixture event");
    ledger.append(changed).expect("encode fixture event");
}

/// Only intentionally ambiguous/inactive read cases need an encoded fixture.
/// The recorded commit, real parents and tree are still actual Git objects.
fn extra_event(
    (history, original): (&History, &Entry),
    (commit, predecessor): (&CommitId, &CommitId),
    members: &[&CommitId],
    stamp: &str,
) -> Entry {
    let opened = knives::jj::Repo::open(history.lab.work_path()).expect("open fixture");
    let actual = opened
        .parent_commits(commit.as_str())
        .expect("real Git parents");
    let supplied: Vec<_> = members.iter().map(|member| (*member).clone()).collect();
    assert_eq!(actual, supplied, "fixture record must keep true parents");
    let mut event = original.clone();
    event.ts = stamp.to_owned();
    event.evidence = std::iter::once(commit.to_string())
        .chain(members.iter().map(ToString::to_string))
        .collect();
    event.parents = members
        .iter()
        .map(|member| knives::ledger::RecordedParent {
            commit: member.to_string(),
            branches: Vec::new(),
        })
        .collect();
    event.historical = Some(Historical {
        predecessor: predecessor.to_string(),
        tree: opened
            .resolved_tree(commit)
            .expect("read real tree")
            .expect("resolved tree"),
    });
    event.text = format!(
        "cut integration as {} (change {}) with {} parent(s): fixture history",
        commit.short(),
        opened
            .change_id_of(commit.as_str())
            .expect("change id")
            .short(),
        members.len()
    );
    Ledger::at(ledger_path(history.home.path()))
        .append(&event)
        .expect("append fixture event");
    event
}

fn reverse_stamps(home: &TempDir, first: &Entry, second: &Entry) {
    let mut a = first.clone();
    let mut b = second.clone();
    std::mem::swap(&mut a.ts, &mut b.ts);
    replace_event(home, first, &a);
    replace_event(home, second, &b);
}

fn historical_records_real_parents_tree_predecessor_and_inherited_members() {
    let history = fixture(false);
    history.untouched(&["cut", "--at", history.p2.as_str()]);
    let event = history.record();
    assert_eq!(event.kind, Kind::Historical);
    assert_eq!(
        event.historical,
        Some(Historical {
            predecessor: history.p1.to_string(),
            tree: history.tree.clone(),
        })
    );
    assert_eq!(
        event
            .parents
            .iter()
            .map(|p| p.commit.as_str())
            .collect::<Vec<_>>(),
        [history.m1.as_str(), history.m2.as_str()]
    );
    assert!(
        event
            .parents
            .iter()
            .all(|p| { !p.branches.iter().any(|name| name.contains("carrier")) })
    );
    assert!(
        event.evidence.contains(&history.inherited.to_string()),
        "{event:?}"
    );
    assert!(
        !event
            .parents
            .iter()
            .any(|p| p.commit == history.p1.as_str())
    );
    assert_eq!(git_tree(&history.lab, &history.p2), history.tree);
    assert_eq!(commit_at(&history.lab, RELEASE), history.p2);
    history.assert_base(&history.m1, &history.p1);
    history.assert_base(&history.m2, &history.p1);
    history.untouched(&history.args());
    let events = lab::knives(
        &history.lab,
        &history.home,
        &["--json", "notch", RELEASE, "--events", "--repo", "demo"],
    );
    ran(&events);
    let events: serde_json::Value = serde_json::from_slice(&events.stdout).expect("JSON events");
    assert!(
        events["entries"]
            .as_array()
            .expect("event entries")
            .iter()
            .any(|entry| entry["kind"] == "historical"
                && entry["historical"]["predecessor"] == history.p1.as_str()),
        "{events}"
    );
}

fn historical_member_argument_order_does_not_change_the_real_parent_order() {
    let history = fixture(false);
    let mut args = history.args();
    args.swap(6, 8);
    ran(&run(&history.lab, &history.home, &args));
    assert_eq!(
        history
            .event()
            .parents
            .iter()
            .map(|p| p.commit.clone())
            .collect::<Vec<_>>(),
        [history.m1.to_string(), history.m2.to_string()]
    );
}

fn historical_pending_first_record_uses_non_first_parent_predecessor() {
    let history = fixture(true);
    assert_ne!(
        lab::release_parents(&history.lab, M1).first(),
        Some(&history.p1)
    );
    let event = history.record();
    assert_eq!(event.parents.len(), 2);
    history.assert_base(&history.m1, &history.p1);
    history.assert_base(&history.m2, &history.p1);
    lab::extend_branch(&history.lab, M1, "m1.txt", "m1 one\nm1 two\nm1 advanced\n");
    ran(&run(&history.lab, &history.home, &["advance", M1]));
    let parents = lab::release_parents(&history.lab, RELEASE);
    assert!(
        parents.contains(&history.inherited),
        "inherited member lost: {parents:?}"
    );
    assert_eq!(
        lab::file_at_revision(&history.lab, RELEASE, "fix.txt"),
        "predecessor retained fix\n"
    );
}

fn historical_evidence_is_one_fixed_branch_at_object() {
    let history = fixture(false);
    let mut inputs = Vec::new();
    for bits in 1..7 {
        let mut args = vec!["cut", "--at", history.p2.as_str()];
        if bits & 1 != 0 {
            args.extend(["--predecessor", history.p1.as_str()]);
        }
        if bits & 2 != 0 {
            args.extend([
                "--member",
                history.m1.as_str(),
                "--member",
                history.m2.as_str(),
            ]);
        }
        if bits & 4 != 0 {
            args.extend(["--tree", history.tree.as_str()]);
        }
        inputs.push(args);
    }
    let mut without_at = history.args();
    without_at.drain(1..3);
    inputs.push(without_at);
    for args in inputs {
        let before = ledger_entries(&history.home);
        let bookmarks = lab::visible_commits_and_bookmarks(history.lab.work_path());
        let output = run(&history.lab, &history.home, &args);
        assert_eq!(output.status.code(), Some(2), "{}", text(&output));
        assert_eq!(ledger_entries(&history.home), before);
        assert_eq!(
            lab::visible_commits_and_bookmarks(history.lab.work_path()),
            bookmarks
        );
    }
    let registry = history.home.path().join("repos.toml");
    let config = std::fs::read_to_string(&registry).expect("config");
    std::fs::write(
        registry,
        config.replace("release_branch = \"integration\"\n", ""),
    )
    .expect("select dated scheme");
    let mut args = history.args();
    args.insert(1, "release/2026-12-08");
    let before = ledger_entries(&history.home);
    let bookmarks = lab::visible_commits_and_bookmarks(history.lab.work_path());
    let output = run(&history.lab, &history.home, &args);
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert_eq!(ledger_entries(&history.home), before);
    assert_eq!(
        lab::visible_commits_and_bookmarks(history.lab.work_path()),
        bookmarks
    );
}

fn historical_wrong_predecessor_members_parents_tree_and_publication_refuse() {
    let history = fixture(false);
    publication(&history.lab, &history.home, &history.w0);
    for (position, value) in [
        (4, history.w0.as_str()),
        (6, history.p1.as_str()),
        (8, history.m1.as_str()),
        (10, "0000000000000000000000000000000000000000"),
        (4, "1111111111111111111111111111111111111111"),
    ] {
        let mut wrong = history.args();
        wrong[position] = value;
        history.untouched(&wrong);
    }
    let entries = ledger_entries(&history.home);
    let note = entries
        .iter()
        .find(|entry| entry.kind == Kind::Note && entry.evidence.contains(&history.p1.to_string()))
        .expect("P1 publication");
    let mut unpublished = note.clone();
    unpublished.text = "not publication evidence".to_owned();
    replace_event(&history.home, note, &unpublished);
    history.untouched(&history.args());
    replace_event(&history.home, &unpublished, note);
    let lookalike = compose(
        &history.lab,
        &[history.m1.as_str(), history.m2.as_str()],
        &[("lookalike.txt", "not a release\n")],
    );
    publish(&history.lab);
    let tree = git_tree(&history.lab, &lookalike);
    let mut wrong = history.args();
    wrong[2] = lookalike.as_str();
    wrong[10] = &tree;
    history.untouched(&wrong);
}

fn historical_a_parent_recorded_as_another_release_is_not_a_member() {
    let history = fixture(false);
    let mut event = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| entry.text.starts_with("cut "))
        .expect("initial cut");
    event.subject = Some("other-release".to_owned());
    event.evidence = vec![history.m1.to_string(), history.p1.to_string()];
    event.parents = vec![knives::ledger::RecordedParent {
        commit: history.p1.to_string(),
        branches: Vec::new(),
    }];
    event.text = format!(
        "cut other-release as {} with 1 parent(s): fixture",
        history.m1.short()
    );
    Ledger::at(ledger_path(history.home.path()))
        .append(&event)
        .expect("encode other release's write");
    history.untouched(&history.args());
}

/// E11: a clone that does not hold an active write of this name newer than
/// P1 cannot read whether a member's history holds it, so the record is
/// refused, naming that write and its fetch, before anything is written.
/// P2, recorded and then left by every ref of the publish remote, is that
/// write; the members of the next record are beside it, so the clone holds
/// everything else the record reads.
fn historical_an_unheld_newer_write_refuses_naming_its_fetch() {
    let history = fixture(false);
    history.record();
    let beside = on(
        &history.lab,
        "feat/beside",
        &[history.p1.as_str()],
        &[("beside.txt", "beside\n")],
    );
    let subject = compose(&history.lab, &[beside.as_str(), history.m2.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &subject);
    let tree = git_tree(&history.lab, &subject);
    lab::unpublish(&history.lab, &history.p2);
    let clone = lab::own_store_clone(&history.lab, "historical-without-newer-write");
    assert!(
        knives::jj::Repo::open(&clone)
            .expect("open the clone")
            .resolve_commit(history.p2.as_str())
            .is_err(),
        "fixture: the clone must not hold P2"
    );
    let entries = ledger_entries(&history.home);
    let bookmarks = lab::visible_commits_and_bookmarks(&clone);
    let refs = retention_refs(&history.lab);
    let output = lab::release_command(
        &history.lab,
        &history.home,
        ReleaseOutput::Text,
        &[
            "cut",
            "--at",
            subject.as_str(),
            "--predecessor",
            history.p1.as_str(),
            "--member",
            beside.as_str(),
            "--member",
            history.m2.as_str(),
            "--tree",
            &tree,
        ],
    )
    .current_dir(&clone)
    .env("KNIVES_OWNER", "historical-recorder")
    .captured_output()
    .expect("run the Historical command in the clone");
    let message = text(&output);
    assert_eq!(output.status.code(), Some(3), "{message}");
    assert!(
        message.contains(&format!(
            "does not hold {RELEASE}'s active recorded cut {}",
            history.p2
        )),
        "the refusal must name P2 as a write this clone does not hold: {message}"
    );
    assert!(
        message.contains("fetch the ledger's objects with `knives sync`, then run"),
        "the refusal must name the fetch and the rerun: {message}"
    );
    assert_eq!(ledger_entries(&history.home), entries, "{message}");
    assert_eq!(
        lab::visible_commits_and_bookmarks(&clone),
        bookmarks,
        "{message}"
    );
    assert_eq!(commit_at(&history.lab, RELEASE), subject, "{message}");
    assert_eq!(retention_refs(&history.lab), refs, "{message}");
}

/// E11's other side: a write of this name that no clone holds, recorded
/// before P1, is older than P1 in the branch's write order. Every member
/// holds P1, so each member's newest applicable write is P1 or a write
/// newer than it, and nothing reads that older write: the record does not
/// ask for it, and records P2. The write is an edit another machine
/// recorded and never published, as an older knives recorded an edit
/// without pushing its ref; P1's own cut is recorded after it.
fn historical_an_unheld_older_write_is_not_asked_for() {
    let history = fixture(false);
    let entries = ledger_entries(&history.home);
    let p1_cut = entries
        .iter()
        .find(|entry| {
            knives::release_model::recorded_write(entry, RELEASE)
                .is_some_and(|write| write.commit == history.p1)
        })
        .expect("P1's cut");
    let recorded_at: jiff::Timestamp = p1_cut.ts.parse().expect("P1's cut timestamp");
    // No clone of the fixture holds this commit, as none holds the live
    // ledger's unpublished edit 7458772a.
    let absent = CommitId::new("7458772a99848dc38ab5821ff7b550c4cf58b2ae");
    let edit = Entry {
        ts: jiff::Timestamp::from_nanosecond(recorded_at.as_nanosecond() - 1)
            .expect("one nanosecond before P1's cut")
            .to_string(),
        owner: "another-machine".to_owned(),
        email: None,
        subject: Some(RELEASE.to_owned()),
        kind: Kind::Event,
        historical: None,
        inherited_predecessor: None,
        disposition: None,
        statement: None,
        text: format!(
            "edited {RELEASE} as {} (change ozpvkyxxrvuu) with 1 parent(s): advanced \
             {INHERITED}; parents: {INHERITED}@{}",
            absent.short(),
            history.inherited.short()
        ),
        evidence: vec![absent.to_string(), history.inherited.to_string()],
        anchor: None,
        anchor_ref: None,
        pr: None,
        parents: vec![knives::ledger::RecordedParent {
            commit: history.inherited.to_string(),
            branches: vec![INHERITED.to_owned()],
        }],
        fix_files: Vec::new(),
        decided_files: Vec::new(),
        resolution_files: Vec::new(),
        loss_references: Vec::new(),
        claim_change: None,
        claim_change_why: None,
        previous_owner: None,
        previous_kind: None,
        previous_started: None,
        previous_last_seen: None,
        previous_why: None,
    };
    Ledger::at(ledger_path(history.home.path()))
        .append(&edit)
        .expect("encode another machine's unpublished edit");
    assert!(
        knives::jj::Repo::open(history.lab.work_path())
            .expect("open the fixture")
            .resolve_commit(absent.as_str())
            .is_err(),
        "fixture: the clone must not hold the older edit"
    );
    let event = history.record();
    assert_eq!(event.kind, Kind::Historical);
    assert_eq!(
        event.historical,
        Some(Historical {
            predecessor: history.p1.to_string(),
            tree: history.tree.clone(),
        })
    );
}

/// An older write this clone does not hold is passed over only where it
/// holds no fix by hand: an adopt's fix that nothing here can read is
/// unknown, never held. An adopt recorded before P1, which no clone holds,
/// whose fix is `old-fix.txt` and `kept-fix.txt`, refuses the record,
/// naming the adopt and each file of its fix not named by `--allow-drop`,
/// and nothing is written. A later cut's event text that holds a clause
/// going without that fix (as a free-text `--allow-loss` reason can) is no
/// evidence: the record still refuses. `--allow-drop <adopt>:<file>` for
/// `old-fix.txt` alone leaves `kept-fix.txt` outstanding; for both files,
/// or `--allow-drop <adopt>` for the whole fix, the record goes ahead,
/// stating the loss. Where the adopt's event names its files only in its
/// text (no `fix_files`), the list is ambiguous: `--allow-drop
/// <adopt>:<file>` names none of it, and only `--allow-drop <adopt>` does.
fn historical_an_unheld_older_adopt_with_a_fix_refuses_unless_a_later_cut_accounts_for_it() {
    for case in [
        "none",
        "text",
        "one",
        "both",
        "whole",
        "text-list-one",
        "text-list-whole",
        // A legacy adopt whose one resolved file is named `; why: file`: its
        // text's list reads no path at all, and the fix still counts.
        "text-list-empty",
        "text-list-empty-whole",
    ] {
        let history = fixture(false);
        let entries = ledger_entries(&history.home);
        let p1_cut = entries
            .iter()
            .find(|entry| {
                knives::release_model::recorded_write(entry, RELEASE)
                    .is_some_and(|write| write.commit == history.p1)
            })
            .expect("P1's cut")
            .clone();
        let recorded_at: jiff::Timestamp = p1_cut.ts.parse().expect("P1's cut timestamp");
        let absent = CommitId::new("5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a");
        let mut adopt = p1_cut.clone();
        adopt.ts = jiff::Timestamp::from_nanosecond(recorded_at.as_nanosecond() - 1)
            .expect("one nanosecond before P1's cut")
            .to_string();
        adopt.kind = Kind::Event;
        adopt.historical = None;
        adopt.evidence = vec![absent.to_string(), history.inherited.to_string()];
        adopt.parents = vec![knives::ledger::RecordedParent {
            commit: history.inherited.to_string(),
            branches: vec![INHERITED.to_owned()],
        }];
        adopt.text = if case.starts_with("text-list-empty") {
            format!(
                "edited {RELEASE} as {} (change qqqqqqqqqqqq) with 1 parent(s): adopted: \
                 replaces the recorded cut {}; measured against the recorded cut {}; resolved \
                 by hand: ; why: file",
                absent.short(),
                history.w0.short(),
                history.w0.short()
            )
        } else {
            format!(
                "edited {RELEASE} as {} (change qqqqqqqqqqqq) with 1 parent(s): adopted: \
                 replaces the recorded cut {}; measured against the recorded cut {}; changed \
                 beyond the baseline's conflicts: old-fix.txt, kept-fix.txt (why: protected old \
                 hand fix)",
                absent.short(),
                history.w0.short(),
                history.w0.short()
            )
        };
        // P1's cut lists its own fix; a text-only adopt lists none.
        adopt.fix_files = if case.starts_with("text-list") {
            Vec::new()
        } else {
            ["old-fix.txt", "kept-fix.txt"]
                .into_iter()
                .map(|path| knives::ledger::FixFile {
                    path: path.to_owned(),
                    change: knives::ledger::FixChange::Beyond,
                })
                .collect()
        };
        Ledger::at(ledger_path(history.home.path()))
            .append(&adopt)
            .expect("encode another machine's adopt");
        if case == "text" {
            let mut later = p1_cut.clone();
            later.text = format!(
                "{}; why lost: ok; without the fix by hand of {RELEASE}'s adopt {}, in 2 \
                 file(s): old-fix.txt, kept-fix.txt",
                p1_cut.text,
                absent.short()
            );
            replace_event(&history.home, &p1_cut, &later);
        }
        let old = format!("{}:old-fix.txt", absent.short());
        let kept = format!("{}:kept-fix.txt", absent.short());
        let mut args = history.args();
        match case {
            "one" | "text-list-one" => args.extend(["--allow-drop", old.as_str()]),
            "both" => args.extend(["--allow-drop", old.as_str(), "--allow-drop", kept.as_str()]),
            "whole" | "text-list-whole" | "text-list-empty-whole" => {
                args.extend(["--allow-drop", absent.short()]);
            }
            _ => {}
        }
        if matches!(
            case,
            "both" | "whole" | "text-list-whole" | "text-list-empty-whole"
        ) {
            let before = ledger_entries(&history.home).len();
            let output = run(&history.lab, &history.home, &args);
            ran(&output);
            let message = text(&output);
            let entries = ledger_entries(&history.home);
            assert_eq!(entries.len(), before + 1, "{message}");
            // A listed fix names its files; a text-only one names none, since
            // its text cannot tell its files apart.
            let stated = format!(
                "without the fix by hand of {RELEASE}'s adopt {}{}, which this repository does \
                 not hold",
                absent.short(),
                if case.starts_with("text-list") {
                    ", every file of it"
                } else {
                    ", in 2 file(s): old-fix.txt, kept-fix.txt"
                }
            );
            assert!(
                message.contains(&format!("recorded {stated}")),
                "{case}: {message}"
            );
            let event = entries.last().expect("the record");
            assert_eq!(event.kind, Kind::Historical, "{case}");
            assert!(
                event.text.contains(&format!("; {stated}")),
                "{case}: {}",
                event.text
            );
            continue;
        }
        let output = history.untouched(&args);
        let message = text(&output);
        let named = match case {
            "one" => format!(
                "{RELEASE}'s adopt {} holds a fix by hand in kept-fix.txt",
                absent.short()
            ),
            "text-list-one" | "text-list-empty" => format!(
                "{RELEASE}'s adopt {} holds a fix by hand whose files its event names only in \
                 its text, so only `--allow-drop {}` names it",
                absent.short(),
                absent.short()
            ),
            _ => format!(
                "{RELEASE}'s adopt {} holds a fix by hand in old-fix.txt, kept-fix.txt",
                absent.short()
            ),
        };
        assert!(message.contains(&named), "{case}: {message}");
    }
}

/// The review of #231's reproduction: an adopt recorded before W0 holds the
/// fix `old-fix.txt` that P1 keeps, and M1 replaces it, so P2 loses it.
/// Where this clone holds the adopt, the gate refuses the loss; where it
/// does not, nothing here can read the fix, and the record refuses all the
/// same, never reading the fix as held.
fn historical_an_older_fix_lost_refuses_whether_or_not_its_adopt_is_held(held: bool) {
    let history = fixture_profile(FixtureShape {
        trunk_files: &[("old-fix.txt", "protected old hand fix\n")],
        m1_files: &[("old-fix.txt", "replacement by member\n")],
        ..FixtureShape::default()
    });
    let root = trunk_parent(&history.lab);
    let older_cut = on(&history.lab, "review/older-cut", &[root.as_str()], &[]);
    let old_adopt = if held {
        on(
            &history.lab,
            "review/older-adopt",
            &[root.as_str()],
            &[("old-fix.txt", "protected old hand fix\n")],
        )
    } else {
        CommitId::new("6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b")
    };
    let entries = ledger_entries(&history.home);
    let w0_event = entries
        .iter()
        .find(|event| {
            knives::release_model::recorded_write(event, RELEASE)
                .is_some_and(|write| write.commit == history.w0)
        })
        .expect("W0 event");
    let at: jiff::Timestamp = w0_event.ts.parse().expect("W0 time");
    let mut old = w0_event.clone();
    old.ts = jiff::Timestamp::from_nanosecond(at.as_nanosecond() - 2)
        .expect("earlier time")
        .to_string();
    old.evidence = vec![older_cut.to_string(), root.to_string()];
    old.parents = vec![knives::ledger::RecordedParent {
        commit: root.to_string(),
        branches: Vec::new(),
    }];
    old.fix_files.clear();
    old.text = format!("cut {RELEASE} as {} with 1 parent(s)", older_cut.short());
    let ledger = Ledger::at(ledger_path(history.home.path()));
    ledger.append(&old).expect("older cut record");
    let mut adopt = old.clone();
    adopt.ts = jiff::Timestamp::from_nanosecond(at.as_nanosecond() - 1)
        .expect("earlier time")
        .to_string();
    adopt.evidence[0] = old_adopt.to_string();
    adopt.text = format!(
        "edited {RELEASE} as {} with 1 parent(s): adopted: replaces the recorded cut {}; \
         measured against the recorded cut {}; changed beyond the baseline's conflicts: \
         old-fix.txt",
        old_adopt.short(),
        older_cut.short(),
        older_cut.short()
    );
    adopt.fix_files = vec![knives::ledger::FixFile {
        path: "old-fix.txt".to_owned(),
        change: knives::ledger::FixChange::Beyond,
    }];
    ledger.append(&adopt).expect("older adopt record");
    let opened = knives::jj::Repo::open(history.lab.work_path()).expect("repo");
    assert_eq!(opened.resolve_commit(old_adopt.as_str()).is_ok(), held);
    history.untouched(&history.args());
}

/// A member built below the predecessor on W0 that also merges a trunk
/// commit newer than W0's: the record's own audit reads it from W0, where it
/// meets P1's history, but every later reader reads it from its ordinary
/// trunk base, the newer trunk commit, as W0 is below it. The record refuses
/// rather than record a reading no later reader repeats, naming both bases.
fn historical_a_member_below_read_from_another_base_than_later_readers_refuses() {
    let history = fixture(false);
    history
        .lab
        .upstream_trunk_file("newer-trunk.txt", "newer trunk\n");
    let both = on(
        &history.lab,
        "feat/w0-and-trunk",
        &[history.w0.as_str(), "main@upstream"],
        &[("both.txt", "both one\nboth two\n")],
    );
    let subject = compose(&history.lab, &[history.m1.as_str(), both.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &subject);
    let tree = git_tree(&history.lab, &subject);
    let output = history.untouched(&[
        "cut",
        "--at",
        subject.as_str(),
        "--predecessor",
        history.p1.as_str(),
        "--member",
        history.m1.as_str(),
        "--member",
        both.as_str(),
        "--tree",
        &tree,
    ]);
    let message = text(&output);
    assert!(
        message.contains(&format!(
            "member {both} is built below predecessor {}, and every later reader reads it from",
            history.p1
        )),
        "{message}"
    );
}

/// A member built below the predecessor on a trunk commit newer than any P1
/// holds is read from that commit, its ordinary base, by the record and by
/// every later reader, never from the older commit where its history meets
/// P1's: the trunk commits between are no change of its own.
fn historical_a_member_below_on_a_newer_trunk_reads_from_its_trunk_base() {
    let history = fixture(false);
    history
        .lab
        .upstream_trunk_file("newer-trunk.txt", "newer trunk\n");
    let newer = on(
        &history.lab,
        "feat/on-newer-trunk",
        &["main@upstream"],
        &[("on-newer.txt", "on newer one\non newer two\n")],
    );
    let trunk_base = CommitId::new(lab::git_output(
        history.lab.work_path(),
        ["rev-parse", &format!("{newer}^")],
    ));
    let subject = compose(&history.lab, &[history.m1.as_str(), newer.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &subject);
    let tree = git_tree(&history.lab, &subject);
    let output = run(
        &history.lab,
        &history.home,
        &[
            "cut",
            "--at",
            subject.as_str(),
            "--predecessor",
            history.p1.as_str(),
            "--member",
            history.m1.as_str(),
            "--member",
            newer.as_str(),
            "--tree",
            &tree,
        ],
    );
    let message = text(&output);
    assert_ne!(output.status.code(), Some(3), "{message}");
    assert!(
        message.contains("recorded published composition"),
        "{message}"
    );
    assert!(
        message.contains(&format!(
            "feat/on-newer-trunk@{}: own change read from its own base {trunk_base}, below \
             Historical predecessor {}",
            newer.short(),
            history.p1
        )),
        "{message}"
    );
    history.assert_base(&newer, &trunk_base);
}

/// The real members of a published composition need not all be built on
/// P1. M1 holds P1, so the record inherits P1 through it; `feat/below` is
/// built on W0, a recorded write that P1 holds, and `feat/fresh` on the
/// trunk. Neither holds a write that P1 does not hold, so P1 is still the
/// newest write the composition inherits. The record reads M1 from P1 and
/// each other member from its own base, and a later reader does the same.
fn historical_members_built_below_the_predecessor_read_from_their_own_bases() {
    let history = fixture(false);
    let below = on(
        &history.lab,
        "feat/below",
        &[history.w0.as_str()],
        &[("below.txt", "below one\nbelow two\n")],
    );
    let fresh = on(
        &history.lab,
        "feat/fresh",
        &["main@origin"],
        &[("fresh.txt", "fresh one\nfresh two\n")],
    );
    let subject = compose(
        &history.lab,
        &[history.m1.as_str(), below.as_str(), fresh.as_str()],
        &[],
    );
    publish(&history.lab);
    publication(&history.lab, &history.home, &subject);
    let tree = git_tree(&history.lab, &subject);
    let before = ledger_entries(&history.home).len();
    let output = run(
        &history.lab,
        &history.home,
        &[
            "cut",
            "--at",
            subject.as_str(),
            "--predecessor",
            history.p1.as_str(),
            "--member",
            history.m1.as_str(),
            "--member",
            below.as_str(),
            "--member",
            fresh.as_str(),
            "--tree",
            &tree,
        ],
    );
    ran(&output);
    let message = text(&output);
    let entries = ledger_entries(&history.home);
    assert_eq!(entries.len(), before + 1, "{message}");
    let event = entries.last().expect("the record");
    assert_eq!(event.evidence.first(), Some(&subject.to_string()));
    assert_eq!(event.kind, Kind::Historical);
    assert_eq!(
        event.historical,
        Some(Historical {
            predecessor: history.p1.to_string(),
            tree,
        })
    );
    let parents: Vec<_> = event
        .parents
        .iter()
        .map(|parent| parent.commit.as_str())
        .collect();
    assert_eq!(
        parents,
        [history.m1.as_str(), below.as_str(), fresh.as_str()],
        "{message}"
    );
    assert!(
        message.contains(&format!(
            "{M1}@{}: own change read from Historical predecessor {}",
            history.m1.short(),
            history.p1
        )),
        "{message}"
    );
    // `feat/below` is read from W0, the newest recorded write in its
    // history, and `feat/fresh` from the trunk commit it is built on: by
    // the record and by every later reader alike.
    let fresh_base = CommitId::new(lab::git_output(
        history.lab.work_path(),
        ["rev-parse", &format!("{fresh}^")],
    ));
    for (label, member, base) in [
        ("feat/below", &below, &history.w0),
        ("feat/fresh", &fresh, &fresh_base),
    ] {
        assert!(
            message.contains(&format!(
                "{label}@{}: own change read from its own base {base}, below Historical \
                 predecessor {}",
                member.short(),
                history.p1
            )),
            "{message}"
        );
    }
    history.assert_base(&history.m1, &history.p1);
    history.assert_base(&below, &history.w0);
    history.assert_base(&fresh, &fresh_base);
    for member in [&below, &fresh] {
        let (_, reading) = history.audit(member);
        assert_eq!(reading["reading"], "carried", "{reading}");
    }
}

/// A member built below the predecessor on a commit of its history that no
/// event records is read from that commit, by the record and by every later
/// reader: `feat/on-inherited` is built on the tip of `feat/inherited`, a
/// commit of P1's history below W0, which holds no recorded write, so no
/// recorded write in its history can stand for its base.
fn historical_a_member_below_on_an_unrecorded_commit_reads_from_it() {
    let history = fixture(false);
    let on_inherited = on(
        &history.lab,
        "feat/on-inherited",
        &[history.inherited.as_str()],
        &[("on-inherited.txt", "on inherited one\non inherited two\n")],
    );
    let subject = compose(
        &history.lab,
        &[history.m1.as_str(), on_inherited.as_str()],
        &[],
    );
    publish(&history.lab);
    publication(&history.lab, &history.home, &subject);
    let tree = git_tree(&history.lab, &subject);
    let output = run(
        &history.lab,
        &history.home,
        &[
            "cut",
            "--at",
            subject.as_str(),
            "--predecessor",
            history.p1.as_str(),
            "--member",
            history.m1.as_str(),
            "--member",
            on_inherited.as_str(),
            "--tree",
            &tree,
        ],
    );
    ran(&output);
    let message = text(&output);
    assert!(
        message.contains(&format!(
            "feat/on-inherited@{}: own change read from its own base {}, below Historical \
             predecessor {}",
            on_inherited.short(),
            history.inherited,
            history.p1
        )),
        "{message}"
    );
    history.assert_base(&history.m1, &history.p1);
    history.assert_base(&on_inherited, &history.inherited);
}

/// A member built below the predecessor that the trunk already holds is a
/// base to every later reader, never a member: `members --verify` leaves a
/// trunk-reachable parent out of its audit. So the record refuses such a
/// member, naming it, and writes nothing, rather than record a member no
/// later reader reads.
fn historical_a_member_below_that_the_trunk_holds_refuses() {
    let history = fixture(false);
    history
        .lab
        .upstream_trunk_file("landed.txt", "landed one\nlanded two\n");
    let landed = CommitId::new(lab::git_output(
        history.lab.work_path(),
        ["rev-parse", "upstream/main"],
    ));
    let subject = compose(&history.lab, &[history.m1.as_str(), landed.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &subject);
    let tree = git_tree(&history.lab, &subject);
    let output = history.untouched(&[
        "cut",
        "--at",
        subject.as_str(),
        "--predecessor",
        history.p1.as_str(),
        "--member",
        history.m1.as_str(),
        "--member",
        landed.as_str(),
        "--tree",
        &tree,
    ]);
    let message = text(&output);
    assert!(
        message.contains(&format!(
            "member {landed} is built below predecessor {} and the trunk already holds it",
            history.p1
        )),
        "{message}"
    );
}

/// A member built below the predecessor whose history meets the
/// predecessor's at no one commit has no base every reader can agree on:
/// `feat/crossed` merges M1 and M2, as P2 does, without P2, so the two
/// histories meet at both. The record refuses it, naming the member, and
/// writes nothing.
fn historical_a_member_below_meeting_the_predecessor_at_two_commits_refuses() {
    let history = fixture(false);
    history.record();
    let stacked = on(
        &history.lab,
        "feat/m3",
        &[history.p2.as_str()],
        &[("m3.txt", "m3 one\nm3 two\n")],
    );
    let crossed = on(
        &history.lab,
        "feat/crossed",
        &[history.m1.as_str(), history.m2.as_str()],
        &[("crossed.txt", "crossed one\ncrossed two\n")],
    );
    let subject = compose(&history.lab, &[stacked.as_str(), crossed.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &subject);
    let tree = git_tree(&history.lab, &subject);
    let output = history.untouched(&[
        "cut",
        "--at",
        subject.as_str(),
        "--predecessor",
        history.p2.as_str(),
        "--member",
        stacked.as_str(),
        "--member",
        crossed.as_str(),
        "--tree",
        &tree,
    ]);
    let message = text(&output);
    assert!(
        message.contains(&format!(
            "member {crossed} is built below predecessor {}, and their histories meet at no \
             one commit",
            history.p2
        )),
        "{message}"
    );
}

/// A member that does not hold P1 still may not hold a recorded write that
/// P1 does not hold: the composition would inherit that write beside P1.
/// Such a write newer than P1 in the branch's write order, one older than
/// P1 in that order, and one older than W0, a write the member also holds
/// and P1 holds, each refuses the record, naming the write: the member's
/// newest write, W0 in the last case, does not stand for every write it
/// holds, since the order puts writes neither of which holds the other in
/// the order the ledger recorded them.
fn historical_a_member_below_the_predecessor_on_a_write_it_lacks_refuses() {
    /// Record `side` as an edit of the release written one nanosecond
    /// before the record of `before`, as another machine's edit is.
    fn side_edit_before(history: &History, side: &CommitId, parent: &CommitId, before: &CommitId) {
        let entries = ledger_entries(&history.home);
        let record = entries
            .iter()
            .find(|entry| {
                knives::release_model::recorded_write(entry, RELEASE)
                    .is_some_and(|write| write.commit == *before)
            })
            .expect("the later write's record");
        let recorded_at: jiff::Timestamp = record.ts.parse().expect("its timestamp");
        let mut edit = record.clone();
        edit.ts = jiff::Timestamp::from_nanosecond(recorded_at.as_nanosecond() - 1)
            .expect("one nanosecond before it")
            .to_string();
        edit.kind = Kind::Event;
        edit.historical = None;
        edit.evidence = vec![side.to_string(), parent.to_string()];
        edit.parents = vec![knives::ledger::RecordedParent {
            commit: parent.to_string(),
            branches: Vec::new(),
        }];
        edit.text = format!(
            "edited {RELEASE} as {} (change zzzzzzzzzzzz) with 1 parent(s): fixture side edit",
            side.short()
        );
        Ledger::at(ledger_path(history.home.path()))
            .append(&edit)
            .expect("encode a side edit");
    }

    for case in ["newer", "older", "hidden"] {
        let history = fixture(false);
        let (side, on_side) = if case == "hidden" {
            let side = compose(
                &history.lab,
                &["main@origin"],
                &[("side.txt", "a side release\n")],
            );
            side_edit_before(&history, &side, &history.inherited, &history.w0);
            let on_side = on(
                &history.lab,
                "feat/on-side",
                &[side.as_str(), history.w0.as_str()],
                &[("on-side.txt", "on the side\n")],
            );
            (side, on_side)
        } else {
            let side = compose(
                &history.lab,
                &[history.w0.as_str()],
                &[
                    ("fix.txt", "predecessor retained fix\n"),
                    ("side.txt", "a side release\n"),
                ],
            );
            if case == "newer" {
                publish(&history.lab);
                publication(&history.lab, &history.home, &side);
                ran(&run(
                    &history.lab,
                    &history.home,
                    &["cut", "--at", side.as_str()],
                ));
            } else {
                side_edit_before(&history, &side, &history.w0, &history.p1);
            }
            let on_side = on(
                &history.lab,
                "feat/on-side",
                &[side.as_str()],
                &[("on-side.txt", "on the side\n")],
            );
            (side, on_side)
        };
        let subject = compose(&history.lab, &[history.m1.as_str(), on_side.as_str()], &[]);
        publish(&history.lab);
        publication(&history.lab, &history.home, &subject);
        let tree = git_tree(&history.lab, &subject);
        let output = history.untouched(&[
            "cut",
            "--at",
            subject.as_str(),
            "--predecessor",
            history.p1.as_str(),
            "--member",
            history.m1.as_str(),
            "--member",
            on_side.as_str(),
            "--tree",
            &tree,
        ]);
        let message = text(&output);
        assert!(
            message.contains(&format!(
                "member {on_side} does not hold predecessor {} and holds {RELEASE}'s \
                 recorded write {side}, which that predecessor does not hold",
                history.p1
            )),
            "{case}: {message}"
        );
    }
}

/// E6 with the newer write given short: a ledger may give a write by a
/// short id, and the record reads one this repository holds by the full id
/// it resolves to. P2, recorded and then stored short, is newer than P1 in
/// the history of a member of the next record, which is refused naming P2
/// in full.
fn historical_a_short_newer_write_is_read_by_its_full_id() {
    let history = fixture(false);
    let recorded = history.record();
    let after = on(
        &history.lab,
        "feat/after",
        &[history.p2.as_str()],
        &[("after.txt", "after\n")],
    );
    let beside = on(
        &history.lab,
        "feat/beside",
        &[history.p1.as_str()],
        &[("beside.txt", "beside\n")],
    );
    let subject = compose(&history.lab, &[after.as_str(), beside.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &subject);
    let tree = git_tree(&history.lab, &subject);
    let mut short = recorded.clone();
    short.evidence[0] = history.p2.short().to_owned();
    replace_event(&history.home, &recorded, &short);
    let output = history.untouched(&[
        "cut",
        "--at",
        subject.as_str(),
        "--predecessor",
        history.p1.as_str(),
        "--member",
        after.as_str(),
        "--member",
        beside.as_str(),
        "--tree",
        &tree,
    ]);
    let message = text(&output);
    assert!(
        message.contains(&format!(
            "{} is not the newest applicable recorded write in member {after}'s history ({})",
            history.p1, history.p2
        )),
        "{message}"
    );
    assert!(
        !message.contains(&format!("does not hold {RELEASE}'s active recorded")),
        "a held write given short must be read, not refused as missing: {message}"
    );
}

fn historical_failed_retention_publication_appends_no_event() {
    let history = fixture(false);
    let mut invalid = history.args();
    invalid[10] = "0000000000000000000000000000000000000000";
    let before = lab::visible_commits_and_bookmarks(history.lab.work_path());
    let operations = lab::operation_ids(history.lab.work_path());
    let refs = retention_refs(&history.lab);
    let local_refs = lab::git_output(
        history.lab.work_path(),
        [
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/knives/",
        ],
    );
    let refused = history.untouched(&invalid);
    assert!(
        text(&refused).contains("tree"),
        "the first pass must reject the explicit tree evidence: {}",
        text(&refused)
    );
    assert_eq!(lab::operation_ids(history.lab.work_path()), operations);
    assert_eq!(
        lab::visible_commits_and_bookmarks(history.lab.work_path()),
        before
    );
    assert_eq!(
        retention_refs(&history.lab),
        refs,
        "invalid explicit evidence must refuse before preparation/publication"
    );
    assert_eq!(
        lab::git_output(
            history.lab.work_path(),
            [
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/knives/",
            ],
        ),
        local_refs,
        "the first pass must not prepare a local recording root"
    );
    let hook = lab::refuse_knives_refs(&history.lab.temp_origin(), "");
    history.untouched(&history.args());
    std::fs::remove_file(hook).expect("remove fixture hook");
    history.record();
}

fn historical_changed_evidence_between_passes_keeps_only_the_retention_ref() {
    let history = fixture(false);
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
    let before = ledger_entries(&history.home);
    let note = before
        .iter()
        .find(|entry| entry.kind == Kind::Note && entry.evidence.contains(&history.p2.to_string()))
        .expect("P2 publication note");
    let mut changed = note.clone();
    changed.text = "publication evidence withdrawn in the fixture".to_owned();
    replace_event(&history.home, note, &changed);
    let after_change = ledger_entries(&history.home);
    let output = holding.release(child);
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert_eq!(ledger_entries(&history.home), after_change);
    assert_eq!(commit_at(&history.lab, RELEASE), history.p2);
    let remote = history.lab.temp_origin();
    let reference = format!("refs/knives/cuts/{}", history.p2);
    assert_eq!(
        lab::git_output(
            history.lab.temp_path(),
            [
                "--git-dir",
                remote.to_str().expect("origin"),
                "rev-parse",
                &reference
            ],
        ),
        history.p2.as_str()
    );
}

fn historical_clone_retains_members_fixes_and_new_member_obligations() {
    for (file, content, expected) in [
        ("inherited.txt", "kept one\n", "kept two"),
        ("fix.txt", "reverted fix\n", "fix.txt"),
        ("m1.txt", "m1 one\n", "m1 two"),
        ("m2.txt", "m2 one\n", "m2 two"),
    ] {
        let history = fixture(false);
        history.record();
        let clone = lab::own_store_clone(&history.lab, "independent");
        ran(&lab::knives_sync(&history.lab, &history.home, &clone));
        lab::extend_branch(&history.lab, M1, "advanced.txt", "advanced member\n");
        ran(&run(&history.lab, &history.home, &["advance", M1]));
        let update = commit_at(&history.lab, RELEASE);
        assert!(lab::release_parents(&history.lab, RELEASE).contains(&history.inherited));
        history
            .lab
            .branch("feat/omission", "omission.txt", "omission control\n");
        let omitted = compose(
            &history.lab,
            &[update.as_str(), history.p2.as_str(), "feat/omission"],
            &[(file, content)],
        );
        publish(&history.lab);
        publication(&history.lab, &history.home, &omitted);
        let output = history.untouched(&["cut"]);
        assert!(text(&output).contains(expected), "{}", text(&output));
        ran(&lab::knives_sync(&history.lab, &history.home, &clone));
        let before = ledger_entries(&history.home);
        let output =
            lab::release_command(&history.lab, &history.home, ReleaseOutput::Text, &["cut"])
                .current_dir(&clone)
                .captured_output()
                .expect("cut in independent clone");
        assert_eq!(output.status.code(), Some(3), "{}", text(&output));
        assert!(text(&output).contains(expected), "{}", text(&output));
        assert_eq!(ledger_entries(&history.home), before);
    }
}

fn historical_off_predecessor_rewrite_matches_the_legacy_audit_exactly() {
    historical_external::ineligible_control_head("P1", false);
}

fn historical_on_predecessor_rewrite_advance_and_old_tip_keep_the_pin() {
    let history = fixture(false);
    history.record();
    history.lab.jj_work([
        "describe",
        M1,
        "-m",
        "same change rewritten",
        "--ignore-immutable",
    ]);
    let rewritten = commit_at(&history.lab, M1);
    compose(
        &history.lab,
        &[rewritten.as_str(), history.m2.as_str()],
        &[],
    );
    history.assert_base(&rewritten, &history.p1);
    lab::extend_branch(&history.lab, M1, "advanced.txt", "advanced\n");
    let advanced = commit_at(&history.lab, M1);
    compose(&history.lab, &[advanced.as_str(), history.m2.as_str()], &[]);
    history.assert_base(&advanced, &history.p1);
    compose(
        &history.lab,
        &[history.m1.as_str(), history.m2.as_str()],
        &[],
    );
    history.assert_base(&history.m1, &history.p1);
}

fn historical_unassociated_descendant_and_no_historical_match_legacy_readings() {
    historical_external::ineligible_control_head("P3", true);
}

fn trunk_parent(lab: &Lab) -> CommitId {
    lab::release_parents(lab, "main@upstream")
        .into_iter()
        .next()
        .expect("the trunk fixture has an actual parent below b")
}

fn historical_equal_predecessors_and_below_base_exact_do_not_hide_eligible_succession() {
    let history = fixture(false);
    let first = history.record();
    lab::extend_branch(&history.lab, M1, "advanced.txt", "advanced\n");
    let advanced = commit_at(&history.lab, M1);
    let record = compose(&history.lab, &[advanced.as_str(), history.m2.as_str()], &[]);
    let base = commit_at(&history.lab, "main@upstream");
    let root = trunk_parent(&history.lab);
    assert_eq!(
        historical_cases::git_facts(&history.lab, &base).1,
        vec![root.to_string()]
    );
    for (ancestor, descendant) in [
        (&root, &base),
        (&base, &history.p1),
        (&history.p1, &advanced),
    ] {
        assert_ne!(ancestor, descendant);
        assert_eq!(
            lab::git_output(
                history.lab.work_path(),
                ["merge-base", ancestor.as_str(), descendant.as_str()],
            ),
            ancestor.as_str()
        );
    }
    let below = extra_event(
        (&history, &first),
        (&record, &root),
        &[&advanced, &history.m2],
        "2099-01-01T00:00:00Z",
    );
    history.assert_base(&advanced, &history.p1);
    let mut equal = below.clone();
    equal.historical.as_mut().expect("historical").predecessor = history.p1.to_string();
    replace_event(&history.home, &below, &equal);
    history.assert_base(&advanced, &history.p1);
    reverse_stamps(&history.home, &first, &equal);
    history.assert_base(&advanced, &history.p1);
}

fn historical_unique_highest_and_incomparable_predecessors_ignore_ledger_order() {
    for comparable in [true, false] {
        let history = fixture(false);
        let first = history.record();
        let q1 = on(
            &history.lab,
            "feat/q1",
            &[history.p1.as_str()],
            &[("q1.txt", "q1\n")],
        );
        let q2_base = if comparable { &q1 } else { &history.p1 };
        let q2 = on(
            &history.lab,
            "feat/q2",
            &[q2_base.as_str()],
            &[("q2.txt", "q2\n")],
        );
        let parents = if comparable {
            vec![q2.as_str()]
        } else {
            vec![q1.as_str(), q2.as_str()]
        };
        let member = on(
            &history.lab,
            "feat/join",
            &parents,
            &[("join.txt", "join\n")],
        );
        let a = compose(
            &history.lab,
            &[member.as_str(), history.m2.as_str()],
            &[("record.txt", "a\n")],
        );
        let record_a = extra_event(
            (&history, &first),
            (&a, &q1),
            &[&member, &history.m2],
            "2099-01-01T00:00:00Z",
        );
        let b = compose(
            &history.lab,
            &[member.as_str(), history.m2.as_str()],
            &[("record.txt", "b\n")],
        );
        let record_b = extra_event(
            (&history, &first),
            (&b, &q2),
            &[&member, &history.m2],
            "2099-01-02T00:00:00Z",
        );
        for reverse in [false, true] {
            if reverse {
                reverse_stamps(&history.home, &record_a, &record_b);
            }
            if comparable {
                history.assert_base(&member, &q2);
            } else {
                let output = run(
                    &history.lab,
                    &history.home,
                    &["members", RELEASE, "--verify"],
                );
                assert_eq!(output.status.code(), Some(3), "{}", text(&output));
                assert!(text(&output).contains(q1.as_str()), "{}", text(&output));
                assert!(text(&output).contains(q2.as_str()), "{}", text(&output));
            }
        }
    }
}

fn historical_withdrawn_and_other_subject_records_cannot_pin() {
    for withdrawn in [false, true] {
        let history = fixture(false);
        let first = history.record();
        let q = on(
            &history.lab,
            "feat/q",
            &[history.p1.as_str()],
            &[("q.txt", "q\n")],
        );
        let member = on(
            &history.lab,
            "feat/later",
            &[q.as_str(), history.m1.as_str()],
            &[("later.txt", "later\n")],
        );
        let target = compose(&history.lab, &[member.as_str(), history.m2.as_str()], &[]);
        let extra = extra_event(
            (&history, &first),
            (&target, &q),
            &[&member, &history.m2],
            "2099-01-01T00:00:00Z",
        );
        let ledger = Ledger::at(ledger_path(history.home.path()));
        if withdrawn {
            let mut withdrawal = first;
            withdrawal.kind = Kind::Event;
            withdrawal.historical = None;
            withdrawal.ts = "2099-01-02T00:00:00Z".to_owned();
            withdrawal.evidence = vec![target.to_string(), history.p2.to_string()];
            withdrawal.parents.clear();
            withdrawal.text = knives::release_model::withdrawal_text(
                RELEASE,
                (knives::release_model::RecordedWriteKind::Cut, &target),
                ("origin", &history.p2),
            );
            ledger
                .append(&withdrawal)
                .expect("withdraw fixture history");
        } else {
            let mut other = extra.clone();
            other.subject = Some("other-series".to_owned());
            other.text = other.text.replace("integration", "other-series");
            replace_event(&history.home, &extra, &other);
        }
        history.assert_base(&member, &history.p1);
    }
}

fn historical_off_predecessor_rewrites_still_hold_kept_members_and_hand_fixes() {
    for (file, content, charge) in [
        ("inherited.txt", "kept one\n", "kept two"),
        ("fix.txt", "reverted\n", "fix.txt"),
    ] {
        let history = fixture(false);
        history.record();
        history.lab.jj_work([
            "rebase",
            "-r",
            M1,
            "-d",
            "main@origin",
            "--ignore-immutable",
        ]);
        let rewritten = commit_at(&history.lab, M1);
        history
            .lab
            .branch("feat/control", "control.txt", "control\n");
        let subject = compose(
            &history.lab,
            &[
                history.p2.as_str(),
                rewritten.as_str(),
                history.m2.as_str(),
                "feat/control",
            ],
            &[(file, content)],
        );
        publish(&history.lab);
        publication(&history.lab, &history.home, &subject);
        let output = history.untouched(&["cut"]);
        assert!(text(&output).contains(charge), "{}", text(&output));
    }
}

fn historical_a_new_line_loss_is_not_hidden_by_an_already_accounted_loss() {
    let history = fixture(false);
    history.record();
    lab::extend_branch(
        &history.lab,
        INHERITED,
        "kept-update.txt",
        "recorded K update\n",
    );
    ran(&run(&history.lab, &history.home, &["advance", INHERITED]));
    lab::edit_by_hand(&history.lab, RELEASE, &[("m1.txt", "m1 one\n")]);
    let reviewed = run(
        &history.lab,
        &history.home,
        &[
            "adopt",
            RELEASE,
            "--why",
            "fixture review accounts for m1 two",
        ],
    );
    assert_eq!(reviewed.status.code(), Some(1), "{}", text(&reviewed));
    let accounted = commit_at(&history.lab, RELEASE);
    assert_eq!(
        lab::file_at_revision(&history.lab, accounted.as_str(), "m1.txt"),
        "m1 one\n"
    );
    lab::extend_branch(&history.lab, M1, "advanced.txt", "advanced\n");
    ran(&run(&history.lab, &history.home, &["advance", M1]));
    let updated = commit_at(&history.lab, RELEASE);
    history
        .lab
        .branch("feat/next", "next.txt", "next composition\n");
    let repeat = compose(
        &history.lab,
        &[updated.as_str(), history.p2.as_str(), "feat/next"],
        &[("m1.txt", "m1 one\n")],
    );
    publish(&history.lab);
    publication(&history.lab, &history.home, &repeat);
    ran(&run(
        &history.lab,
        &history.home,
        &["cut", "--at", repeat.as_str()],
    ));
    assert_eq!(
        lab::file_at_revision(&history.lab, history.m1.as_str(), "m1.txt"),
        "m1 one\nm1 two\n"
    );
    assert_eq!(
        lab::file_at_revision(&history.lab, repeat.as_str(), "m1.txt"),
        "m1 one\n"
    );
    let listing = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| {
            entry.kind == Kind::Event
                && entry.text.starts_with("cut ")
                && entry
                    .evidence
                    .first()
                    .is_some_and(|write| write == repeat.as_str())
        })
        .expect("the successful repeat is the actual listing cut");
    assert!(
        listing
            .evidence
            .iter()
            .any(|member| member == history.m1.as_str()),
        "{listing:?}"
    );
    // A published one-parent descendant takes the plain-recording route.
    // A merge with feat/next again is an unadopted hand composition instead.
    let newly_lost = compose(&history.lab, &[repeat.as_str()], &[("m1.txt", "")]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &newly_lost);
    assert_eq!(
        lab::git_output(
            history.lab.work_path(),
            ["show", "-s", "--format=%P", newly_lost.as_str()],
        ),
        repeat.as_str()
    );
    assert_eq!(
        lab::file_at_revision(&history.lab, newly_lost.as_str(), "m1.txt"),
        ""
    );
    let refs = retention_refs(&history.lab);
    let output = history.untouched(&["cut", "--at", newly_lost.as_str()]);
    assert_eq!(retention_refs(&history.lab), refs);
    let out = text(&output);
    assert!(out.contains("m1 one") && out.contains("m1.txt:1"), "{out}");
    assert!(
        out.contains(history.m1.short()),
        "the actual member identity must be named: {out}"
    );
    assert!(
        out.contains(repeat.short()),
        "actual newest listing reference missing: {out}"
    );
    assert!(
        !out.contains("added line lost ‹m1 two›"),
        "the already-accounted line was charged twice: {out}"
    );
}

fn historical_out_of_horizon_records_cannot_hide_a_member_line() {
    let history = fixture(false);
    let first = history.record();
    let q = on(
        &history.lab,
        "feat/q",
        &[history.p1.as_str()],
        &[("q.txt", "q\n")],
    );
    let member = on(
        &history.lab,
        "feat/join",
        &[q.as_str(), history.m1.as_str()],
        &[("join.txt", "join\n")],
    );
    let listing = compose(&history.lab, &[member.as_str(), history.m2.as_str()], &[]);
    let listing_event = extra_event(
        (&history, &first),
        (&listing, &history.p1),
        &[&member, &history.m2],
        "2099-01-01T00:00:00Z",
    );
    let target = compose(
        &history.lab,
        &[listing.as_str(), member.as_str()],
        &[("q.txt", "")],
    );
    publish(&history.lab);
    publication(&history.lab, &history.home, &target);
    let future = compose(
        &history.lab,
        &[target.as_str(), member.as_str(), history.m2.as_str()],
        &[],
    );
    publish(&history.lab);
    extra_event(
        (&history, &listing_event),
        (&future, &q),
        &[&target, &member, &history.m2],
        "2099-01-02T00:00:00Z",
    );
    let output = history.untouched(&["cut", "--at", target.as_str()]);
    assert!(
        text(&output).contains("q.txt"),
        "out-of-horizon pin hid the loss: {}",
        text(&output)
    );
    assert!(text(&output).contains(listing.short()), "{}", text(&output));
}

fn historical_unread_listing_reference_is_distinct_from_a_new_line_loss() {
    historical_unread_listing_reference(false);
}

#[test]
fn unread_listing_with_a_lost_line_does_not_repeat_a_given_loss_reason() {
    lab::historical_capture::case("L6-listing-loss", || {
        historical_unread_listing_reference(true);
    });
}

fn historical_unread_listing_reference(with_extra_loss: bool) {
    use knives::commands::release::{
        MemberReference, PublishedNotes, member_reference, publish_remote_holds,
    };
    use knives::release_model::{
        CompositionBaseline, order_writes_by_history, recorded_write_events,
    };

    let history = fixture(false);
    history.record();
    lab::extend_branch(
        &history.lab,
        INHERITED,
        "inherited.txt",
        "kept one\nkept two\nkept three\n",
    );
    ran(&run(&history.lab, &history.home, &["advance", INHERITED]));
    // An advance keeps the old M1 tip as a loss reference, so its write is
    // that tip's newest listing reference. The later include lists only the
    // new tip: the clone below lacks the reference but holds the newest write.
    lab::extend_branch(&history.lab, M1, "advance-one.txt", "one\n");
    ran(&run(&history.lab, &history.home, &["advance", M1]));
    let listing = commit_at(&history.lab, RELEASE);
    let keeps_old_tip = |write: &CommitId| {
        ledger_entries(&history.home).iter().any(|entry| {
            entry.kind == Kind::Event
                && entry
                    .evidence
                    .first()
                    .is_some_and(|recorded| recorded == write.as_str())
                && entry
                    .loss_references
                    .iter()
                    .any(|tip| tip == history.m1.as_str())
        })
    };
    assert!(
        keeps_old_tip(&listing),
        "the advance must keep the old M1 tip as a loss reference"
    );
    history
        .lab
        .branch("feat/after-advance", "after.txt", "after\n");
    ran(&run(
        &history.lab,
        &history.home,
        &["include", "feat/after-advance"],
    ));
    let newest = commit_at(&history.lab, RELEASE);
    assert!(
        !keeps_old_tip(&newest),
        "the include must not keep the old M1 tip as a loss reference"
    );
    history
        .lab
        .branch("feat/control", "control.txt", "control\n");
    let control = commit_at(&history.lab, "feat/control");
    let mut parent_ids = knives::jj::Repo::open(history.lab.work_path())
        .expect("open the newest recorded write's repository")
        .parent_commits(newest.as_str())
        .expect("the newest recorded write's actual Git parents");
    for parent in [&history.p2, &control] {
        if !parent_ids.contains(parent) {
            parent_ids.push(parent.clone());
        }
    }
    assert!(
        !parent_ids.contains(&newest),
        "the unrecorded subject must not parent the newest recorded write"
    );
    // Keep P visible through an ordinary non-release bookmark. A retention
    // import alone would conceal this newest write as NeverVisible.
    history.lab.jj_work([
        "bookmark",
        "create",
        "held-newest-control",
        "-r",
        newest.as_str(),
    ]);
    history.lab.push_branch("held-newest-control");
    // Recompose from P's parents, not P: publishing a descendant of P would
    // qualify the absent listing through the exact release's publish ref.
    let parents: Vec<_> = parent_ids.iter().map(CommitId::as_str).collect();
    let edits = if with_extra_loss {
        vec![("m1.txt", "m1 one\n"), ("m2.txt", "m2 one\n")]
    } else {
        vec![("m1.txt", "m1 one\n")]
    };
    let subject = compose(&history.lab, &parents, &edits);
    publish(&history.lab);
    publication(&history.lab, &history.home, &subject);
    lab::unpublish(&history.lab, &listing);
    let clone = lab::own_store_clone(&history.lab, "missing-listing");
    ran(&lab::knives_sync(&history.lab, &history.home, &clone));
    let opened = knives::jj::Repo::open(&clone).expect("open independent clone");
    assert_eq!(
        opened
            .resolve_commit(&format!("{RELEASE}@origin"))
            .expect("the exact release's published subject"),
        subject
    );
    assert_eq!(
        opened
            .parent_commits(subject.as_str())
            .expect("the unrecorded subject's actual Git parents"),
        parent_ids
    );
    assert_eq!(
        lab::file_at_revision(&history.lab, subject.as_str(), "m1.txt"),
        "m1 one\n"
    );
    assert_eq!(
        opened
            .held_commit(listing.as_str())
            .expect("missing listing presence, not a read failure"),
        None
    );
    assert!(
        opened.resolve_commit(listing.as_str()).is_err(),
        "fixture unexpectedly holds the missing reference"
    );
    assert!(
        opened.resolve_commit(history.m1.as_str()).is_ok(),
        "the member must remain readable; only its newest listing is missing"
    );
    for commit in [&history.m1, &newest] {
        assert_eq!(
            opened
                .held_commit(commit.as_str())
                .expect("held member and newest recorded write"),
            Some(commit.clone())
        );
    }
    assert_eq!(
        opened
            .resolve_commit("held-newest-control@origin")
            .expect("the ordinary bookmark keeps the newest write"),
        newest
    );
    assert_eq!(
        opened
            .local_abandonment(&newest)
            .expect("the newest recorded write's local visibility"),
        knives::jj::LocalAbandonment::Visible
    );
    let mut active = ledger_entries(&history.home);
    let entry = history.lab.repo_entry_with_release_branch(RELEASE);
    order_writes_by_history(&opened, &entry.release_scheme(), &mut active)
        .expect("the fixed release's native active write order");
    assert!(
        recorded_write_events(&active, RELEASE).all(|(_, write)| write.commit != subject),
        "publishing S must not create a recorded write"
    );
    let notes = PublishedNotes::read(&active, RELEASE);
    assert!(
        notes.note_publishes(&subject),
        "the unrecorded subject keeps its ordinary publication note"
    );
    let baseline = CompositionBaseline::read(&active, &entry, None);
    assert_eq!(
        baseline
            .newest_write
            .as_ref()
            .expect("the newest active recorded write")
            .commit,
        newest
    );
    assert_eq!(
        baseline
            .listing_write(&history.m1)
            .expect("the old M1 tip's newest listing")
            .commit,
        listing
    );
    let listing_at = baseline
        .writes
        .iter()
        .position(|write| write.commit == listing)
        .expect("the missing listing remains active");
    assert!(
        baseline
            .writes
            .iter()
            .take(listing_at)
            .any(|write| write.name == RELEASE && write.commit == newest),
        "P must actually be a later active same-name write than W"
    );
    for write in baseline
        .writes
        .iter()
        .take(listing_at)
        .filter(|write| write.name == RELEASE)
    {
        assert!(
            !publish_remote_holds(&opened, &write.commit, Some(&subject))
                .expect("read each later write's exact-release publication"),
            "the published subject must not hold later recorded write {write:?}"
        );
        assert_eq!(
            opened
                .tags_on(&write.commit)
                .expect("read each later write's tags"),
            [] as [String; 0],
            "a tag must not publish later recorded write {write:?}"
        );
        assert!(
            !notes.note_publishes(&write.commit),
            "no R publication note may publish later recorded write {write:?}"
        );
    }
    let reference =
        member_reference(&opened, &baseline, &history.m1).expect("resolve M1's shared reference");
    assert!(
        matches!(&reference, MemberReference::Absent(write) if write.commit == listing),
        "M1 must stay unread against W, not absent-newest, superseded or stood in: {reference:?}"
    );
    let before = ledger_entries(&history.home);
    let bookmarks = lab::visible_commits_and_bookmarks(&clone);
    let ledger_bytes = || {
        let mut files: Vec<_> = Ledger::at(ledger_path(history.home.path()))
            .entry_reads()
            .expect("read ledger paths")
            .into_iter()
            .map(|(path, entry)| {
                entry.expect("read ledger entry");
                let bytes = std::fs::read(&path).expect("read encoded ledger bytes");
                (path, bytes)
            })
            .collect();
        files.sort_by(|left, right| left.0.cmp(&right.0));
        files
    };
    let bytes_before = ledger_bytes();
    let unchanged = || {
        assert_eq!(
            ledger_entries(&history.home),
            before,
            "refusal changed entries"
        );
        assert_eq!(ledger_bytes(), bytes_before, "refusal changed ledger bytes");
        assert_eq!(
            lab::visible_commits_and_bookmarks(&clone),
            bookmarks,
            "refusal changed visible commits or named refs"
        );
    };
    let output = lab::release_command(&history.lab, &history.home, ReleaseOutput::Text, &["cut"])
        .current_dir(&clone)
        .captured_output()
        .expect("cut with unread listing");
    let out = text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    unchanged();
    assert!(
        out.contains(history.m1.short()) && out.contains(listing.short()),
        "{out}"
    );
    assert!(
        out.contains("does not hold") && out.contains("fetch"),
        "{out}"
    );
    assert!(
        out.lines().any(|line| {
            line.contains(history.m1.short())
                && line.contains(listing.short())
                && line.contains("does not hold")
        }),
        "the unread member and its missing listing must be one cause: {out}"
    );
    if with_extra_loss {
        assert!(
            out.contains("m2 two"),
            "fixture must also lose a readable line: {out}"
        );
        assert!(out.contains("re-run with --allow-loss"), "{out}");
        let with_reason = lab::release_command(
            &history.lab,
            &history.home,
            ReleaseOutput::Text,
            &["cut", "--allow-loss", "the m2 edit is intended"],
        )
        .current_dir(&clone)
        .captured_output()
        .expect("cut with unread listing and a loss reason");
        let with_reason_text = text(&with_reason);
        assert_eq!(with_reason.status.code(), Some(3), "{with_reason_text}");
        unchanged();
        assert!(
            with_reason_text.contains(history.m1.short())
                && with_reason_text.contains(listing.short())
                && with_reason_text.contains("does not hold"),
            "{with_reason_text}"
        );
        assert!(with_reason_text.contains("fetch"), "{with_reason_text}");
        assert!(
            with_reason_text.contains("--allow-loss gives the reason for")
                && with_reason_text.contains("unread member evidence still refuses"),
            "{with_reason_text}"
        );
        assert!(with_reason_text.contains("m2 two"), "{with_reason_text}");
        assert!(
            !with_reason_text.contains("re-run with --allow-loss"),
            "{with_reason_text}"
        );
        assert!(
            !with_reason_text
                .lines()
                .any(|line| line.contains("re-run with") && line.contains("--allow-loss")),
            "{with_reason_text}"
        );
        assert!(
            !with_reason_text.contains("the undecided fix still refuses"),
            "{with_reason_text}"
        );
    }
    assert_eq!(ledger_entries(&history.home), before);
    assert_eq!(lab::visible_commits_and_bookmarks(&clone), bookmarks);
}

/// Save full streams and status for external binary evidence, not a prose verdict.
fn probe(binary: &Path, history: &History, args: &[&str]) -> Output {
    let output = lab::release_command_with_binary(
        (&history.lab, &history.home),
        ReleaseOutput::Text,
        args,
        binary,
    )
    .captured_output()
    .expect("run actual knives binary");
    eprintln!(
        "binary={} args={args:?} status={:?}\nstdout:\n{}\nstderr:\n{}",
        binary.display(),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn older_binary(version: &str, variable: &str) -> PathBuf {
    let binary =
        PathBuf::from(std::env::var_os(variable).unwrap_or_else(|| {
            panic!("{variable} must name the actual released {version} binary")
        }));
    let output =
        lab::historical_capture::tool_output(std::process::Command::new(&binary).arg("--version"))
            .expect("read older binary version");
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        format!("knives {version}"),
        "wrong binary: {}",
        text(&output)
    );
    binary
}

fn retention_refs(lab: &Lab) -> std::collections::BTreeSet<String> {
    let remote = lab.temp_origin();
    lab::git_output(
        lab.temp_path(),
        [
            "--git-dir",
            remote.to_str().expect("origin"),
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/knives/",
        ],
    )
    .lines()
    .map(str::to_owned)
    .collect()
}

fn historical_actual_older_clients_refuse_fork_wide_recording() {
    for (version, variable) in [
        ("6.1.21", "KNIVES_TEST_OLD_621"),
        ("6.1.24", "KNIVES_TEST_OLD_624"),
    ] {
        let binary = older_binary(version, variable);
        let history = fixture(false);
        history.record();
        lab::extend_branch(
            &history.lab,
            INHERITED,
            "inherited-advance.txt",
            "advance\n",
        );
        history.lab.branch("feat/new", "new.txt", "new\n");
        for args in [vec![], vec!["members", RELEASE, "--verify"]] {
            let _ = probe(&binary, &history, &args);
        }
        for args in [
            vec!["cut"],
            vec!["cut", "--at", history.p2.as_str()],
            vec!["include", "feat/new"],
            vec!["advance", INHERITED],
            vec!["adopt", RELEASE, "--why", "probe"],
            vec!["rebase", "main@upstream"],
        ] {
            let entries = ledger_entries(&history.home);
            let bookmark = commit_at(&history.lab, RELEASE);
            let refs = retention_refs(&history.lab);
            let output = probe(&binary, &history, &args);
            assert_eq!(output.status.code(), Some(3), "{}", text(&output));
            assert_eq!(ledger_entries(&history.home), entries);
            assert_eq!(commit_at(&history.lab, RELEASE), bookmark);
            assert_eq!(retention_refs(&history.lab), refs);
        }
        let registry = history.home.path().join("repos.toml");
        let config = std::fs::read_to_string(&registry).expect("config");
        std::fs::write(
            registry,
            config.replace(
                "release_branch = \"integration\"",
                "release_branch = \"other\"",
            ),
        )
        .expect("select another fixed name");
        let before = ledger_entries(&history.home);
        let output = probe(&binary, &history, &["cut"]);
        assert_eq!(output.status.code(), Some(3), "{}", text(&output));
        assert_eq!(ledger_entries(&history.home), before);
    }
}

fn historical_actual_v6_1_24_between_passes_leave_an_unrecorded_ref() {
    let binary = older_binary("6.1.24", "KNIVES_TEST_OLD_624");
    let history = fixture(false);
    let historical = history.record();
    let ledger = Ledger::at(ledger_path(history.home.path()));
    let path = ledger
        .entry_reads()
        .expect("entries")
        .into_iter()
        .find_map(|(path, event)| (event.expect("entry") == historical).then_some(path))
        .expect("Historical event file");
    std::fs::remove_file(&path).expect("delay the fixture event");
    history.lab.jj_work([
        "bookmark",
        "set",
        RELEASE,
        "-r",
        history.p1.as_str(),
        "--allow-backwards",
    ]);
    let remote = history.lab.temp_origin();
    lab::git_output(
        history.lab.temp_path(),
        [
            "--git-dir",
            remote.to_str().expect("origin"),
            "update-ref",
            "refs/heads/integration",
            history.p1.as_str(),
        ],
    );
    history.lab.fetch_work();
    history.lab.branch("feat/new", "new.txt", "new\n");
    let refs = retention_refs(&history.lab);
    let holding = lab::Holding::push(&remote);
    let mut command = lab::release_command_with_binary(
        (&history.lab, &history.home),
        ReleaseOutput::Text,
        &["include", "feat/new"],
        &binary,
    );
    let child = holding.hold(&mut command).unwrap_or_else(|output| {
        panic!(
            "v6.1.24 did not reach its recording push: {}",
            text(&output)
        )
    });
    let arrived = ledger
        .append(&historical)
        .expect("Historical event arrives between passes");
    let filename = arrived
        .file_name()
        .expect("arriving Historical filename")
        .to_str()
        .expect("UTF-8 Historical filename");
    let after_arrival = ledger_entries(&history.home);
    let output = holding.release(child);
    eprintln!(
        "between-pass v6.1.24 status={:?}\n{}",
        output.status.code(),
        text(&output)
    );
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    let message = text(&output);
    assert!(
        message.contains(filename) && message.contains("kind this knives does not know"),
        "confirmation must name the arriving Historical entry and unknown kind: {message}"
    );
    assert_eq!(ledger_entries(&history.home), after_arrival);
    assert_eq!(commit_at(&history.lab, RELEASE), history.p1);
    let after = retention_refs(&history.lab);
    let added: Vec<_> = after.difference(&refs).collect();
    assert_eq!(added.len(), 1, "refs before={refs:?}, after={after:?}");
    let (reference, commit) = added[0].split_once(' ').expect("ref and commit");
    assert_eq!(reference, format!("refs/knives/edits/{commit}"));
    eprintln!("retained unrecorded ref: {reference} {commit}");
    assert!(!after_arrival.iter().any(|event| {
        event.kind.is_event() && event.evidence.first().is_some_and(|id| id == commit)
    }));
}

fn historical_read_against_excludes_an_older_write_outside_the_subject_history() {
    let history = fixture(false);
    let first = history.record();
    let q = on(
        &history.lab,
        "feat/q",
        &[history.p1.as_str()],
        &[("q.txt", "q\n")],
    );
    let member = on(
        &history.lab,
        "feat/join",
        &[q.as_str(), history.m1.as_str()],
        &[("join.txt", "join\n")],
    );
    let unrelated = compose(
        &history.lab,
        &[member.as_str(), history.m2.as_str()],
        &[("record.txt", "unrelated write\n")],
    );
    extra_event(
        (&history, &first),
        (&unrelated, &q),
        &[&member, &history.m2],
        "2098-01-01T00:00:00Z",
    );
    let listing = compose(
        &history.lab,
        &[member.as_str(), history.m2.as_str()],
        &[("record.txt", "listing write\n")],
    );
    let listing_event = extra_event(
        (&history, &first),
        (&listing, &history.p1),
        &[&member, &history.m2],
        "2099-01-01T00:00:00Z",
    );
    let target = compose(
        &history.lab,
        &[listing.as_str(), member.as_str()],
        &[("q.txt", "")],
    );
    publish(&history.lab);
    publication(&history.lab, &history.home, &target);
    let future = compose(
        &history.lab,
        &[target.as_str(), member.as_str(), history.m2.as_str()],
        &[],
    );
    publish(&history.lab);
    extra_event(
        (&history, &listing_event),
        (&future, &history.p1),
        &[&target, &member, &history.m2],
        "2100-01-01T00:00:00Z",
    );
    let output = history.untouched(&["cut", "--at", target.as_str()]);
    assert!(text(&output).contains("q.txt"), "{}", text(&output));
    assert!(text(&output).contains(listing.short()), "{}", text(&output));
}

fn historical_off_predecessor_evidence_cannot_create_a_false_succession_ambiguity() {
    let history = fixture(false);
    let first = history.record();
    let q = on(
        &history.lab,
        "feat/q",
        &["main@origin"],
        &[("q.txt", "q\n")],
    );
    history
        .lab
        .jj_work(["rebase", "-r", M1, "-d", q.as_str(), "--ignore-immutable"]);
    let rewritten = commit_at(&history.lab, M1);
    let recorded = compose(
        &history.lab,
        &[rewritten.as_str(), history.m2.as_str()],
        &[],
    );
    extra_event(
        (&history, &first),
        (&recorded, &q),
        &[&rewritten, &history.m2],
        "2099-01-01T00:00:00Z",
    );
    lab::extend_branch(&history.lab, M1, "advanced.txt", "advanced\n");
    let advanced = commit_at(&history.lab, M1);
    compose(&history.lab, &[advanced.as_str(), history.m2.as_str()], &[]);
    let pinned = history.audit(&advanced);
    assert_eq!(pinned.1["fork_point"], q.as_str());
}

fn historical_an_unread_member_names_the_object_not_invented_lost_lines() {
    let history = fixture(false);
    history.record();
    // K advances by a file of its own, so its old tip stays conclusive and the
    // control below records the subject cleanly.
    lab::extend_branch(
        &history.lab,
        INHERITED,
        "inherited-advance.txt",
        "kept three\n",
    );
    ran(&run(&history.lab, &history.home, &["advance", INHERITED]));
    lab::extend_branch(&history.lab, M1, "advanced.txt", "advanced member\n");
    let member = commit_at(&history.lab, M1);
    ran(&run(&history.lab, &history.home, &["advance", M1]));
    let current = commit_at(&history.lab, RELEASE);
    // A published plain child keeps both advances as content without reaching
    // the new M1 commit. A hand-composed merge instead fails the drift audit
    // before the recorded-member gate can report the unread object.
    let subject = compose(
        &history.lab,
        &[history.p2.as_str()],
        &[
            ("inherited-advance.txt", "kept three\n"),
            ("advanced.txt", "advanced member\n"),
            ("new.txt", "new\n"),
        ],
    );
    publish(&history.lab);
    publication(&history.lab, &history.home, &subject);
    assert_eq!(
        lab::git_output(
            history.lab.work_path(),
            ["show", "-s", "--format=%P", subject.as_str()],
        ),
        history.p2.as_str()
    );
    assert_eq!(
        lab::git_output(
            history.lab.work_path(),
            [
                "diff",
                "--name-only",
                current.as_str(),
                subject.as_str(),
                "--",
            ],
        ),
        "new.txt",
        "the subject must retain the complete advanced composition"
    );
    lab::unpublish(&history.lab, &current);
    let clone = lab::own_store_clone(&history.lab, "missing-member");
    ran(&lab::knives_sync(&history.lab, &history.home, &clone));
    let opened = knives::jj::Repo::open(&clone).expect("open independent clone");
    assert!(
        opened.resolve_commit(member.as_str()).is_err(),
        "fixture unexpectedly holds the unread member"
    );
    assert!(
        opened.resolve_commit(subject.as_str()).is_ok(),
        "clone must hold the published subject"
    );
    let before = ledger_entries(&history.home);
    let bookmarks = lab::visible_commits_and_bookmarks(&clone);
    let args = ["cut", "--at", subject.as_str()];
    let output = lab::release_command(&history.lab, &history.home, ReleaseOutput::Text, &args)
        .current_dir(&clone)
        .captured_output()
        .expect("cut with unread member");
    let out = text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains(member.short()), "{out}");
    assert!(out.contains("not known to this repository"), "{out}");
    assert!(
        !out.contains("added line lost"),
        "an otherwise complete tree has no proven lost line: {out}"
    );
    assert_eq!(ledger_entries(&history.home), before);
    assert_eq!(lab::visible_commits_and_bookmarks(&clone), bookmarks);

    // The identical command must record the subject when its objects are held.
    // Run it only after checking that the incomplete clone wrote nothing.
    let control_bookmarks = lab::visible_commits_and_bookmarks(history.lab.work_path());
    let control = run(&history.lab, &history.home, &args);
    ran(&control);
    let recorded = ledger_entries(&history.home);
    assert_eq!(recorded.len(), before.len() + 1, "{}", text(&control));
    assert!(
        recorded.iter().any(|entry| {
            entry.kind == Kind::Event
                && entry.text.starts_with("cut ")
                && entry
                    .evidence
                    .first()
                    .is_some_and(|write| write == subject.as_str())
        }),
        "{}",
        text(&control)
    );
    assert_eq!(
        lab::visible_commits_and_bookmarks(history.lab.work_path()),
        control_bookmarks
    );
}

fn historical_a_below_base_predecessor_cannot_be_recorded_as_the_reading_base() {
    let history = fixture(false);
    let newer_trunk = on(
        &history.lab,
        "feat/new-trunk",
        &[history.p1.as_str()],
        &[("trunk.txt", "new upstream base\n")],
    );
    history.lab.push_branch("feat/new-trunk");
    let upstream = history.lab.upstream.to_str().expect("upstream");
    let origin = history.lab.temp_origin();
    let destination = format!("{newer_trunk}:refs/heads/main");
    lab::git_output(
        history.lab.temp_path(),
        [
            "--git-dir",
            upstream,
            "fetch",
            origin.to_str().expect("origin"),
            &destination,
        ],
    );
    history.lab.fetch_work();
    history.lab.jj_work([
        "rebase",
        "-r",
        M1,
        "-d",
        newer_trunk.as_str(),
        "--ignore-immutable",
    ]);
    let member = commit_at(&history.lab, M1);
    let target = compose(&history.lab, &[member.as_str(), history.m2.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &target);
    let tree = git_tree(&history.lab, &target);
    let mut args = history.args();
    args[2] = target.as_str();
    args[6] = member.as_str();
    args[10] = &tree;
    let output = history.untouched(&args);
    let out = text(&output);
    assert!(
        out.contains(member.as_str()) && out.contains(newer_trunk.as_str()),
        "{out}"
    );
    assert!(out.contains(history.p1.as_str()), "{out}");
}

fn historical_a_withdrawn_predecessor_is_not_recorded_again_by_evidence() {
    let history = fixture(false);
    let mut withdrawal = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| entry.kind == Kind::Event)
        .expect("ordinary recorded write");
    withdrawal.ts = "2099-01-01T00:00:00Z".to_owned();
    withdrawal.evidence = vec![history.p1.to_string(), history.p2.to_string()];
    withdrawal.parents.clear();
    withdrawal.fix_files.clear();
    withdrawal.text = knives::release_model::withdrawal_text(
        RELEASE,
        (knives::release_model::RecordedWriteKind::Cut, &history.p1),
        ("origin", &history.p2),
    );
    Ledger::at(ledger_path(history.home.path()))
        .append(&withdrawal)
        .expect("encode predecessor withdrawal");
    history.untouched(&history.args());
}

fn historical_an_independent_clone_reopens_provenance_before_advancing_a_member() {
    let history = fixture(false);
    history.record();
    let clone = lab::own_store_clone(&history.lab, "independent-advance");
    lab::jj_in(
        &clone,
        &["bookmark", "track", RELEASE, "--remote", "origin"],
    );
    ran(&lab::knives_sync(&history.lab, &history.home, &clone));
    let report = lab::release_command(
        &history.lab,
        &history.home,
        ReleaseOutput::Json,
        &["members", RELEASE, "--verify"],
    )
    .current_dir(&clone)
    .captured_output()
    .expect("audit in independent clone");
    ran(&report);
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).expect("JSON audit");
    let members = report["audit"]["members"]
        .as_array()
        .expect("member readings");
    for member in [&history.m1, &history.m2] {
        let reading = members
            .iter()
            .find(|reading| reading["commit"] == member.as_str())
            .expect("recorded member");
        assert_eq!(reading["fork_point"], history.p1.as_str(), "{reading}");
    }
    lab::jj_in(
        &clone,
        &[
            "new",
            "-r",
            history.m1.as_str(),
            "-m",
            "independent member advance",
        ],
    );
    std::fs::write(
        clone.join("advanced.txt"),
        "advanced in independent clone\n",
    )
    .expect("advance recorded member");
    lab::jj_in(&clone, &["bookmark", "set", M1, "-r", "@"]);
    let advanced_tip = CommitId::new(history.lab.revision(&clone, M1, "commit_id"));
    assert_eq!(
        lab::git_output(&clone, ["show", "-s", "--format=%P", advanced_tip.as_str()]),
        history.m1.as_str()
    );
    lab::jj_in(&clone, &["new", "-r", "main@origin"]);
    let advanced = lab::release_command(
        &history.lab,
        &history.home,
        ReleaseOutput::Text,
        &["advance", M1],
    )
    .current_dir(&clone)
    .captured_output()
    .expect("advance in independent clone");
    ran(&advanced);
    let parents = knives::jj::Repo::open(&clone)
        .expect("open independent clone")
        .parent_commits(RELEASE)
        .expect("written parents");
    assert!(parents.contains(&history.inherited), "{parents:?}");
    assert!(parents.contains(&advanced_tip), "{parents:?}");
    assert!(!parents.contains(&history.m1), "{parents:?}");
    assert_eq!(
        lab::file_at_revision_in(&clone, RELEASE, "fix.txt"),
        "predecessor retained fix\n"
    );
    assert_eq!(
        lab::file_at_revision_in(&clone, RELEASE, "inherited.txt"),
        "kept one\nkept two\n"
    );
}

fn historical_retention_backfill_recognizes_the_historical_cut_kind() {
    let history = fixture(false);
    history.record();
    let reference = format!("refs/knives/cuts/{}", history.p2);
    lab::git_output(
        history.lab.work_path(),
        ["update-ref", "-d", reference.as_str()],
    );
    let before = ledger_entries(&history.home);
    let output = lab::knives(
        &history.lab,
        &history.home,
        &["--text", "ledger", "retain", "--repo", "demo"],
    );
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert_eq!(
        lab::git_output(
            history.lab.work_path(),
            ["rev-parse", "--verify", reference.as_str()],
        ),
        history.p2.as_str()
    );
    assert_eq!(ledger_entries(&history.home), before);
}

fn historical_one_real_member_is_not_replaced_by_its_own_merge_parents() {
    let history = fixture_profile(FixtureShape {
        member_merges_trunk: true,
        ..FixtureShape::default()
    });
    assert_eq!(lab::release_parents(&history.lab, M1).len(), 2);
    let target = compose(&history.lab, &[history.m1.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &target);
    let tree = git_tree(&history.lab, &target);
    ran(&run(
        &history.lab,
        &history.home,
        &[
            "cut",
            "--at",
            target.as_str(),
            "--predecessor",
            history.p1.as_str(),
            "--member",
            history.m1.as_str(),
            "--tree",
            &tree,
        ],
    ));
    let output = lab::release_command(
        &history.lab,
        &history.home,
        ReleaseOutput::Json,
        &["members", RELEASE, "--verify"],
    )
    .captured_output()
    .expect("verify one-member Historical record");
    ran(&output);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON members");
    assert_eq!(report["parent_count"], 1);
    let members = report["members"].as_array().expect("real member parents");
    assert_eq!(members.len(), 1, "{report}");
    assert_eq!(members[0]["commit"], history.m1.as_str(), "{report}");
    assert_eq!(
        report["audit"]["members"][0]["fork_point"],
        history.p1.as_str(),
        "{report}"
    );
}

/// How the gate names a member of P1's cut whose lost lines a member of the
/// record rewrote, as the record prints it: `count` lines, carried as
/// rewritten by `rewriter`, both named by their local bookmarks.
fn rewritten_by(lab: &Lab, member: &str, count: usize, rewriter: &str) -> String {
    format!(
        "  {member}@{}: {count} line(s) carried as rewritten by {rewriter}@{}",
        commit_at(lab, member).short(),
        commit_at(lab, rewriter).short()
    )
}

/// P2's record where M1, built on P1 and a member of P2, changed `count`
/// lines of `feat/inherited`, which P1's cut lists and P2 does not merge:
/// P2 holds M1's lines in their place. `files` are M1's files beyond
/// `m1.txt`, and `trunk` and `inherited` the trunk's and
/// `feat/inherited`'s beyond the fixture's.
fn record_over_a_carried_rewrite(
    trunk: &[(&str, &str)],
    inherited: &[(&str, &str)],
    files: &[(&str, &str)],
    count: usize,
) {
    let history = fixture_profile(FixtureShape {
        trunk_files: trunk,
        inherited_files: inherited,
        m1_files: files,
        ..FixtureShape::default()
    });

    // When: P2 is recorded with P1 as its predecessor.
    let output = run(&history.lab, &history.home, &history.args());

    // Then: P2 is recorded. The line of `feat/inherited` that M1's own
    // change, read from P1, rewrote is read by that change, which P2
    // carries: no line is lost, and the record says which member rewrote
    // it.
    let out = text(&output);
    ran(&output);
    assert!(!out.contains("added line lost"), "{out}");
    assert!(
        out.contains(&rewritten_by(&history.lab, INHERITED, count, M1)),
        "{out}"
    );
    let event = history.event();
    assert!(!event.text.contains("; lost:"), "{event:?}");
}

fn historical_a_line_a_carried_member_rewrote_is_read_by_its_change() {
    // Given: `feat/inherited`, which P1's cut lists, holds `kept one` and
    // `kept two`; M1, built on P1, rewrites `kept two` as `kept 2`.
    record_over_a_carried_rewrite(&[], &[], &[("inherited.txt", "kept one\nkept 2\n")], 1);
}

fn historical_a_line_a_carried_member_indented_is_read_by_its_change() {
    // Given: the trunk's `indent.txt` holds `deep line` one tab deep;
    // `feat/inherited`, which P1's cut lists, moves it two tabs deep, and
    // M1, built on P1, three: the same text at another indent.
    record_over_a_carried_rewrite(
        &[("indent.txt", "\tdeep line\n")],
        &[("indent.txt", "\t\tdeep line\n")],
        &[("indent.txt", "\t\t\tdeep line\n")],
        1,
    );
}

fn historical_lines_a_carried_member_indented_in_a_moved_block_are_read_by_its_change() {
    // Given: `feat/inherited`, which P1's cut lists, adds `m1 alpha` and
    // `m2 beta` above a closing brace of `block.txt`; M1, built on P1,
    // writes two new lines in their place and moves `feat/inherited`'s
    // lines below the brace, one tab deeper, with the trunk's lines. The
    // line diff of `feat/inherited`'s tip and P2 pairs its two lines with
    // M1's new ones across the unchanged brace, so the word step reads them
    // as lost though P2 holds their text at another indent: the shape in
    // which oh-my-pi's afe40511 lost, by text, the lines that 66511bc3
    // indented again (session-maintenance.ts, completion-bridge.ts).
    record_over_a_carried_rewrite(
        &[("block.txt", "start\n}\n\tother one\n\tother two\nend\n")],
        &[(
            "block.txt",
            "start\n\tm1 alpha\n\tm2 beta\n}\n\tother one\n\tother two\nend\n",
        )],
        &[(
            "block.txt",
            "start\n\tnew a\n\tnew b\n}\n\t\tm1 alpha\n\t\tm2 beta\n\t\tother one\n\t\tother two\nend\n",
        )],
        2,
    );
}

fn historical_a_landing_below_the_predecessor_never_carries_a_line_it_dropped() {
    // Given: `feat/inherited`, which P1's cut lists, holds `kept one` and
    // `kept two`; `feat/land`, built on `feat/inherited` and not on P1,
    // deletes `kept two`; P2 merges M1, built on P1, and `feat/land`. The
    // Historical record reads `feat/land` from where its history meets
    // P1's: `feat/inherited` itself.
    let history = fixture_profile(FixtureShape {
        p2_note: false,
        ..FixtureShape::default()
    });
    let land = on(
        &history.lab,
        "feat/land",
        &[history.inherited.as_str()],
        &[("inherited.txt", "kept one\n")],
    );
    let p2 = compose(&history.lab, &[history.m1.as_str(), land.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &p2);
    let tree = git_tree(&history.lab, &p2);

    // When: P2 is recorded with P1 as its predecessor.
    let refused = history.untouched(&[
        "cut",
        "--at",
        p2.as_str(),
        "--predecessor",
        history.p1.as_str(),
        "--member",
        history.m1.as_str(),
        "--member",
        land.as_str(),
        "--tree",
        &tree,
    ]);

    // Then: the record is refused and writes nothing: `feat/land` is built
    // on `feat/inherited`, so its change starts on `feat/inherited`'s own
    // history, and the line it dropped is lost, named for
    // `feat/inherited`.
    let out = text(&refused);
    assert!(
        out.contains("inherited.txt:2: added line lost ‹kept two›"),
        "{out}"
    );
    assert!(out.contains(&format!("    {INHERITED}@")), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

fn historical_a_line_no_carried_member_rewrote_stays_lost() {
    // Given: `feat/inherited`, which P1's cut lists, holds `kept one` and
    // `kept two`; no member changes `inherited.txt`, and P2 itself, by its
    // own merge, holds `kept 2` in place of `kept two`.
    let history = fixture_profile(FixtureShape {
        p2_files: &[("inherited.txt", "kept one\nkept 2\n")],
        ..FixtureShape::default()
    });

    // When: P2 is recorded with P1 as its predecessor.
    let refused = history.untouched(&history.args());

    // Then: the record is refused and writes nothing: no member of P2
    // rewrote `kept two`, so it is lost, named for `feat/inherited`.
    let out = text(&refused);
    assert!(
        out.contains("inherited.txt:2: added line lost ‹kept two›"),
        "{out}"
    );
    assert!(out.contains(&format!("    {INHERITED}@")), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

fn historical_a_rewrite_the_record_lost_stays_lost() {
    // Given: M1, built on P1, rewrites `feat/inherited`'s `kept two` as
    // `kept 2`, and P2, by its own merge, holds `kept 3` there: neither
    // line.
    let history = fixture_profile(FixtureShape {
        m1_files: &[("inherited.txt", "kept one\nkept 2\n")],
        p2_files: &[("inherited.txt", "kept one\nkept 3\n")],
        ..FixtureShape::default()
    });

    // When: P2 is recorded with P1 as its predecessor.
    let refused = history.untouched(&history.args());

    // Then: the record is refused and writes nothing, naming M1's own line
    // that P2 lacks: M1 answers for its change on its own reading. P2 holds
    // no line of M1's change there, so M1's rewrite carries nothing, and
    // `feat/inherited`'s `kept two` is lost too.
    let out = text(&refused);
    assert!(
        out.contains("inherited.txt:2: added line lost ‹kept 2›"),
        "{out}"
    );
    assert!(out.contains(&format!("    {M1}@")), "{out}");
    assert!(
        out.contains("inherited.txt:2: added line lost ‹kept two›"),
        "{out}"
    );
    assert!(out.contains(&format!("    {INHERITED}@")), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

fn historical_a_member_built_on_a_recorded_write_still_holds_that_writes_lines() {
    // Given: P2, recorded as a plain record whose carrier is P1 and whose
    // members are M1 and M2, both built on P1, and `feat/inherited`, built
    // on the trunk; then P3, whose carrier is P2 and whose new member
    // `feat/n` is built on the trunk, and which drops `feat/inherited`'s
    // `kept two`. P3 keeps M1, M2 and `feat/inherited` through its carrier,
    // so the gate reads each by its own lines.
    let history = fixture_profile(FixtureShape {
        ordinary_carrier: true,
        ..FixtureShape::default()
    });
    ran(&run(
        &history.lab,
        &history.home,
        &["cut", "--at", history.p2.as_str()],
    ));
    let n = on(
        &history.lab,
        "feat/n",
        &["main@origin"],
        &[("n.txt", "n\n")],
    );
    let p3 = compose(
        &history.lab,
        &[history.p2.as_str(), n.as_str()],
        &[("inherited.txt", "kept one\n")],
    );
    publish(&history.lab);
    publication(&history.lab, &history.home, &p3);

    // When: P3 is recorded.
    let refused = history.untouched(&["cut", "--at", p3.as_str()]);

    // Then: the record is refused for `feat/inherited`, read from its fork
    // point with the trunk: `kept two` is lost. M1 and M2 are read from
    // their fork point with the trunk too, never from P1: a record of P1
    // need not list every member whose lines it holds, so P1's lines that
    // M1 and M2 carry are theirs to hold, and both are named for `kept two`.
    let out = text(&refused);
    assert!(
        out.contains("inherited.txt:2: added line lost ‹kept two›"),
        "{out}"
    );
    assert!(out.contains(&format!("    {INHERITED}@")), "{out}");
    assert!(out.contains(&format!("    {M1}@")), "{out}");
    assert!(out.contains(&format!("    {M2}@")), "{out}");
    assert!(!out.contains("carried as rewritten by"), "{out}");
}

/// Every row executes the real CLI; the labels also partition its captures.
fn inventory(name: &str, rows: &[(&str, fn())]) {
    eprintln!("Historical inventory {name}");
    for (id, run) in rows {
        eprintln!("  executing {id}");
        lab::historical_capture::case(id, *run);
    }
}

#[test]
fn historical_records_real_topology_and_inherited_provenance() {
    inventory(
        "H1-H6",
        &[
            (
                "H1-H2-topology",
                historical_records_real_parents_tree_predecessor_and_inherited_members,
            ),
            ("H1-H2-tags", publication_tags),
            (
                "H2-parent-order",
                historical_member_argument_order_does_not_change_the_real_parent_order,
            ),
            (
                "H2-one-real-member",
                historical_one_real_member_is_not_replaced_by_its_own_merge_parents,
            ),
            (
                "H2-members-below-predecessor",
                historical_members_built_below_the_predecessor_read_from_their_own_bases,
            ),
            (
                "H2-member-below-on-an-unrecorded-commit",
                historical_a_member_below_on_an_unrecorded_commit_reads_from_it,
            ),
            (
                "H2-member-below-on-a-newer-trunk",
                historical_a_member_below_on_a_newer_trunk_reads_from_its_trunk_base,
            ),
            ("H4-durable-fields", durable_fields_and_current_stamping),
            ("H5-H6", inherited_updates_and_independent_machine),
            (
                "H6-omissions",
                historical_clone_retains_members_fixes_and_new_member_obligations,
            ),
        ],
    );
}

#[test]
fn historical_evidence_refusals() {
    inventory(
        "E1-E11",
        &[
            ("E1", ordinary_unknown_parent_refusal),
            ("E2-E4", historical_evidence_is_one_fixed_branch_at_object),
            (
                "E5-E7-E9-E10",
                historical_wrong_predecessor_members_parents_tree_and_publication_refuse,
            ),
            (
                "E5-withdrawn",
                historical_a_withdrawn_predecessor_is_not_recorded_again_by_evidence,
            ),
            (
                "E5-other-name-E7-extra-E8-E10-remote",
                remaining_evidence_refusals,
            ),
            (
                "E8-other-release-parent",
                historical_a_parent_recorded_as_another_release_is_not_a_member,
            ),
            (
                "E6-short-newer-write",
                historical_a_short_newer_write_is_read_by_its_full_id,
            ),
            ("E11", missing_evidence_objects),
            (
                "E11-unheld-newer-write",
                historical_an_unheld_newer_write_refuses_naming_its_fetch,
            ),
            (
                "E11-unheld-older-write",
                historical_an_unheld_older_write_is_not_asked_for,
            ),
            (
                "E11-unheld-older-adopt-with-a-fix",
                historical_an_unheld_older_adopt_with_a_fix_refuses_unless_a_later_cut_accounts_for_it,
            ),
            ("E11-older-fix-lost-held-adopt", || {
                historical_an_older_fix_lost_refuses_whether_or_not_its_adopt_is_held(true);
            }),
            ("E11-older-fix-lost-unheld-adopt", || {
                historical_an_older_fix_lost_refuses_whether_or_not_its_adopt_is_held(false);
            }),
            (
                "E5-member-below-on-a-write-it-lacks",
                historical_a_member_below_the_predecessor_on_a_write_it_lacks_refuses,
            ),
            (
                "E5-member-below-meeting-at-two-commits",
                historical_a_member_below_meeting_the_predecessor_at_two_commits_refuses,
            ),
            (
                "E5-member-below-on-the-trunk",
                historical_a_member_below_that_the_trunk_holds_refuses,
            ),
            (
                "E5-member-below-read-from-another-base",
                historical_a_member_below_read_from_another_base_than_later_readers_refuses,
            ),
        ],
    );
}

#[test]
fn historical_pin_eligibility_and_precedence() {
    inventory(
        "P1-P5-P7-P9-P10",
        &[
            (
                "P1",
                historical_off_predecessor_rewrite_matches_the_legacy_audit_exactly,
            ),
            (
                "P1-no-false-ambiguity",
                historical_off_predecessor_evidence_cannot_create_a_false_succession_ambiguity,
            ),
            (
                "P2",
                historical_on_predecessor_rewrite_advance_and_old_tip_keep_the_pin,
            ),
            (
                "P3",
                historical_unassociated_descendant_and_no_historical_match_legacy_readings,
            ),
            (
                "P4-P10",
                historical_unique_highest_and_incomparable_predecessors_ignore_ledger_order,
            ),
            (
                "P10-exact-over-higher-succession",
                historical_exact_precedes_higher_succession,
            ),
            (
                "P5-P7",
                historical_equal_predecessors_and_below_base_exact_do_not_hide_eligible_succession,
            ),
            (
                "P5-evidence",
                historical_a_below_base_predecessor_cannot_be_recorded_as_the_reading_base,
            ),
            (
                "P9",
                historical_pending_first_record_uses_non_first_parent_predecessor,
            ),
        ],
    );
}

#[test]
fn historical_history_scope_and_legacy_differentials() {
    inventory(
        "P6-P8-P11",
        &[
            ("P6-head-control", legacy_operation_controls),
            ("P8", unread_held_base),
            (
                "P11-withdrawn-other-subject",
                historical_withdrawn_and_other_subject_records_cannot_pin,
            ),
            (
                "P11-read-against",
                historical_read_against_excludes_an_older_write_outside_the_subject_history,
            ),
            (
                "P11-ledger-as-of",
                historical_out_of_horizon_records_cannot_hide_a_member_line,
            ),
        ],
    );
    eprintln!(
        "P6 v6.1.24 and focused P1/P3/P5/P11 comparisons require historical_external_binary_scenarios"
    );
}

#[test]
fn historical_consumer_inventory() {
    historical_external::consumer_inventory();
    lab::historical_capture::case("C10-C11", unpinned_carriage_and_release_rebase);
}

#[test]
fn historical_preservation_controls() {
    inventory(
        "L4-L7",
        &[
            (
                "L4-L5",
                historical_a_new_line_loss_is_not_hidden_by_an_already_accounted_loss,
            ),
            (
                "L6-member",
                historical_an_unread_member_names_the_object_not_invented_lost_lines,
            ),
            (
                "L6-listing",
                historical_unread_listing_reference_is_distinct_from_a_new_line_loss,
            ),
            (
                "L7",
                historical_off_predecessor_rewrites_still_hold_kept_members_and_hand_fixes,
            ),
        ],
    );
}

#[test]
fn historical_carried_rewrite_r1_a_rewritten_line() {
    lab::historical_capture::case(
        "R1-rewritten",
        historical_a_line_a_carried_member_rewrote_is_read_by_its_change,
    );
}

#[test]
fn historical_carried_rewrite_r2_an_indented_line() {
    lab::historical_capture::case(
        "R2-indented",
        historical_a_line_a_carried_member_indented_is_read_by_its_change,
    );
}

#[test]
fn historical_carried_rewrite_r3_control_no_member_rewrote() {
    lab::historical_capture::case(
        "R3-control-no-member-rewrote",
        historical_a_line_no_carried_member_rewrote_stays_lost,
    );
}

#[test]
fn historical_carried_rewrite_r4_control_the_rewrite_lost() {
    lab::historical_capture::case(
        "R4-control-rewrite-lost",
        historical_a_rewrite_the_record_lost_stays_lost,
    );
}

#[test]
fn historical_carried_rewrite_r5_lines_indented_in_a_moved_block() {
    lab::historical_capture::case(
        "R5-moved-indented-block",
        historical_lines_a_carried_member_indented_in_a_moved_block_are_read_by_its_change,
    );
}

#[test]
fn historical_carried_rewrite_r6_control_a_landing_below_the_predecessor() {
    lab::historical_capture::case(
        "R6-control-landing-below-predecessor",
        historical_a_landing_below_the_predecessor_never_carries_a_line_it_dropped,
    );
}

#[test]
fn historical_carried_rewrite_r7_a_member_built_on_a_recorded_write() {
    lab::historical_capture::case(
        "R7-member-built-on-a-recorded-write",
        historical_a_member_built_on_a_recorded_write_still_holds_that_writes_lines,
    );
}

#[test]
fn historical_record_preservation_refusals() {
    lab::historical_capture::case("HL1-HL3", historical_command_omission_variants);
}

#[test]
fn historical_recording_state_transitions() {
    inventory(
        "recording states",
        &[
            (
                "state-first-pass-failed-push-retry",
                historical_failed_retention_publication_appends_no_event,
            ),
            (
                "state-frozen-evidence-changed",
                historical_changed_evidence_between_passes_keeps_only_the_retention_ref,
            ),
            (
                "state-valid-publication-changed",
                historical_cases::valid_publication_change_between_passes,
            ),
            (
                "state-predecessor-member-unread",
                historical_cases::frozen_input_becomes_unread,
            ),
            (
                "state-concurrent-duplicate",
                concurrent_historical_duplicate,
            ),
            ("state-completed-duplicate", completed_historical_duplicate),
        ],
    );
}

#[test]
fn historical_reader_writer_inventory() {
    inventory(
        "ledger shape",
        &[
            (
                "shape-ordinary-adopt-cut-inherited-predecessor",
                ordinary_adopt_then_cut_retains_history,
            ),
            (
                "shape-retention",
                historical_retention_backfill_recognizes_the_historical_cut_kind,
            ),
            (
                "shape-clone-member-advance",
                historical_an_independent_clone_reopens_provenance_before_advancing_a_member,
            ),
            (
                "shape-withdrawal",
                correction_reads_abandoned_ordinary_write,
            ),
            ("shape-ordinary-writers", ordinary_event_and_note_writers),
        ],
    );
}

#[test]
fn historical_report_readers() {
    lab::historical_capture::case("N1-head-N2", report_readers_head);
    eprintln!(
        "N1's v6.1.24 field-by-field comparison is an explicit dependency of historical_external_binary_scenarios"
    );
}

#[test]
#[ignore = "requires actual head, v6.1.21/v6.1.24 and focused mutant binaries, with persistent CLI captures"]
fn historical_external_binary_scenarios() {
    let external = ExternalBinaries::required();
    historical_records_real_topology_and_inherited_provenance();
    historical_evidence_refusals();
    historical_pin_eligibility_and_precedence();
    historical_history_scope_and_legacy_differentials();
    historical_consumer_inventory();
    historical_preservation_controls();
    historical_carried_rewrite_r1_a_rewritten_line();
    historical_carried_rewrite_r2_an_indented_line();
    historical_carried_rewrite_r3_control_no_member_rewrote();
    historical_carried_rewrite_r4_control_the_rewrite_lost();
    historical_carried_rewrite_r5_lines_indented_in_a_moved_block();
    historical_carried_rewrite_r6_control_a_landing_below_the_predecessor();
    historical_carried_rewrite_r7_a_member_built_on_a_recorded_write();
    historical_record_preservation_refusals();
    historical_recording_state_transitions();
    historical_reader_writer_inventory();
    historical_report_readers();
    lab::historical_capture::case("old-621", || old_client_inventory(&external.old_621));
    lab::historical_capture::case("old-624", || old_client_inventory(&external.old_624));
    lab::historical_capture::case(
        "old-initial-visible",
        historical_actual_older_clients_refuse_fork_wide_recording,
    );
    lab::historical_capture::case(
        "old-624-between-passes",
        historical_actual_v6_1_24_between_passes_leave_an_unrecorded_ref,
    );
    lab::historical_capture::case("P6-legacy-comparison", || {
        legacy_differential(&external.old_624);
    });
    lab::historical_capture::case("N1-head-old-comparison", || {
        status_legacy_comparison(&external.old_624);
    });
    focused_mutant_comparisons(&external);
}

fn historical_exact_precedes_higher_succession() {
    let history = fixture(false);
    let original = history.record();
    let higher = on(
        &history.lab,
        "feat/higher-base",
        &[history.p1.as_str()],
        &[("priority.txt", "priority line\n")],
    );
    let ancestor = on(
        &history.lab,
        "feat/ancestor",
        &[higher.as_str()],
        &[("ancestor.txt", "ancestor\n")],
    );
    let tip = on(
        &history.lab,
        "feat/exact-tip",
        // Meeting the previous P2 through M1 would raise the ordinary base
        // above P1 and make its exact pin ineligible. Keep M1's actual lines
        // without its ancestry so both P1 and the higher pin remain eligible.
        &[ancestor.as_str()],
        &[("m1.txt", "m1 one\nm1 two\n"), ("tip.txt", "tip\n")],
    );
    let exact = compose(&history.lab, &[tip.as_str(), history.m2.as_str()], &[]);
    publish(&history.lab);
    publication(&history.lab, &history.home, &exact);
    let tree = git_tree(&history.lab, &exact);
    ran(&run(
        &history.lab,
        &history.home,
        &[
            "cut",
            "--at",
            exact.as_str(),
            "--predecessor",
            history.p1.as_str(),
            "--member",
            tip.as_str(),
            "--member",
            history.m2.as_str(),
            "--tree",
            &tree,
        ],
    ));
    let exact_event = ledger_entries(&history.home)
        .into_iter()
        .find(|entry| {
            entry.kind == Kind::Historical && entry.evidence.first() == Some(&exact.to_string())
        })
        .expect("actual exact-association record");
    lab::edit_by_hand(&history.lab, RELEASE, &[("priority.txt", "")]);
    let reviewed = run(
        &history.lab,
        &history.home,
        &[
            "adopt",
            RELEASE,
            "--why",
            "fixture reviewed priority-line loss",
        ],
    );
    assert_eq!(reviewed.status.code(), Some(1), "{}", text(&reviewed));
    let current = commit_at(&history.lab, RELEASE);
    let other = on(
        &history.lab,
        "feat/other-higher",
        &[higher.as_str()],
        &[("other.txt", "other\n")],
    );
    let succession = compose(&history.lab, &[ancestor.as_str(), other.as_str()], &[]);
    // Reader-only union of independently recorded histories. The evidence
    // records true Git parents/trees, and no timestamp cutoff may discard it.
    let succession_event = extra_event(
        (&history, &original),
        (&succession, &higher),
        &[&ancestor, &other],
        "2001-01-01T00:00:00Z",
    );
    history.lab.jj_work([
        "bookmark",
        "set",
        RELEASE,
        "-r",
        current.as_str(),
        "--allow-backwards",
    ]);
    for reversed in [false, true] {
        if reversed {
            reverse_stamps(&history.home, &exact_event, &succession_event);
        }
        let (status, reading) = history.audit(&tip);
        assert_eq!(status, 1);
        assert_eq!(
            reading["fork_point"],
            history.p1.as_str(),
            "eligible exact must beat the higher succession predecessor"
        );
        assert!(
            reading["lost"]
                .as_array()
                .expect("lost lines")
                .iter()
                .any(|line| {
                    line["path"] == "priority.txt"
                        && line["line"] == 1
                        && line["text"] == "priority line"
                }),
            "{reading}"
        );
    }
}
