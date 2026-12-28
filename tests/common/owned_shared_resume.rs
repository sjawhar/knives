#![allow(
    clippy::too_many_lines,
    reason = "native failure cases retain their setup, boundary proof and final assertions together"
)]

use std::cell::Cell;

use super::*;

const OWNER: &str = "owner-one";
const NAME: &str = "feat-gamma";
const START: &[&str] = &["--text", "start", BRANCH, "--repo", "demo"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceCase {
    NoReason,
    OriginTip,
    PublishTip,
    NewerBeforeRead,
    LegacyPlaceAbsent,
    NewMemberReleaseBase,
    NewMemberTrunk,
    DivergentTip,
    FetchFailure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordCase {
    RecordAbsent,
    RecordEmpty,
    RecordMalformed,
    WrongType,
    Bytes65535,
    Bytes65536,
    Bytes65537,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadFault {
    StateUnreadable,
    StateMalformed,
    LedgerUnreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Occupant {
    PlainDirectory,
    ForeignWorkspace,
    WrongNameWorkspace,
    RegularFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MetadataFault {
    DanglingSymlink,
    RacedFile,
    PermissionDenied,
    NotADirectory,
    SymlinkLoop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RegistrationCase {
    JjRegistration,
    PrunableGit,
    LockedGit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartCase {
    TakeSuccess,
    TakeFailure,
    ForceOwn,
    SeizeOther,
    SeizeFailure,
    LocalResume,
}

struct Scenario {
    shared: Shared,
    evidence: Option<PathBuf>,
    sequence: Cell<usize>,
}

impl Scenario {
    fn new() -> Self {
        let evidence = std::env::var_os("KNIVES_NATIVE_EVIDENCE").map(|root| {
            let path = PathBuf::from(root).join("native");
            std::fs::create_dir_all(&path).expect("create external case evidence");
            path
        });
        Self {
            shared: Shared::new(),
            evidence,
            sequence: Cell::new(0),
        }
    }

    fn held() -> Self {
        let case = Self::new();
        case.shared
            .lab
            .branch(BRANCH, "member.txt", "owned member source\n");
        status(
            &case.run(
                &case.shared.one,
                &mut case.shared.one.command(OWNER, &with_reason()),
            ),
            0,
        );
        assert!(
            case.shared.claim(BRANCH).is_some(),
            "setup did not take the claim"
        );
        case.missing();
        case
    }

    fn missing(&self) {
        let one = &self.shared.one;
        let destination = one.workspace(BRANCH);
        std::fs::remove_dir_all(&destination).expect("delete the synthetic workspace");
        knives::jj::forget_workspace(&one.checkout, NAME).expect("forget deleted workspace");
        let _ = git_at(&one.checkout, &["worktree", "prune", "--expire", "now"]);
        assert!(std::fs::symlink_metadata(&destination).is_err());
        assert_eq!(registration(one), None);
    }

    fn command(machine: &Machine, reason: bool) -> Command {
        if reason {
            machine.command(OWNER, &with_reason())
        } else {
            machine.command(OWNER, START)
        }
    }

    fn run(&self, machine: &Machine, command: &mut Command) -> Output {
        let before = self
            .evidence
            .as_ref()
            .map_or(Value::Null, |_| self.observation(machine));
        let argv = format!("{command:?}");
        let output = command.output().expect("run native CLI");
        self.record((machine, &argv), &before, &output);
        output
    }

    fn record(&self, (machine, argv): (&Machine, &str), before: &Value, output: &Output) {
        if let Some(root) = &self.evidence {
            let number = self.sequence.get();
            self.sequence.set(number + 1);
            let path = root.join(format!("{number:03}"));
            std::fs::create_dir_all(&path).expect("create command evidence");
            std::fs::write(path.join("argv.txt"), argv).expect("retain argv");
            std::fs::write(path.join("stdout"), &output.stdout).expect("retain stdout");
            std::fs::write(path.join("stderr"), &output.stderr).expect("retain stderr");
            let record = serde_json::json!({
                "status": output.status.code(),
                "before": before,
                "after": self.observation(machine),
            });
            std::fs::write(path.join("native.json"), record.to_string())
                .expect("retain native observations");
        }
    }

    fn phase(&self, machine: &Machine, name: &str) {
        if let Some(root) = &self.evidence {
            std::fs::write(
                root.join(format!("{name}.json")),
                self.observation(machine).to_string(),
            )
            .expect("retain native boundary observations");
        }
    }

    fn observation(&self, machine: &Machine) -> Value {
        let claims: Vec<_> = self.shared.refs("refs/knives-claims/").into_iter().map(|name| {
            let commit = git_in(&self.shared.remote, &["rev-parse", &name]);
            let raw = git_at(&self.shared.remote, &["cat-file", "blob", &format!("{name}:claim.toml")]);
            let record = String::from_utf8_lossy(&raw.stdout);
            let parsed = toml::from_str::<toml::Table>(&record).ok();
            serde_json::json!({"ref": name, "commit": commit, "record": record,
                "record_bytes": raw.stdout.as_slice(), "record_status": raw.status.code(), "parsed": parsed})
        }).collect();
        let events: Vec<_> = self.shared.refs("refs/knives/").into_iter().flat_map(|reference| {
            let name = reference.strip_prefix("refs/knives/").expect("machine ref").to_owned();
            self.shared.listed(&name).into_iter().map(move |path| {
                let raw = git_at(&self.shared.remote, &["cat-file", "blob", &format!("refs/knives/{name}:{path}")]);
                serde_json::json!({"machine": name.as_str(), "path": path, "bytes": raw.stdout.as_slice(),
                    "status": raw.status.code()})
            })
        }).collect();
        let local_events: Vec<_> = machine
            .entries()
            .into_iter()
            .map(|path| {
                let bytes = std::fs::read(machine.root().join(&path)).ok();
                serde_json::json!({"path": path, "bytes": bytes})
            })
            .collect();
        let registered = registration(machine);
        let destination = registered
            .clone()
            .unwrap_or_else(|| machine.workspace(BRANCH));
        let opened = knives::jj::Repo::open(&machine.checkout).expect("observe source store");
        let mut workspace_query = Command::new("jj");
        workspace_query.current_dir(&machine.checkout).args([
            "--ignore-working-copy",
            "log",
            "--no-graph",
            "-r",
            &format!("{NAME}@"),
            "-T",
            "commit_id",
        ]);
        let workspace_argv = format!("{workspace_query:?}");
        let workspace_read = workspace_query
            .output()
            .expect("observe working-copy commit");
        let wc = workspace_read.status.success().then(|| {
            knives::ids::CommitId::new(String::from_utf8_lossy(&workspace_read.stdout).trim())
        });
        let workspace_commit = wc.as_ref().map(ToString::to_string);
        let workspace_tree = wc
            .as_ref()
            .and_then(|commit| opened.resolved_tree(commit).ok().flatten());
        let workspace_parents = wc
            .as_ref()
            .and_then(|commit| opened.parent_commits(commit.as_str()).ok())
            .map(|parents| parents.iter().map(ToString::to_string).collect::<Vec<_>>());
        serde_json::json!({
            "claims": claims,
            "remote_refs": git_in(&self.shared.remote, &["show-ref"]),
            "events": events,
            "local_events": local_events,
            "state": state_bytes(machine),
            "state_read_error": std::fs::read(machine.home.path().join("state.json")).err().map(|error| error.to_string()),
            "workspace_commit": workspace_commit,
            "workspace_tree": workspace_tree,
            "workspace_parents": workspace_parents,
            "workspace_read": {
                "argv": workspace_argv,
                "status": workspace_read.status.code(),
                "stdout": workspace_read.stdout.as_slice(),
                "stderr": workspace_read.stderr.as_slice(),
            },
            "machine_ref": machine.machine_ref(),
            "git_worktrees": worktrees(machine),
            "workspace": format!("{:?}", knives::jj::workspace_identity(
                &destination, &machine.checkout)),
            "registration": registered,
            "source_refs": source_refs(machine),
            "origin_refs": git_in(&self.shared.lab.temp_origin(), &["show-ref"]),
            "source_commits_and_trees": lab::git_output(&machine.checkout,
                ["log", "--all", "--format=%H %T"]),
        })
    }

    fn publish(&self, record: &toml::Table) -> Held {
        push_file(
            &self.shared.remote,
            &claim_ref(BRANCH),
            "claim.toml",
            &toml::to_string(record).expect("serialize synthetic claim"),
        );
        self.shared.claim(BRANCH).expect("synthetic claim exists")
    }

    fn resume(&self, machine: &Machine, reason: bool) -> Output {
        self.run(machine, &mut Self::command(machine, reason))
    }

    fn assert_rebuilt(
        &self,
        machine: &Machine,
        before: &Held,
        (parent, reason): (&str, &str),
    ) -> Held {
        valid_workspace(
            &self.shared.lab,
            machine,
            &machine.workspace(BRANCH),
            parent,
        );
        let held = landed_resume(&self.shared, machine, before, reason);
        let copy = machine.claim(BRANCH);
        for key in [
            "repo", "branch", "owner", "kind", "started", "place", "boot", "machine", "why",
        ] {
            assert_eq!(copy[key], held.get(key), "saved {key}: {copy}");
        }
        assert_eq!(copy["ledger_commit"], held.commit);
        held
    }
}

fn with_reason() -> Vec<&'static str> {
    [START, &["--why", "port it"]].concat()
}

fn status(output: &Output, expected: i32) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{}\n{}",
        stdout_of(output),
        stderr_of(output)
    );
}

fn state_bytes(machine: &Machine) -> Option<Vec<u8>> {
    std::fs::read(machine.home.path().join("state.json")).ok()
}

fn source_refs(machine: &Machine) -> String {
    lab::git_output(
        &machine.checkout,
        [
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads/",
            "refs/tags/",
            "refs/knives/",
        ],
    )
}

fn worktrees(machine: &Machine) -> String {
    lab::git_output(&machine.checkout, ["worktree", "list", "--porcelain"])
}

fn registration(machine: &Machine) -> Option<PathBuf> {
    knives::jj::registered_workspace_path(&machine.checkout, NAME)
        .expect("read native registration")
}

fn tip(case: &Scenario) -> String {
    case.shared
        .lab
        .revision(&case.shared.one.checkout, BRANCH, "commit_id")
}

fn valid_workspace(lab: &Lab, machine: &Machine, destination: &Path, parent: &str) {
    assert_eq!(
        knives::jj::workspace_identity(destination, &machine.checkout),
        knives::jj::WorkspaceIdentity::Ours(knives::ids::WorkspaceName::new(NAME))
    );
    assert_eq!(registration(machine).as_deref(), Some(destination));
    assert_eq!(lab.revision(destination, "@-", "commit_id"), parent);
    assert_eq!(lab.revision(destination, "@", "empty"), "true");
    let checkout = knives::jj::Repo::open(&machine.checkout).expect("open workspace store");
    let wc = knives::ids::CommitId::new(lab.revision(destination, "@", "commit_id"));
    let parent = knives::ids::CommitId::new(parent);
    assert!(
        checkout
            .same_tree(&wc, &parent)
            .expect("compare actual source trees")
    );
}

fn landed_resume(shared: &Shared, machine: &Machine, before: &Held, reason: &str) -> Held {
    let held = shared
        .claim(BRANCH)
        .expect("the remote must hold the resumed claim");
    assert_ne!(
        held.commit, before.commit,
        "resume did not publish a new claim commit"
    );
    for key in ["repo", "branch", "owner", "kind", "started"] {
        assert_eq!(held.get(key), before.get(key), "resume changed {key}");
    }
    assert_eq!(held.get("why"), reason);
    assert_eq!(held.get("place"), knives::liveness::this_place());
    assert_eq!(held.get("boot"), lab::this_boot());
    assert_eq!(held.get("machine"), machine.name);
    let path = format!("{FORK}/{}", held.get("entry"));
    assert!(
        shared.listed(machine.name).contains(&path),
        "claim's event is not on the remote machine ref"
    );
    let event = Recorded::parse(&shared.on_remote(machine.name, &path));
    assert_eq!(event.get("claim_change"), Some("resumed"));
    assert_eq!(event.get("claim_change_why"), Some(reason));
    assert_eq!(event.get("previous_owner"), None);
    held
}

struct Unchanged {
    claim: Option<String>,
    state: Option<Vec<u8>>,
    entries: Vec<String>,
    machine_ref: Option<String>,
    registration: Option<PathBuf>,
    worktrees: String,
    source: String,
}

impl Unchanged {
    fn read(case: &Scenario, machine: &Machine) -> Self {
        Self {
            claim: git_in(
                &case.shared.remote,
                &["rev-parse", "--verify", "--quiet", &claim_ref(BRANCH)],
            ),
            state: state_bytes(machine),
            entries: case.shared.listed(machine.name),
            machine_ref: machine.machine_ref(),
            registration: registration(machine),
            worktrees: worktrees(machine),
            source: source_refs(machine),
        }
    }

    fn assert(&self, case: &Scenario, machine: &Machine) {
        assert_eq!(
            git_in(
                &case.shared.remote,
                &["rev-parse", "--verify", "--quiet", &claim_ref(BRANCH)]
            ),
            self.claim
        );
        assert_eq!(state_bytes(machine), self.state);
        assert_eq!(case.shared.listed(machine.name), self.entries);
        assert_eq!(machine.machine_ref(), self.machine_ref);
        assert_eq!(registration(machine), self.registration);
        assert_eq!(worktrees(machine), self.worktrees);
        assert_eq!(source_refs(machine), self.source);
    }
}

struct Boundary<'a> {
    gate: &'a Gate,
    case: &'a Scenario,
    machine: &'a Machine,
    child: Option<Child>,
    reached: bool,
    argv: String,
    before: Value,
}

impl<'a> Boundary<'a> {
    fn hold(
        gate: &'a Gate,
        case: &'a Scenario,
        machine: &'a Machine,
        command: &mut Command,
    ) -> Self {
        command.env("LAB_GIT_TRACE", gate.root.path().join("git.argv"));
        let argv = format!("{command:?}");
        let before = case
            .evidence
            .as_ref()
            .map_or(Value::Null, |_| case.observation(machine));
        let (child, reached) = gate.hold(command);
        Self {
            gate,
            case,
            machine,
            child: Some(child),
            reached,
            argv,
            before,
        }
    }

    fn finish(mut self, case: &Scenario, machine: &Machine) -> Output {
        let output = self.gate.release(self.child.take().expect("held child"));
        case.record((machine, &self.argv), &self.before, &output);
        assert!(
            self.reached,
            "native boundary not reached: {}",
            stderr_of(&output)
        );
        output
    }
}

impl Drop for Boundary<'_> {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            let _ = std::fs::write(self.gate.file(), "");
            if let Ok(output) = child.wait_with_output() {
                self.case
                    .record((self.machine, &self.argv), &self.before, &output);
            }
        }
    }
}

impl Gate {
    fn on_jj(pattern: &str, after: bool) -> Self {
        let gate = Self::holding("__no_git_command__");
        let call = if after {
            format!(
                "'{}' \"$@\"\nresult=$?\n[ $result -eq 0 ] || exit $result\n",
                on_path("jj").display()
            )
        } else {
            String::new()
        };
        let continuation = if after {
            "exit 0".to_owned()
        } else {
            format!("exec '{}' \"$@\"", on_path("jj").display())
        };
        executable(
            &gate.root.path().join("bin/jj"),
            &format!(
                "#!/bin/sh\ncase \" $* \" in\n{pattern})\n{call}\nprintf '%s\\n' \"$@\" > '{}'/jj.argv\n: > \"$LAB_PUSH_GATE.waiting\"\ni=0\nwhile [ ! -e \"$LAB_PUSH_GATE\" ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done\n{continuation};;\nesac\nexec '{}' \"$@\"\n",
                gate.root.path().display(),
                on_path("jj").display()
            ),
        );
        gate
    }

    fn assert_no_compensation(&self, case: &Scenario, machine: &Machine, before: &[String]) {
        let trace = std::fs::read_to_string(self.root.path().join("git.argv"))
            .expect("git push trace exists");
        assert!(
            trace.contains("refs/knives-claims/"),
            "no claim-changing push was traced: {trace}"
        );
        assert!(
            !trace
                .lines()
                .any(|arg| arg.starts_with(":refs/knives-claims/") || arg == "--delete"),
            "resume attempted claim deletion: {trace}"
        );
        let target = format!(":{}", claim_ref(BRANCH));
        assert_eq!(
            trace.lines().filter(|arg| arg.ends_with(&target)).count(),
            1,
            "resume attempted a second target-claim write: {trace}"
        );
        for path in machine.written_since(before) {
            assert_ne!(
                machine.recorded(&path).get("claim_change"),
                Some("released")
            );
        }
        if let Some(root) = &case.evidence {
            std::fs::copy(self.root.path().join("git.argv"), root.join("git.argv"))
                .expect("retain push trace");
            std::fs::copy(self.root.path().join("jj.argv"), root.join("jj.argv"))
                .expect("retain creation trace");
        }
    }
}

pub(super) fn gr01(variant: SourceCase) {
    let case = if matches!(
        variant,
        SourceCase::OriginTip
            | SourceCase::PublishTip
            | SourceCase::NewMemberReleaseBase
            | SourceCase::NewMemberTrunk
    ) {
        Scenario::new()
    } else {
        Scenario::held()
    };
    let one = &case.shared.one;
    let mut publishing = None;
    let parent = match variant {
        SourceCase::OriginTip | SourceCase::PublishTip => {
            case.shared
                .lab
                .branch(BRANCH, "member.txt", "remote-only member\n");
            let parent = tip(&case);
            if variant == SourceCase::OriginTip {
                case.shared.lab.push_branch(BRANCH);
            } else {
                let (root, remote) = lab::bare_remote();
                lab::jj(
                    &one.checkout,
                    [
                        "git",
                        "remote",
                        "add",
                        "release",
                        remote.to_str().expect("utf-8"),
                    ],
                );
                lab::jj(
                    &one.checkout,
                    ["git", "push", "--remote", "release", "--bookmark", BRANCH],
                );
                std::fs::write(
                    one.home.path().join("repos.toml"),
                    format!(
                        "{}release = {:?}\n",
                        registry(true),
                        remote.to_str().expect("utf-8")
                    ),
                )
                .expect("configure publish remote");
                publishing = Some(root);
            }
            lab::jj(&one.checkout, ["bookmark", "forget", BRANCH]);
            assert_eq!(
                case.shared
                    .lab
                    .revision(&one.checkout, &format!("present({BRANCH})"), "commit_id"),
                ""
            );
            case.publish(&toml::from_str(CLAIM_RECORD).expect("native record"));
            parent
        }
        SourceCase::NewMemberReleaseBase => {
            case.shared.lab.branch("feat/alpha", "alpha.txt", "alpha\n");
            case.shared.lab.branch("feat/beta", "beta.txt", "beta\n");
            case.shared
                .lab
                .octopus("release/2026-08-04", "feat/alpha", "feat/beta");
            let base = case
                .shared
                .lab
                .revision(&one.checkout, "main@origin", "commit_id");
            case.shared.lab.advance_upstream("new upstream trunk\n");
            assert_ne!(
                base,
                case.shared
                    .lab
                    .revision(&one.checkout, "main@upstream", "commit_id")
            );
            case.publish(&toml::from_str(CLAIM_RECORD).expect("native record"));
            base
        }
        SourceCase::NewMemberTrunk => {
            case.shared.lab.advance_upstream("new upstream trunk\n");
            case.publish(&toml::from_str(CLAIM_RECORD).expect("native record"));
            case.shared
                .lab
                .revision(&one.checkout, "main@upstream", "commit_id")
        }
        SourceCase::DivergentTip => {
            case.shared.lab.rewrite_in_both_clones(BRANCH);
            String::new()
        }
        _ => tip(&case),
    };
    if variant == SourceCase::NewerBeforeRead {
        let mut record = case.shared.claim(BRANCH).expect("held").record;
        record.insert("why".to_owned(), "newer same-owner reason".into());
        record.insert("started".to_owned(), "2026-12-01T01:02:03Z".into());
        case.publish(&record);
    } else if variant == SourceCase::LegacyPlaceAbsent {
        let mut record = case.shared.claim(BRANCH).expect("held").record;
        record.remove("place");
        record.remove("boot");
        case.publish(&record);
    } else if variant == SourceCase::FetchFailure {
        lab::jj(
            &one.checkout,
            [
                "git",
                "remote",
                "set-url",
                "origin",
                "/nonexistent-owned-resume-source.git",
            ],
        );
    }
    let before = case.shared.claim(BRANCH).expect("readable native claim");
    let unchanged = Unchanged::read(&case, one);
    let output = case.resume(one, false);
    if matches!(variant, SourceCase::DivergentTip | SourceCase::FetchFailure) {
        status(
            &output,
            if variant == SourceCase::DivergentTip {
                2
            } else {
                3
            },
        );
        unchanged.assert(&case, one);
        assert!(!one.workspace(BRANCH).exists());
        let diagnostic = if variant == SourceCase::DivergentTip {
            "divergent"
        } else {
            "/nonexistent-owned-resume-source.git"
        };
        assert!(
            stderr_of(&output).contains(diagnostic),
            "{}",
            stderr_of(&output)
        );
    } else {
        status(&output, 0);
        case.assert_rebuilt(one, &before, (&parent, before.get("why")));
        assert_eq!(source_refs(one), unchanged.source);
    }
    drop(publishing);
}

pub(super) fn gr02(stale_copy: bool) {
    let case = Scenario::held();
    let two = case.shared.two();
    let mut record = case.shared.claim(BRANCH).expect("held").record;
    record.insert("place".to_owned(), "deleted-pod 1".into());
    let before = case.publish(&record);
    assert_ne!(before.get("place"), knives::liveness::this_place());
    assert_ne!(before.get("machine"), two.name);
    if stale_copy {
        let mut copy = case.shared.one.claim(BRANCH);
        copy["owner"] = "obsolete-owner".into();
        copy["ledger_commit"] = "0000000000000000000000000000000000000000".into();
        let state = serde_json::json!({"claims": {format!("{FORK}/{BRANCH}"): copy}});
        std::fs::write(two.home.path().join("state.json"), state.to_string())
            .expect("stale saved copy");
    } else {
        assert_eq!(two.claim(BRANCH), Value::Null);
    }
    let parent = case
        .shared
        .lab
        .revision(&case.shared.one.checkout, BRANCH, "commit_id");
    case.shared.lab.push_branch(BRANCH);
    let output = case.run(
        &two,
        &mut two.command(
            OWNER,
            &[START, &["--why", "continue from this place"]].concat(),
        ),
    );
    status(&output, 0);
    case.assert_rebuilt(&two, &before, (&parent, "continue from this place"));
    let finished = case.run(
        &two,
        &mut two.command(OWNER, &["--text", "finish", BRANCH, "--repo", "demo"]),
    );
    status(&finished, 0);
    assert!(case.shared.claim(BRANCH).is_none());
    assert_eq!(two.claim(BRANCH), Value::Null);
    assert!(!two.workspace(BRANCH).exists());
}

pub(super) fn gr03(wrong_kind: bool) {
    let case = Scenario::held();
    let one = &case.shared.one;
    let mut record = case.shared.claim(BRANCH).expect("held").record;
    record.insert(
        if wrong_kind { "kind" } else { "owner" }.to_owned(),
        if wrong_kind {
            "os-user"
        } else {
            "someone-else"
        }
        .into(),
    );
    case.publish(&record);
    lose_claims(one.home.path());
    let before = Unchanged::read(&case, one);
    status(&case.resume(one, false), 2);
    before.assert(&case, one);
    assert!(!one.workspace(BRANCH).exists());
}

pub(super) fn lease_race(winner: &str, reason: bool) {
    let case = Scenario::held();
    let one = &case.shared.one;
    lose_claims(one.home.path());
    let before = Unchanged::read(&case, one);
    let gate = Gate::new();
    let held = Boundary::hold(&gate, &case, one, &mut Scenario::command(one, reason));
    if winner == "released" {
        assert!(
            git_in(
                &case.shared.remote,
                &["update-ref", "-d", &claim_ref(BRANCH)]
            )
            .is_some()
        );
    } else {
        let mut record = case.shared.claim(BRANCH).expect("old claim").record;
        record.insert("owner".to_owned(), winner.into());
        record.insert("why".to_owned(), "intervening writer".into());
        case.publish(&record);
    }
    let winner_commit = git_in(
        &case.shared.remote,
        &["rev-parse", "--verify", "--quiet", &claim_ref(BRANCH)],
    );
    let output = held.finish(&case, one);
    status(&output, if winner == "owner-two" { 2 } else { 3 });
    assert_eq!(
        git_in(
            &case.shared.remote,
            &["rev-parse", "--verify", "--quiet", &claim_ref(BRANCH)]
        ),
        winner_commit
    );
    assert_eq!(state_bytes(one), before.state);
    assert_eq!(one.machine_ref(), before.machine_ref);
    assert_eq!(case.shared.listed(one.name), before.entries);
    assert_eq!(source_refs(one), before.source);
    assert_eq!(registration(one), before.registration);
    assert!(!one.workspace(BRANCH).exists());
    let stderr = stderr_of(&output);
    if winner == OWNER {
        assert!(stderr.contains(&format!("knives start {BRANCH}")));
        assert!(!stderr.contains("--force"));
    }
}

pub(super) fn gr07() {
    let case = Scenario::new();
    let one = &case.shared.one;
    let mut command =
        lab::knives_command(&one.checkout, one.home.path(), &one.scan, &with_reason());
    assert!(command.get_envs().all(|(key, _)| !matches!(
        key.to_str(),
        Some(
            "KNIVES_OWNER"
                | "PI_SESSION_ID"
                | "OMP_SESSION_ID"
                | "CLAUDE_CODE_SESSION_ID"
                | "CODEX_THREAD_ID"
        )
    )));
    let caller = Command::new("id")
        .arg("-un")
        .output()
        .expect("resolve anonymous OS user");
    status(&caller, 0);
    command.env("USER", stdout_of(&caller).trim());
    let output = case.run(one, &mut command);
    status(&output, 0);
    let held = case.shared.claim(BRANCH).expect("anonymous Take claim");
    assert_eq!(held.get("owner"), stdout_of(&caller).trim());
    assert_eq!(held.get("kind"), "os-user");
    let path = format!("{FORK}/{}", held.get("entry"));
    assert_eq!(
        Recorded::parse(&case.shared.on_remote(one.name, &path)).get("claim_change"),
        Some("claimed")
    );
    let parent = case
        .shared
        .lab
        .revision(&one.checkout, "main@upstream", "commit_id");
    valid_workspace(&case.shared.lab, one, &one.workspace(BRANCH), &parent);
    assert_eq!(one.claim(BRANCH)["ledger_commit"], held.commit);
}

pub(super) fn gr08(variant: RecordCase) {
    let case = Scenario::held();
    let one = &case.shared.one;
    lose_claims(one.home.path());
    let mut contents = CLAIM_RECORD.to_owned();
    let (path, size) = match variant {
        RecordCase::RecordAbsent => ("other.txt", None),
        RecordCase::RecordEmpty => {
            contents.clear();
            ("claim.toml", None)
        }
        RecordCase::RecordMalformed => {
            "owner = [".clone_into(&mut contents);
            ("claim.toml", None)
        }
        RecordCase::WrongType => {
            contents = contents.replace("owner = \"owner-one\"", "owner = 3");
            ("claim.toml", None)
        }
        RecordCase::Bytes65535 => ("claim.toml", Some(65_535)),
        RecordCase::Bytes65536 => ("claim.toml", Some(65_536)),
        RecordCase::Bytes65537 => ("claim.toml", Some(65_537)),
    };
    if let Some(bytes) = size {
        contents.push('#');
        contents.push_str(&"x".repeat(bytes - contents.len() - 1));
        contents.push('\n');
        assert_eq!(contents.len(), bytes);
        let _: toml::Table = toml::from_str(&contents).expect("padding is legal TOML");
    }
    push_file(&case.shared.remote, &claim_ref(BRANCH), path, &contents);
    let before = Unchanged::read(&case, one);
    let output = case.resume(one, false);
    if matches!(variant, RecordCase::Bytes65535 | RecordCase::Bytes65536) {
        status(&output, 0);
        let old = Held {
            commit: before.claim.expect("held commit"),
            record: toml::from_str(CLAIM_RECORD).expect("claim"),
        };
        case.assert_rebuilt(one, &old, (&tip(&case), "port it"));
    } else {
        status(&output, 2);
        before.assert(&case, one);
        assert!(!one.workspace(BRANCH).exists());
        assert!(
            stderr_of(&output).contains(before.claim.as_deref().expect("unreadable held commit"))
        );
    }
}

pub(super) fn gr09(join: bool) {
    let case = Scenario::held();
    let one = &case.shared.one;
    lose_claims(one.home.path());
    let before = Unchanged::read(&case, one);
    let gate = Gate::holding("__never__");
    executable(
        &gate.root.path().join("bin/git"),
        &format!(
            "#!/bin/sh\ncase \" $* \" in *\" ls-remote \"*) echo 'synthetic remote read failure' >&2; exit 1;; esac\nexec '{}' \"$@\"\n",
            on_path("git").display()
        ),
    );
    if join {
        std::fs::write(
            one.home.path().join("repos.toml"),
            registry(true).replace(LEDGER, "acme/unjoined"),
        )
        .expect("name a ledger needing a join");
    }
    let mut command = Scenario::command(one, false);
    command.env("PATH", &gate.path);
    let output = case.run(one, &mut command);
    status(&output, 3);
    before.assert(&case, one);
    assert!(stderr_of(&output).contains("synthetic remote read failure"));
    assert!(!one.workspace(BRANCH).exists());
    if join {
        assert!(
            !one.home
                .path()
                .join("ledger-repositories/acme--unjoined.git")
                .exists()
        );
    }
}

struct RestoreMode(PathBuf);

impl Drop for RestoreMode {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
    }
}

pub(super) fn gr10(variant: ReadFault) {
    let case = Scenario::held();
    let one = &case.shared.one;
    let path = if variant == ReadFault::LedgerUnreadable {
        one.root().join(FORK)
    } else {
        one.home.path().join("state.json")
    };
    let prior_state = state_bytes(one);
    let source = source_refs(one);
    let registered = registration(one);
    let worktree_before = worktrees(one);
    let prior_entries: Vec<_> = one
        .entries()
        .into_iter()
        .map(|name| {
            let bytes = std::fs::read(one.root().join(&name)).expect("prior ledger entry bytes");
            (name, bytes)
        })
        .collect();
    let mut restore = None;
    if variant == ReadFault::StateMalformed {
        std::fs::write(&path, b"{broken state").expect("malformed state");
    } else {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).expect("deny read");
        restore = Some(RestoreMode(path.clone()));
        let error = if variant == ReadFault::LedgerUnreadable {
            std::fs::read_dir(&path).expect_err("external runner must be unprivileged")
        } else {
            std::fs::read(&path).expect_err("external runner must be unprivileged")
        };
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }
    let remote_before = git_in(&case.shared.remote, &["show-ref"]);
    let output = case.resume(one, false);
    status(&output, 3);
    assert!(stderr_of(&output).contains(&path.display().to_string()));
    assert_eq!(git_in(&case.shared.remote, &["show-ref"]), remote_before);
    assert!(!one.workspace(BRANCH).exists());
    if variant == ReadFault::StateMalformed {
        assert_eq!(
            std::fs::read(&path).expect("retained state"),
            b"{broken state"
        );
    } else {
        assert_eq!(
            std::fs::metadata(&path)
                .expect("retained input")
                .permissions()
                .mode()
                & 0o777,
            0
        );
    }
    drop(restore);
    assert_eq!(source_refs(one), source);
    assert_eq!(registration(one), registered);
    assert_eq!(worktrees(one), worktree_before);
    if variant != ReadFault::StateMalformed {
        assert_eq!(state_bytes(one), prior_state);
        for (name, bytes) in prior_entries {
            assert_eq!(
                std::fs::read(one.root().join(name)).expect("retained ledger input"),
                bytes
            );
        }
    }
}

pub(super) fn gr11(equal: bool) {
    let case = Scenario::held();
    let one = &case.shared.one;
    lose_claims(one.home.path());
    let caller = Command::new("id").arg("-un").output().expect("OS owner");
    status(&caller, 0);
    let caller = stdout_of(&caller).trim().to_owned();
    let mut record = case.shared.claim(BRANCH).expect("held").record;
    record.insert("kind".to_owned(), "os-user".into());
    record.insert(
        "owner".to_owned(),
        if equal {
            caller.clone()
        } else {
            format!("{caller}-other")
        }
        .into(),
    );
    case.publish(&record);
    let before = Unchanged::read(&case, one);
    let output = case.run(
        one,
        lab::knives_command(&one.checkout, one.home.path(), &one.scan, START).env("USER", &caller),
    );
    status(&output, 2);
    before.assert(&case, one);
    assert!(!one.workspace(BRANCH).exists());
}

pub(super) fn gr12(shared: bool) {
    let case = Scenario::new();
    let one = &case.shared.one;
    if !shared {
        std::fs::write(one.home.path().join("repos.toml"), registry(false))
            .expect("unshared registry");
    }
    older_claim(one.home.path(), OWNER);
    let before = one.claim(BRANCH);
    let output = case.resume(one, false);
    status(&output, 0);
    assert_eq!(one.claim(BRANCH), before);
    assert!(case.shared.claim(BRANCH).is_none());
    assert!(!one.workspace(BRANCH).exists());
    let events = one.entries();
    assert_eq!(events.len(), 1);
    assert_eq!(
        one.recorded(&events[0]).get("claim_change"),
        Some("resumed")
    );
}

pub(super) fn gr13() {
    let case = Scenario::held();
    let one = &case.shared.one;
    older_claim(one.home.path(), "other-local-owner");
    let before = Unchanged::read(&case, one);
    status(&case.resume(one, false), 2);
    before.assert(&case, one);
    assert!(!one.workspace(BRANCH).exists());
}

fn occupant_bytes(path: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, path: &Path, result: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        let metadata = std::fs::symlink_metadata(path).expect("read occupant metadata");
        let relative = path
            .strip_prefix(root)
            .expect("occupant relative path")
            .to_owned();
        if metadata.file_type().is_symlink() {
            result.insert(
                relative,
                std::fs::read_link(path)
                    .expect("read link")
                    .as_os_str()
                    .as_encoded_bytes()
                    .to_vec(),
            );
        } else if metadata.is_dir() {
            result.insert(relative, Vec::new());
            for entry in std::fs::read_dir(path).expect("read occupant directory") {
                visit(root, &entry.expect("occupant entry").path(), result);
            }
        } else {
            result.insert(relative, std::fs::read(path).expect("read occupant bytes"));
        }
    }
    let mut result = std::collections::BTreeMap::new();
    visit(path, path, &mut result);
    result
}

pub(super) fn gr14(reason: bool) {
    let case = Scenario::held();
    let one = &case.shared.one;
    let parent = tip(&case);
    knives::jj::add_workspace(&one.checkout, NAME, &one.workspace(BRANCH), &parent)
        .expect("existing workspace");
    std::fs::write(
        one.workspace(BRANCH).join("unsaved.txt"),
        "valuable local work\n",
    )
    .expect("local work");
    lab::jj(&one.workspace(BRANCH), ["status"]);
    let wc = case
        .shared
        .lab
        .revision(&one.workspace(BRANCH), "@", "commit_id");
    let occupant = occupant_bytes(&one.workspace(BRANCH));
    let mut record = case.shared.claim(BRANCH).expect("held").record;
    record.insert("place".to_owned(), "original-place 1".into());
    let before = case.publish(&record);
    let mut command = if reason {
        one.command(
            OWNER,
            &[START, &["--why", "restate existing work"]].concat(),
        )
    } else {
        one.command(OWNER, START)
    };
    let output = case.run(one, &mut command);
    status(&output, 0);
    let after = case.shared.claim(BRANCH).expect("claim remains");
    for key in ["owner", "kind", "started", "place", "boot", "machine"] {
        assert_eq!(after.get(key), before.get(key));
    }
    if reason {
        assert_ne!(after.commit, before.commit);
        assert_eq!(after.get("why"), "restate existing work");
    } else {
        assert_eq!(after.commit, before.commit);
        assert_eq!(after.get("why"), before.get("why"));
    }
    assert_eq!(
        case.shared
            .lab
            .revision(&one.workspace(BRANCH), "@", "commit_id"),
        wc
    );
    assert_eq!(occupant_bytes(&one.workspace(BRANCH)), occupant);
    assert_eq!(registration(one), Some(one.workspace(BRANCH)));
    assert_eq!(one.claim(BRANCH)["ledger_commit"], after.commit);
}

pub(super) fn gr15(variant: Occupant) {
    let case = Scenario::held();
    let one = &case.shared.one;
    let destination = one.workspace(BRANCH);
    let foreign = if variant == Occupant::ForeignWorkspace {
        let foreign = Lab::new();
        lab::jj_workspace_add(&foreign.work, NAME, &destination);
        Some(foreign)
    } else {
        if variant == Occupant::WrongNameWorkspace {
            lab::jj_workspace_add(&one.checkout, "not-the-member", &destination);
        } else if variant == Occupant::RegularFile {
            std::fs::write(&destination, "occupied regular file\n").expect("occupied destination");
        } else {
            std::fs::create_dir_all(&destination).expect("occupied directory");
        }
        None
    };
    if variant != Occupant::RegularFile {
        std::fs::write(
            destination.join("keep.txt"),
            "must not be adopted or deleted\n",
        )
        .expect("occupant file");
    }
    let occupant = occupant_bytes(&destination);
    let before = case.shared.claim(BRANCH).expect("held");
    let source = source_refs(one);
    let registrations = worktrees(one);
    let output = case.resume(one, false);
    status(&output, 0);
    let after = case.shared.claim(BRANCH).expect("held");
    assert_eq!(after.commit, before.commit);
    assert_eq!(after.record, before.record);
    assert_eq!(occupant_bytes(&destination), occupant);
    assert_eq!(worktrees(one), registrations);
    assert_eq!(source_refs(one), source);
    assert_eq!(one.claim(BRANCH)["ledger_commit"], before.commit);
    drop(foreign);
}

fn set_root(machine: &Machine, root: &Path) {
    std::fs::write(
        machine.home.path().join("repos.toml"),
        format!(
            "{}workspaces = {:?}\n",
            registry(true),
            root.to_str().expect("utf-8")
        ),
    )
    .expect("configure workspace root");
}

pub(super) fn gr16(variant: MetadataFault) {
    let case = Scenario::held();
    let one = &case.shared.one;
    let mut destination = one.workspace(BRANCH);
    let mut restore = None;
    let protected = one.scan.join("metadata-protected");
    if variant == MetadataFault::PermissionDenied {
        std::fs::create_dir(&protected).expect("private parent");
        std::fs::write(protected.join("keep.txt"), "protected occupant\n").expect("protected work");
        set_root(one, &protected);
        destination = protected.join(NAME);
        std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o0))
            .expect("deny traversal");
        restore = Some(RestoreMode(protected.clone()));
        assert_eq!(
            std::fs::symlink_metadata(&destination)
                .expect_err("EACCES must bind")
                .raw_os_error(),
            Some(13)
        );
    } else if variant == MetadataFault::NotADirectory {
        std::fs::write(&protected, "parent is a file\n").expect("ENOTDIR parent");
        set_root(one, &protected);
        destination = protected.join(NAME);
        assert_eq!(
            std::fs::symlink_metadata(&destination)
                .expect_err("ENOTDIR fixture")
                .raw_os_error(),
            Some(20)
        );
    } else if variant == MetadataFault::SymlinkLoop {
        std::os::unix::fs::symlink(&destination, &destination).expect("loop symlink");
        assert_eq!(
            std::fs::metadata(&destination)
                .expect_err("ELOOP fixture")
                .raw_os_error(),
            Some(40)
        );
    } else if variant == MetadataFault::DanglingSymlink {
        std::os::unix::fs::symlink(one.scan.join("nonexistent-link-target"), &destination)
            .expect("dangling symlink");
        assert!(
            std::fs::symlink_metadata(&destination)
                .expect("occupied symlink")
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::metadata(&destination)
                .expect_err("dangling target")
                .kind(),
            std::io::ErrorKind::NotFound
        );
    }
    let before = Unchanged::read(&case, one);
    let output = if variant == MetadataFault::RacedFile {
        let gate = Gate::on_jj("*\" git fetch \"*", false);
        let held = Boundary::hold(&gate, &case, one, &mut Scenario::command(one, false));
        std::fs::write(&destination, "raced occupant\n")
            .expect("race a file before preparation finishes");
        held.finish(&case, one)
    } else {
        case.resume(one, false)
    };
    status(&output, 3);
    before.assert(&case, one);
    let stderr = stderr_of(&output).to_lowercase();
    match variant {
        MetadataFault::PermissionDenied => {
            assert!(stderr.contains("permission denied"), "{stderr}");
            drop(restore);
            assert_eq!(
                std::fs::read_to_string(protected.join("keep.txt")).expect("retained private work"),
                "protected occupant\n"
            );
            assert!(!destination.exists());
        }
        MetadataFault::NotADirectory => {
            assert!(stderr.contains("not a directory"), "{stderr}");
            assert_eq!(
                std::fs::read_to_string(protected).expect("retained parent"),
                "parent is a file\n"
            );
        }
        MetadataFault::RacedFile => assert_eq!(
            std::fs::read_to_string(destination).expect("retained raced file"),
            "raced occupant\n"
        ),
        MetadataFault::SymlinkLoop => {
            assert!(
                stderr.contains("too many levels") || stderr.contains("loop"),
                "{stderr}"
            );
            assert_eq!(
                std::fs::read_link(&destination).expect("retained loop"),
                destination
            );
        }
        MetadataFault::DanglingSymlink => assert_eq!(
            std::fs::read_link(destination).expect("retained dangling link"),
            one.scan.join("nonexistent-link-target")
        ),
    }
}

pub(super) fn gr17() {
    let case = Scenario::held();
    let one = &case.shared.one;
    let old_root = one.scan.join("recorded-root");
    std::fs::create_dir(&old_root).expect("old workspace root");
    let destination = old_root.join(NAME);
    let parent = tip(&case);
    knives::jj::add_workspace(&one.checkout, NAME, &destination, &parent)
        .expect("record old-root workspace");
    std::fs::write(destination.join("keep.txt"), "old root work\n").expect("work at recorded root");
    lab::jj(&destination, ["status"]);
    let wc = case.shared.lab.revision(&destination, "@", "commit_id");
    let files = occupant_bytes(&destination);
    let new_root = one.scan.join("new-configured-root");
    set_root(one, &new_root);
    let before = case.shared.claim(BRANCH).expect("claim");
    status(&case.resume(one, false), 0);
    assert_eq!(
        case.shared.claim(BRANCH).expect("claim").commit,
        before.commit
    );
    assert_eq!(registration(one), Some(destination.clone()));
    assert_eq!(case.shared.lab.revision(&destination, "@", "commit_id"), wc);
    assert_eq!(occupant_bytes(&destination), files);
    assert!(!new_root.join(NAME).exists());
}

pub(super) fn gr18(variant: RegistrationCase) {
    let case = Scenario::held();
    let one = &case.shared.one;
    let parent = tip(&case);
    let destination = one.workspace(BRANCH);
    knives::jj::add_workspace(&one.checkout, NAME, &destination, &parent)
        .expect("workspace to vanish");
    let _ = git_at(
        &one.checkout,
        &["worktree", "unlock", destination.to_str().expect("utf-8")],
    );
    if variant == RegistrationCase::LockedGit {
        status(
            &git_at(
                &one.checkout,
                &[
                    "worktree",
                    "lock",
                    "--reason",
                    "synthetic old workspace",
                    destination.to_str().expect("utf-8"),
                ],
            ),
            0,
        );
    }
    std::fs::remove_dir_all(&destination).expect("delete workspace leaving registrations");
    if variant != RegistrationCase::JjRegistration {
        knives::jj::forget_workspace(&one.checkout, NAME).expect("leave only Git registration");
    }
    let before = case.shared.claim(BRANCH).expect("claim");
    let stale = worktrees(one);
    assert!(
        stale.contains(destination.to_str().expect("utf-8")),
        "stale Git registration required: {stale}"
    );
    if variant == RegistrationCase::PrunableGit {
        assert!(stale.contains("prunable"), "{stale}");
    }
    if variant == RegistrationCase::LockedGit {
        assert!(stale.contains("locked synthetic old workspace"), "{stale}");
    }
    let fallback = one.scan.join("different-workspace-root").join(NAME);
    if variant == RegistrationCase::JjRegistration {
        assert_ne!(fallback, destination);
        set_root(one, fallback.parent().expect("configured workspace root"));
        for path in [&destination, &fallback] {
            assert_eq!(
                std::fs::symlink_metadata(path)
                    .expect_err("both destinations must be absent")
                    .kind(),
                std::io::ErrorKind::NotFound
            );
        }
    }
    let source = source_refs(one);
    let gate = Gate::new();
    let held = Boundary::hold(&gate, &case, one, &mut Scenario::command(one, false));
    assert_eq!(
        worktrees(one),
        stale,
        "preparation cleared registration before publication"
    );
    assert_eq!(
        registration(one).is_some(),
        variant == RegistrationCase::JjRegistration
    );
    assert_eq!(
        case.shared.claim(BRANCH).expect("claim before push").commit,
        before.commit
    );
    case.phase(one, "before-publication");
    status(&held.finish(&case, one), 0);
    case.assert_rebuilt(one, &before, (&parent, before.get("why")));
    assert_eq!(source_refs(one), source);
    if variant == RegistrationCase::JjRegistration {
        assert_eq!(
            std::fs::symlink_metadata(&fallback)
                .expect_err("configured fallback must stay absent")
                .kind(),
            std::io::ErrorKind::NotFound
        );
    }
}

pub(super) fn gr19(after_publication: bool) {
    let case = Scenario::held();
    let one = &case.shared.one;
    let before = case.shared.claim(BRANCH).expect("claim");
    let saved = state_bytes(one);
    let parent = tip(&case);
    let gate = Gate::on_jj(
        if after_publication {
            "*\" workspace add \"*"
        } else {
            "*\" git fetch \"*"
        },
        false,
    );
    let held = Boundary::hold(&gate, &case, one, &mut Scenario::command(one, false));
    let landed = if after_publication {
        Some(landed_resume(&case.shared, one, &before, before.get("why")))
    } else {
        None
    };
    let elsewhere = one.scan.join("another-live-root");
    lab::jj_workspace_add(&one.checkout, NAME, &elsewhere);
    std::fs::write(
        elsewhere.join("keep.txt"),
        "live workspace from another writer\n",
    )
    .expect("live work");
    lab::jj(&elsewhere, ["status"]);
    let wc = case.shared.lab.revision(&elsewhere, "@", "commit_id");
    let output = held.finish(&case, one);
    status(&output, 3);
    assert_eq!(registration(one), Some(elsewhere.clone()));
    assert_eq!(
        std::fs::read_to_string(elsewhere.join("keep.txt")).expect("retained live work"),
        "live workspace from another writer\n"
    );
    assert_eq!(case.shared.lab.revision(&elsewhere, "@", "commit_id"), wc);
    assert!(!one.workspace(BRANCH).exists());
    assert_eq!(state_bytes(one), saved);
    assert_eq!(
        case.shared.claim(BRANCH).expect("claim").commit,
        landed.as_ref().unwrap_or(&before).commit
    );
    assert_eq!(
        case.shared.lab.revision(&one.checkout, BRANCH, "commit_id"),
        parent
    );
}

fn native_ready<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        std::thread::yield_now();
    }
}

pub(super) fn gr19_forget_replacement() {
    use jj_lib::workspace_store::WorkspaceStore as _;

    let case = Scenario::held();
    let one = &case.shared.one;
    let destination = one.workspace(BRANCH);
    let parent = tip(&case);
    knives::jj::add_workspace(&one.checkout, NAME, &destination, &parent)
        .expect("register stale workspace A");
    std::fs::remove_dir_all(&destination).expect("vanish A without forgetting its registration");
    assert_eq!(registration(one), Some(destination.clone()));
    let replacement = one.scan.join("live-replacement");
    let temporary = jj_lib::ref_name::WorkspaceName::new("replacement-pending");
    let target = jj_lib::ref_name::WorkspaceName::new(NAME);
    lab::jj_workspace_add(&one.checkout, temporary.as_str(), &replacement);
    std::fs::write(replacement.join("keep.txt"), "live replacement work\n")
        .expect("write B's real work");
    lab::jj(&replacement, ["status"]);
    let wc = case.shared.lab.revision(&replacement, "@", "commit_id");
    let before = case.shared.claim(BRANCH).expect("owned claim");
    let saved = state_bytes(one);
    let source = source_refs(one);
    let entries = one.entries();
    let settings = jj_lib::settings::UserSettings::from_config_and_home_dir(
        jj_lib::config::StackedConfig::with_defaults(),
        None,
    )
    .expect("native fixture settings");
    let repo_dir = one.checkout.join(".jj/repo");
    let factories = jj_lib::default_backend_factories::default_backend_factories();
    let loader = factories
        .load_repo(&settings, &repo_dir)
        .expect("load native fixture repository");
    let mut workspace = jj_lib::default_backend_factories::default_workspace_loader_factory()
        .create(&replacement)
        .expect("find live B")
        .load(
            &settings,
            &factories,
            &jj_lib::default_backend_factories::default_working_copy_factories(),
        )
        .expect("load live B");
    let gate = Gate::new();
    let mut held = Boundary::hold(&gate, &case, one, &mut Scenario::command(one, false));
    let mut working_copy =
        native_ready(workspace.start_working_copy_mutation()).expect("lock B's working copy");
    let heads = loader.op_heads_store();
    let head_lock = native_ready(heads.lock()).expect("hold the real native head lock");
    let lock_path = repo_dir.join("op_heads/heads/lock");
    std::fs::write(&lock_path, b"fixture holds the native lock\n").expect("mark held lock");
    std::fs::write(gate.file(), "").expect("allow claim publication");
    // Native FileLock creates/truncates before flock. This witnesses the real
    // cleanup waiter; cargo test --test shared_claims owned_shared_resume_gr19_forget_replacement -- --exact.
    let deadline = Instant::now() + Duration::from_secs(60);
    while std::fs::metadata(&lock_path)
        .expect("held native lock")
        .len()
        != 0
    {
        assert!(
            held.child
                .as_mut()
                .expect("held CLI")
                .try_wait()
                .expect("read CLI exit")
                .is_none(),
            "CLI exited before attempting conditional removal"
        );
        assert!(
            Instant::now() < deadline,
            "native forget boundary not reached"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let landed = landed_resume(&case.shared, one, &before, before.get("why"));
    case.phase(one, "native-forget-boundary");
    let old_heads = native_ready(heads.get_op_heads()).expect("read locked heads");
    assert_eq!(old_heads.len(), 1, "fixture requires a sole native head");
    let operation =
        native_ready(loader.load_operation(&old_heads[0])).expect("read current native operation");
    let repo = native_ready(loader.load_at(&operation)).expect("read current native view");
    let replacement_commit = repo
        .view()
        .get_wc_commit_id(temporary)
        .expect("registered live B")
        .clone();
    assert_eq!(replacement_commit.to_string(), wc);
    let mut transaction = repo.start_transaction();
    native_ready(transaction.repo_mut().remove_workspace(target)).expect("replace stale A");
    transaction
        .repo_mut()
        .rename_workspace(temporary, target.to_owned())
        .expect("register B under A's name");
    working_copy.locked_wc().rename_workspace(target.to_owned());
    let store = jj_lib::simple_workspace_store::SimpleWorkspaceStore::load(
        &repo_dir.join("workspace_store"),
    )
    .expect("load real native path store");
    store
        .forget(&[target])
        .expect("remove the stale A path record");
    store
        .rename(temporary, target)
        .expect("record B at the target name");
    native_ready(transaction.repo_mut().rebase_descendants()).expect("finish native rewrites");
    let written = native_ready(transaction.write("replace stale workspace with live B"))
        .expect("write native replacement")
        .leave_unpublished();
    native_ready(heads.update_op_heads(&old_heads, written.op_id()))
        .expect("publish B under the held native lock");
    native_ready(working_copy.finish(written.op_id().clone())).expect("finish B's native metadata");
    assert_eq!(registration(one), Some(replacement.clone()));
    let protected = occupant_bytes(&replacement);
    case.phase(one, "live-replacement-before-forget");
    drop(head_lock);
    let output = held.finish(&case, one);
    status(&output, 3);
    assert_eq!(registration(one), Some(replacement.clone()));
    assert_eq!(occupant_bytes(&replacement), protected);
    assert_eq!(case.shared.lab.revision(&replacement, "@", "commit_id"), wc);
    assert_eq!(
        std::fs::symlink_metadata(&destination)
            .expect_err("A must remain absent")
            .kind(),
        std::io::ErrorKind::NotFound
    );
    let final_claim = case.shared.claim(BRANCH).expect("retained resumed claim");
    assert_eq!(final_claim.commit, landed.commit);
    assert_eq!(final_claim.record, landed.record);
    assert_eq!(state_bytes(one), saved);
    assert_eq!(source_refs(one), source);
    let trace =
        std::fs::read_to_string(gate.root.path().join("git.argv")).expect("native push trace");
    assert!(
        !trace
            .lines()
            .any(|arg| arg.starts_with(":refs/knives-claims/"))
    );
    let target_ref = format!(":{}", claim_ref(BRANCH));
    assert_eq!(
        trace
            .lines()
            .filter(|arg| arg.ends_with(&target_ref))
            .count(),
        1
    );
    assert!(
        one.written_since(&entries)
            .iter()
            .all(|entry| { one.recorded(entry).get("claim_change") != Some("released") })
    );
}

pub(super) fn gr20(restore_failure: bool) {
    let case = Scenario::held();
    let one = &case.shared.one;
    let before = Unchanged::read(&case, one);
    let gate = Gate::holding("__never__");
    let marker = gate.root.path().join("refuse-restore");
    if restore_failure {
        case.shared.hook(
            "pre-receive",
            &format!(
                "#!/bin/sh\n: > '{}'\necho 'push refused by the test' >&2\nexit 1\n",
                marker.display()
            ),
        );
    } else {
        case.shared.hook("pre-receive", REFUSE);
    }
    let mut command = Scenario::command(one, true);
    command
        .env("PATH", &gate.path)
        .env("LAB_GIT_TRACE", gate.root.path().join("git.argv"));
    if restore_failure {
        command.env("LAB_FAIL_RESTORE", &marker);
    }
    let output = case.run(one, &mut command);
    status(&output, 3);
    assert_eq!(
        case.shared.claim(BRANCH).expect("original claim").commit,
        before.claim.expect("held")
    );
    assert_eq!(state_bytes(one), before.state);
    assert_eq!(registration(one), before.registration);
    assert!(!one.workspace(BRANCH).exists());
    assert_eq!(source_refs(one), before.source);
    if restore_failure {
        assert!(marker.exists(), "refusal did not reach restoration fault");
        assert_ne!(one.machine_ref(), before.machine_ref);
        let new = one.written_since(&before.entries);
        assert!(
            new.iter()
                .any(|path| one.recorded(path).get("claim_change") == Some("resumed"))
        );
        assert!(
            stderr_of(&output).contains("restor"),
            "{}",
            stderr_of(&output)
        );
        assert!(
            stderr_of(&output).contains("unknown"),
            "{}",
            stderr_of(&output)
        );
    } else {
        assert!(stderr_of(&output).contains("push refused by the test"));
        assert_eq!(one.machine_ref(), before.machine_ref);
        assert_eq!(one.entries(), before.entries);
        assert_eq!(case.shared.listed(one.name), before.entries);
    }
}

pub(super) fn gr21() {
    let case = Scenario::held();
    let one = &case.shared.one;
    let before = Unchanged::read(&case, one);
    let hung_up = case.shared.hang_up("pre-receive", "");
    let output = case.resume(one, true);
    status(&output, 3);
    assert!(
        hung_up.exists(),
        "remote receive-pack fault was not reached"
    );
    assert_eq!(
        case.shared
            .claim(BRANCH)
            .expect("remote original claim")
            .commit,
        before.claim.expect("claim")
    );
    assert_eq!(state_bytes(one), before.state);
    assert!(!one.workspace(BRANCH).exists());
    assert_ne!(one.machine_ref(), before.machine_ref);
    let pending = one.written_since(&before.entries);
    assert!(
        pending
            .iter()
            .any(|path| one.recorded(path).get("claim_change") == Some("resumed"))
    );
    assert!(
        stderr_of(&output).contains("unknown"),
        "{}",
        stderr_of(&output)
    );
    assert_eq!(source_refs(one), before.source);
}

pub(super) fn gr22() {
    let case = Scenario::held();
    let one = &case.shared.one;
    let before = case.shared.claim(BRANCH).expect("claim");
    let parent = tip(&case);
    let source = source_refs(one);
    let hung_up = case.shared.hang_up(
        "reference-transaction",
        "[ \"$1\" = committed ] || exit 0\n",
    );
    let output = case.resume(one, false);
    status(&output, 0);
    assert!(
        hung_up.exists(),
        "reply-loss control never reached committed ref updates"
    );
    case.assert_rebuilt(one, &before, (&parent, before.get("why")));
    assert_eq!(source_refs(one), source);
}

pub(super) fn postwrite(save: bool, moved_local: bool, newer_owner: bool) {
    let case = Scenario::held();
    let machine = Machine::on_lab(
        &case.shared.lab,
        "machine-two",
        Ledger::At(&case.shared.remote),
    );
    let before = case.shared.claim(BRANCH).expect("pre-existing owned claim");
    let parent = tip(&case);
    let protected = machine.scan.join("protected-live-workspace");
    lab::jj_workspace_add(&machine.checkout, "protected-member", &protected);
    std::fs::write(protected.join("keep.txt"), "valid unrelated work\n")
        .expect("protected workspace work");
    lab::jj(&protected, ["status"]);
    let protected_wc = case.shared.lab.revision(&protected, "@", "commit_id");
    let protected_bytes = occupant_bytes(&protected);
    let source = source_refs(&machine);
    let entries = machine.entries();
    let state = machine.home.path().join("state.json");
    std::fs::write(
        &state,
        b"{\"claims\":{},\"retained_other_state\":\"before-save\"}\n",
    )
    .expect("prior state bytes");
    let prior = state_bytes(&machine);
    let lock = machine.home.path().join("state.lock");
    assert_eq!(
        std::fs::symlink_metadata(&lock)
            .expect_err("fixture must never remove a lock")
            .kind(),
        std::io::ErrorKind::NotFound
    );
    let gate = Gate::on_jj("*\" workspace add \"*", save);
    let held = Boundary::hold(
        &gate,
        &case,
        &machine,
        &mut Scenario::command(&machine, false),
    );
    let landed = landed_resume(&case.shared, &machine, &before, before.get("why"));
    if save {
        valid_workspace(
            &case.shared.lab,
            &machine,
            &machine.workspace(BRANCH),
            &parent,
        );
    } else {
        assert!(
            !machine.workspace(BRANCH).exists(),
            "creation gate must precede real add"
        );
    }
    case.phase(&machine, "landed-before-fault");
    let winner = if newer_owner {
        let mut record = landed.record.clone();
        record.insert("owner".to_owned(), "new-remote-owner".into());
        record.insert("machine".to_owned(), "machine-newer".into());
        record.insert("why".to_owned(), "new owner after the resumed write".into());
        Some(case.publish(&record))
    } else {
        None
    };
    if newer_owner {
        case.phase(&machine, "new-owner-before-fault");
    }
    let mut mode = None;
    let expected_state = if moved_local {
        older_claim(machine.home.path(), "intervening-local-writer");
        state_bytes(&machine)
    } else {
        if save {
            assert_eq!(
                std::fs::symlink_metadata(&lock)
                    .expect_err("state.lock must still be absent")
                    .kind(),
                std::io::ErrorKind::NotFound
            );
            std::fs::create_dir(&lock).expect("deterministic lock acquisition fault");
        } else {
            std::fs::set_permissions(&machine.scan, std::fs::Permissions::from_mode(0o500))
                .expect("deny creation at real add");
            mode = Some(RestoreMode(machine.scan.clone()));
            assert_eq!(
                std::fs::create_dir(machine.scan.join("creation-permission-control"))
                    .expect_err("external runner must not bypass creation permissions")
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
        prior
    };
    let output = held.finish(&case, &machine);
    drop(mode);
    status(&output, 3);
    let final_claim = case
        .shared
        .claim(BRANCH)
        .expect("resume failure must not release the held claim");
    let expected_claim = winner.as_ref().unwrap_or(&landed);
    assert_eq!(final_claim.commit, expected_claim.commit);
    assert_eq!(final_claim.record, expected_claim.record);
    assert_eq!(state_bytes(&machine), expected_state);
    assert_eq!(source_refs(&machine), source);
    assert_eq!(
        case.shared.lab.revision(&protected, "@", "commit_id"),
        protected_wc
    );
    assert_eq!(occupant_bytes(&protected), protected_bytes);
    gate.assert_no_compensation(&case, &machine, &entries);
    if save {
        valid_workspace(
            &case.shared.lab,
            &machine,
            &machine.workspace(BRANCH),
            &parent,
        );
        if moved_local {
            assert_eq!(machine.claim(BRANCH)["owner"], "intervening-local-writer");
            assert!(
                stderr_of(&output).contains("changed"),
                "{}",
                stderr_of(&output)
            );
        } else {
            assert!(lock.is_dir(), "save lock fault was silently replaced");
            assert_eq!(machine.claim(BRANCH), Value::Null);
            assert!(
                stderr_of(&output).contains("state.lock"),
                "{}",
                stderr_of(&output)
            );
        }
    } else {
        assert!(
            !machine.workspace(BRANCH).exists(),
            "failed native add left a workspace"
        );
        assert_eq!(registration(&machine), None);
        assert_eq!(machine.claim(BRANCH), Value::Null);
        assert!(
            stderr_of(&output)
                .to_lowercase()
                .contains("permission denied"),
            "{}",
            stderr_of(&output)
        );
    }
    if newer_owner {
        let stderr = stderr_of(&output).to_lowercase();
        for unsupported in [
            "you still own",
            "claim is still yours",
            "claim is held by owner-one",
            "still owned by owner-one",
        ] {
            assert!(
                !stderr.contains(unsupported),
                "unsupported ownership report: {stderr}"
            );
        }
    }
}

pub(super) fn gr27(variant: StartCase) {
    if variant == StartCase::LocalResume {
        let case = Scenario::new();
        let one = &case.shared.one;
        std::fs::write(one.home.path().join("repos.toml"), registry(false))
            .expect("local registry");
        status(&case.run(one, &mut one.command(OWNER, &with_reason())), 0);
        std::fs::write(
            one.workspace(BRANCH).join("keep.txt"),
            "existing local work\n",
        )
        .expect("local source");
        lab::jj(&one.workspace(BRANCH), ["status"]);
        let wc = case
            .shared
            .lab
            .revision(&one.workspace(BRANCH), "@", "commit_id");
        let bytes = occupant_bytes(&one.workspace(BRANCH));
        let claim = one.claim(BRANCH);
        let registered = registration(one);
        status(&case.resume(one, false), 0);
        assert_eq!(one.claim(BRANCH), claim);
        assert_eq!(occupant_bytes(&one.workspace(BRANCH)), bytes);
        assert_eq!(
            case.shared
                .lab
                .revision(&one.workspace(BRANCH), "@", "commit_id"),
            wc
        );
        assert_eq!(registration(one), registered);
        assert!(case.shared.claim(BRANCH).is_none());
        return;
    }
    let taking = matches!(variant, StartCase::TakeSuccess | StartCase::TakeFailure);
    let failure = matches!(variant, StartCase::TakeFailure | StartCase::SeizeFailure);
    let case = if taking {
        Scenario::new()
    } else {
        Scenario::held()
    };
    let one = &case.shared.one;
    if variant == StartCase::SeizeOther || variant == StartCase::SeizeFailure {
        let mut record = case.shared.claim(BRANCH).expect("previous claim").record;
        record.insert("owner".to_owned(), "displaced-owner".into());
        case.publish(&record);
    }
    let mut command = if taking {
        one.command(OWNER, &with_reason())
    } else {
        one.command(
            OWNER,
            &[START, &["--force", "--why", "explicit forced start"]].concat(),
        )
    };
    if !taking {
        let before = case.shared.claim(BRANCH).expect("claim before force");
        let refused = case.run(
            one,
            &mut one.command(OWNER, &[START, &["--force"]].concat()),
        );
        status(&refused, 2);
        assert_eq!(
            case.shared.claim(BRANCH).expect("unchanged claim").commit,
            before.commit
        );
    }
    let gate = Gate::holding("__never__").refusing_workspace_add();
    if failure {
        command
            .env("PATH", &gate.path)
            .env("LAB_GIT_TRACE", gate.root.path().join("git.argv"));
    }
    let output = case.run(one, &mut command);
    status(&output, if failure { 3 } else { 0 });
    if failure {
        assert!(
            case.shared.claim(BRANCH).is_none(),
            "Take/seize must retain native compensation"
        );
        assert!(!one.workspace(BRANCH).exists());
        let trace =
            std::fs::read_to_string(gate.root.path().join("git.argv")).expect("compensation argv");
        assert!(
            trace
                .lines()
                .any(|arg| arg.starts_with(":refs/knives-claims/")),
            "no leased compensation push: {trace}"
        );
        let events = case.shared.recorded_on(one.name);
        assert!(
            events
                .iter()
                .any(|event| event.get("claim_change") == Some("released"))
        );
        assert_eq!(
            one.claim(BRANCH).get("owner").and_then(Value::as_str),
            if taking { None } else { Some(OWNER) }
        );
    } else {
        let held = case.shared.claim(BRANCH).expect("new claim");
        assert_eq!(held.get("owner"), OWNER);
        assert_eq!(held.get("kind"), "harness-session");
        let path = format!("{FORK}/{}", held.get("entry"));
        let event = Recorded::parse(&case.shared.on_remote(one.name, &path));
        let displaced = variant == StartCase::SeizeOther;
        assert_eq!(
            event.get("claim_change"),
            Some(if displaced { "taken" } else { "claimed" })
        );
        assert_eq!(
            event.get("previous_owner"),
            displaced.then_some("displaced-owner")
        );
        let parent = if taking {
            case.shared
                .lab
                .revision(&one.checkout, "main@upstream", "commit_id")
        } else {
            tip(&case)
        };
        valid_workspace(&case.shared.lab, one, &one.workspace(BRANCH), &parent);
        assert_eq!(one.claim(BRANCH)["ledger_commit"], held.commit);
    }
}

pub(super) fn gr28() {
    let case = Scenario::held();
    let one = &case.shared.one;
    for branch in ["feat/other", "release/2026-08-04"] {
        let record = CLAIM_RECORD
            .replace(BRANCH, branch)
            .replace("owner-one", "protected-owner");
        push_file(
            &case.shared.remote,
            &claim_ref(branch),
            "claim.toml",
            &record,
        );
    }
    case.shared
        .lab
        .branch("feat/other", "other.txt", "protected member source\n");
    case.shared
        .lab
        .branch("feat/beta", "beta.txt", "protected beta source\n");
    case.shared
        .lab
        .octopus("release/2026-08-04", "feat/other", "feat/beta");
    let protected_tip = case
        .shared
        .lab
        .revision(&one.checkout, "feat/other", "commit_id");
    let recording = format!("refs/knives/cuts/{protected_tip}");
    lab::git_output(&one.checkout, ["update-ref", &recording, &protected_tip]);
    lab::git_output(&one.checkout, ["push", "origin", &recording]);
    let origin_refs = git_in(&case.shared.lab.temp_origin(), &["show-ref"]);
    let before = case.shared.claim(BRANCH).expect("target claim");
    let other = case.shared.claim("feat/other").expect("other member claim");
    let release = case
        .shared
        .claim("release/2026-08-04")
        .expect("release claim");
    let refs = source_refs(one);
    let other_tree = lab::file_at_revision_in(&one.checkout, "feat/other", "other.txt");
    let release_tree = case
        .shared
        .lab
        .revision(&one.checkout, "release/2026-08-04", "commit_id");
    let parent = tip(&case);
    status(&case.resume(one, false), 0);
    case.assert_rebuilt(one, &before, (&parent, before.get("why")));
    for (branch, expected) in [("feat/other", other), ("release/2026-08-04", release)] {
        let actual = case.shared.claim(branch).expect("protected claim");
        assert_eq!(actual.commit, expected.commit);
        assert_eq!(actual.record, expected.record);
    }
    assert_eq!(source_refs(one), refs);
    assert_eq!(
        git_in(&case.shared.lab.temp_origin(), &["show-ref"]),
        origin_refs
    );
    assert_eq!(
        lab::file_at_revision_in(&one.checkout, "feat/other", "other.txt"),
        other_tree
    );
    assert_eq!(
        case.shared
            .lab
            .revision(&one.checkout, "release/2026-08-04", "commit_id"),
        release_tree
    );
    if let Some(frozen) = std::env::var_os("KNIVES_FROZEN_CLIENT") {
        compatibility(&case, Path::new(&frozen));
    }
}

fn public_read(
    (case, machine): (&Scenario, &Machine),
    binary: &Path,
    (branch, owner, change): (&str, &str, &str),
) {
    let mut command = lab::knives_command_with_binary(
        &machine.checkout,
        (machine.home.path(), &machine.scan),
        &["--json", "status", "demo", "--no-github", "--no-landed"],
        binary,
    );
    command.env("KNIVES_OWNER", owner);
    let output = case.run(machine, &mut command);
    status(&output, 0);
    let report: Value = serde_json::from_slice(&output.stdout).expect("public status JSON");
    let row = report["branches"]
        .as_array()
        .expect("native branch rows")
        .iter()
        .find(|row| row["name"] == branch)
        .expect("read ordinary saved claim through public status");
    assert_eq!(row["claim"]["id"], owner);
    assert!(
        report
            .get("problems")
            .is_none_or(|problems| problems.as_array().is_some_and(Vec::is_empty)),
        "{report}"
    );
    let mut command = lab::knives_command_with_binary(
        &machine.checkout,
        (machine.home.path(), &machine.scan),
        &["--json", "notch", branch, "--events", "--repo", "demo"],
        binary,
    );
    command.env("KNIVES_OWNER", owner);
    let output = case.run(machine, &mut command);
    status(&output, 0);
    let report: Value = serde_json::from_slice(&output.stdout).expect("public notch JSON");
    assert!(
        report["entries"]
            .as_array()
            .expect("native event entries")
            .iter()
            .any(|entry| entry["claim_change"] == change),
        "{report}"
    );
    assert!(
        report
            .get("problems")
            .is_none_or(|problems| problems.as_array().is_some_and(Vec::is_empty)),
        "{report}"
    );
    let before = claim_on(&case.shared.remote, branch).expect("ordinary authoritative claim");
    let mut command = lab::knives_command_with_binary(
        &machine.checkout,
        (machine.home.path(), &machine.scan),
        &["--text", "start", branch, "--repo", "demo"],
        binary,
    );
    command.env("KNIVES_OWNER", owner);
    status(&case.run(machine, &mut command), 0);
    assert_eq!(
        claim_on(&case.shared.remote, branch)
            .expect("ordinary owner resume")
            .commit,
        before.commit
    );
    assert_eq!(machine.claim(branch)["ledger_commit"], before.commit);
}

fn compatibility(case: &Scenario, frozen: &Path) {
    let candidate = lab::knives_binary();
    let identities = serde_json::json!({
        "candidate": {"path": candidate, "sha256": lab::historical_capture::file_sha256(&candidate).expect("candidate digest")},
        "frozen": {"path": frozen, "sha256": lab::historical_capture::file_sha256(frozen).expect("frozen digest")},
    });
    if let Some(root) = &case.evidence {
        std::fs::write(
            root.join("compatibility-binaries.json"),
            identities.to_string(),
        )
        .expect("retain actual compatibility binaries");
    }
    let one = &case.shared.one;
    let target = case.shared.claim(BRANCH).expect("candidate rebuilt claim");
    let target_state = state_bytes(one);
    public_read((case, one), frozen, (BRANCH, OWNER, "resumed"));
    assert_eq!(state_bytes(one), target_state);
    let branch = "feat/frozen-client";
    case.shared
        .lab
        .branch(branch, "frozen.txt", "ordinary frozen-client source\n");
    let parent = case.shared.lab.revision(&one.checkout, branch, "commit_id");
    let refs = source_refs(one);
    let other = case.shared.claim("feat/other").expect("protected member");
    let release = case
        .shared
        .claim("release/2026-08-04")
        .expect("protected release");
    let old = Machine::on_lab(
        &case.shared.lab,
        "machine-frozen",
        Ledger::At(&case.shared.remote),
    );
    let mut command = lab::knives_command_with_binary(
        &old.checkout,
        (old.home.path(), &old.scan),
        &[
            "--text",
            "start",
            branch,
            "--repo",
            "demo",
            "--why",
            "frozen ordinary claim",
        ],
        frozen,
    );
    command.env("KNIVES_OWNER", "frozen-owner");
    status(&case.run(&old, &mut command), 0);
    let frozen_claim = claim_on(&case.shared.remote, branch).expect("frozen ordinary claim");
    assert_eq!(frozen_claim.get("owner"), "frozen-owner");
    assert_eq!(old.claim(branch)["ledger_commit"], frozen_claim.commit);
    assert_eq!(
        knives::jj::workspace_identity(&old.workspace(branch), &old.checkout),
        knives::jj::WorkspaceIdentity::Ours(knives::ids::WorkspaceName::new("feat-frozen-client"))
    );
    assert_eq!(
        case.shared
            .lab
            .revision(&old.workspace(branch), "@-", "commit_id"),
        parent
    );
    let old_state = state_bytes(&old);
    public_read(
        (case, &old),
        &candidate,
        (branch, "frozen-owner", "claimed"),
    );
    assert_eq!(state_bytes(&old), old_state);
    assert_eq!(source_refs(one), refs);
    for (branch, expected) in [
        (BRANCH, target),
        ("feat/other", other),
        ("release/2026-08-04", release),
    ] {
        let actual = case
            .shared
            .claim(branch)
            .expect("protected claim after compatibility reads");
        assert_eq!(actual.commit, expected.commit);
        assert_eq!(actual.record, expected.record);
    }
    case.phase(one, "frozen-compatibility-complete");
}
