//! Where `knives start` puts a workspace.
//!
//! A new branch starts on the release's shared base — the fetched upstream
//! trunk when no release exists — never on the current change and never on
//! upstream's newer tip, so composing it into the next cut forces no rebase. An
//! existing branch is continued from its tip; a divergent one is refused, with
//! its tips named, before any claim is recorded.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::ids::BranchName;
use knives::jj::Repo;
use knives::store::{OwnerKind, Store};
use lab::{Lab, commit_at, knives_start, release_test_home, start_command};
use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn a_new_workspace_is_based_on_the_upstream_trunk_not_the_current_change() {
    // The accident this default exists to prevent: an agent sitting in a release
    // workspace runs `jj new` and silently inherits the release merge as a
    // parent, so unrelated work rides into its pull request.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/dated", "feat/alpha", "feat/beta");
    // Move the upstream trunk so it differs from our fork's copy. Without this
    // the two are the same commit and the test passes whichever trunk the code
    // uses, proving nothing.
    lab.advance_upstream("moved on\n");

    // Given: the working copy sits on the release merge, the dangerous spot
    let working_copy = lab.revision(&lab.work, "@", "change_id.short(8)");
    assert_ne!(working_copy.trim(), "");

    // When: a workspace is opened the way `knives start` opens one
    let destination = lab.work.parent().expect("parent").join("feat-gamma");
    knives::jj::add_workspace(&lab.work, "feat-gamma", &destination, "main@upstream")
        .expect("add workspace");

    // Then: its only parent is the upstream trunk, not the release merge
    let parents = lab.revision(&destination, "parents(@)", "commit_id.short(12) ++ \"\\n\"");
    let upstream = lab.revision(&lab.work, "main@upstream", "commit_id.short(12)");
    let listed: Vec<&str> = parents.split_whitespace().collect();
    assert_eq!(
        listed,
        vec![upstream.trim()],
        "new work must sit on the upstream trunk alone"
    );
}

#[test]
fn start_bases_a_new_branch_on_the_shared_base_not_the_advanced_upstream() {
    // Given: a release whose members fork from today's trunk, then upstream advances.
    // Basing new work on the advanced tip would drag that advance into the next
    // cut through one member — the mixed-base conflict storm (#10).
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    let repo = Repo::open(&lab.work).expect("open");
    let base_before_advance = repo.resolve_commit("main@origin").expect("resolve base");
    lab.advance_upstream("upstream advance\n");
    let (home, _consumer) = release_test_home(&lab);

    // When: a branch is started through the binary.
    let output = knives_start(&lab, &home, "feat/gamma");
    assert!(
        output.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Then: the workspace's @ sits on the shared base, not the advanced tip.
    let workspace = lab.work.parent().expect("parent").join("feat-gamma");
    let parent = lab.revision(&workspace, "@-", "commit_id");
    assert_eq!(
        parent,
        base_before_advance.as_str(),
        "based on {parent}, expected the shared base"
    );
}

#[test]
fn start_without_a_release_uses_the_fetched_upstream_trunk() {
    // Given: a registry with no release and an upstream tip distinct from origin.
    let lab = lab::Lab::new();
    lab.advance_upstream("upstream advance\n");
    let upstream_trunk = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit("main@upstream")
        .expect("resolve upstream trunk");
    let (home, _consumer) = release_test_home(&lab);

    // When: the binary starts a branch without a release base to select.
    let output = knives_start(&lab, &home, "feat/no-release");
    assert!(
        output.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Then: its parent is the fetched upstream trunk and the fallback is disclosed.
    let workspace = lab.work.parent().expect("parent").join("feat-no-release");
    let parent = lab.revision(&workspace, "@-", "commit_id");
    assert_eq!(parent, upstream_trunk.as_str());
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("(the fetched upstream trunk)"),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn start_reports_packed_refs_lock_when_jujutsu_fetch_cannot_prune() {
    let parent = tempfile::Builder::new()
        .prefix("knives ref lock ")
        .tempdir()
        .expect("create lab parent with spaces");
    let lab = Lab::new_in(parent.path());
    let (home, _consumer) = release_test_home(&lab);
    lab.upstream_branch("gone", "gone.txt", "gone\n");
    lab::git_output(&lab.upstream, ["branch", "-D", "gone"]);
    let lock = hold_packed_refs_lock(&lab);

    start_reports_ref_lock_then_succeeds(&lab, &home, &lock, "fetch was retried");
}

#[test]
fn start_reports_packed_refs_lock_when_jujutsu_reconciles_operations() {
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    lab.branch("feat/anchor", "anchor.txt", "anchor\n");
    lab.jj_work(["new", "-m", "parent"]);
    let operation = lab.jj_work_output(["op", "log", "--limit", "1", "--no-graph", "-T", "id"]);
    lab.jj_work(["describe", "-m", "rewritten parent"]);
    lab.jj_work(["--at-op", &operation, "new", "-m", "child"]);
    let lock = hold_packed_refs_lock(&lab);

    let note = "keep the note when its anchor cannot be resolved";
    let wrote = lab::knives_command(
        &lab.work,
        home.path(),
        lab.temp_path(),
        &[
            "--text",
            "notch",
            "feat/anchor",
            "-m",
            note,
            "--repo",
            "demo",
        ],
    )
    .output()
    .expect("run knives notch");
    assert!(
        wrote.status.success(),
        "{}",
        String::from_utf8_lossy(&wrote.stderr)
    );
    let entries = lab::ledger_entries(&home);
    assert!(
        entries.iter().any(|entry| {
            entry.subject.as_deref() == Some("feat/anchor")
                && entry.anchor.is_none()
                && entry.text.trim() == note
        }),
        "{entries:?}"
    );

    start_reports_ref_lock_then_succeeds(&lab, &home, &lock, "could not open jj repository");
}

#[test]
fn start_retries_when_a_packed_refs_lock_blocks_colocated_workspace_creation() {
    start_retries_when_a_packed_refs_lock_blocks_workspace_creation(true);
}

#[test]
fn start_retries_when_a_packed_refs_lock_blocks_non_colocated_workspace_creation() {
    start_retries_when_a_packed_refs_lock_blocks_workspace_creation(false);
}

#[test]
fn start_waits_for_a_live_packed_refs_lock_during_workspace_creation() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    lab::git_output(&lab.work, ["config", "core.packedRefsTimeout", "4000"]);
    lab::git_output(&lab.work, ["update-ref", "refs/knives-test/held", "HEAD"]);
    lab::git_output(&lab.work, ["pack-refs", "--all"]);

    let mut holder = Command::new("git")
        .args(["update-ref", "--stdin"])
        .current_dir(&lab.work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the Git ref transaction");
    let mut input = holder.stdin.take().expect("Git transaction input");
    write!(input, "start\ndelete refs/knives-test/held\nprepare\n")
        .expect("prepare deletion of the packed ref");
    let mut replies = BufReader::new(holder.stdout.take().expect("Git transaction replies"));
    for expected in ["start: ok\n", "prepare: ok\n"] {
        let mut reply = String::new();
        replies
            .read_line(&mut reply)
            .expect("read Git transaction reply");
        assert_eq!(reply, expected);
    }
    let lock = lab.work.join(".git/packed-refs.lock");
    assert!(
        lock.is_file(),
        "the prepared transaction must hold the lock"
    );

    // Rendezvous just before the workspace preflight reads the lock's path.
    // Neither starting the CLI nor an earlier successful fetch is that boundary.
    let gate =
        lab::Holding::git("' --git-dir '*' rev-parse --path-format=absolute --git-common-dir '");
    let branch = "feat/live-workspace-lock";
    let mut start = gate
        .hold(&mut start_command(&lab, &home, branch))
        .unwrap_or_else(|output| {
            panic!(
                "start exited before workspace preflight: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        });
    assert!(lock.is_file(), "the lock must still be held at preflight");
    gate.open();

    // Hold the transaction past the default 1s but less than the configured
    // 4s. An early refusal is read from the child while the lock is still held.
    let release_at = Instant::now() + Duration::from_millis(1500);
    let exited_while_held = loop {
        if start
            .try_wait()
            .expect("observe the waiting start")
            .is_some()
        {
            break true;
        }
        if Instant::now() >= release_at {
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    writeln!(input, "abort").expect("release the Git transaction's lock");
    drop(input);
    assert!(holder.wait().expect("reap the Git transaction").success());
    let output = gate.release(start);
    assert!(
        !exited_while_held && output.status.success(),
        "start must wait for the live lock and then succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        lab.temp_path()
            .join("feat-live-workspace-lock/.git")
            .is_file(),
        "the successful start must create a colocated workspace"
    );
}

fn start_retries_when_a_packed_refs_lock_blocks_workspace_creation(colocated: bool) {
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    // Keep the source checkout colocated and its remotes up to date, so the
    // lock is first needed during workspace creation, not an earlier fetch.
    if !colocated {
        lab.jj_work(["config", "set", "--repo", "git.colocate", "false"]);
    }
    let trunk = commit_at(&lab, "main@upstream");
    let heads = std::fs::read_dir(lab.work.join(".jj/repo/op_heads/heads"))
        .expect("read operation heads")
        .map(|entry| entry.expect("read operation head entry").file_name())
        .filter(|name| name != "lock")
        .count();
    assert_eq!(heads, 1, "the fixture must not reconcile operations");

    let branch = "feat/workspace-lock";
    let workspace = lab.temp_path().join("feat-workspace-lock");
    assert!(!workspace.exists(), "the destination must be new");
    let worktrees_before = git_worktrees(&lab.work);
    let lock = hold_packed_refs_lock(&lab);
    let failed = knives_start(&lab, &home, branch);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success(), "{stderr}");
    assert!(
        stderr.contains("refusing to create a workspace while a packed-ref lock exists"),
        "Knives must refuse before invoking workspace creation: {stderr}"
    );
    let shown_lock = lock.canonicalize().expect("the test lock is still present");
    assert!(
        stderr.contains(&format!("Git ref lock: {shown_lock:?}.")),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "Remove this file only if no Git or Jujutsu process uses this repository, \
             including any linked Git worktree or Jujutsu workspace that shares it."
        ),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read(&lock).expect("read the unchanged test lock"),
        FIXTURE_PACKED_REFS_LOCK
    );

    assert!(
        !workspace.exists(),
        "the refusal left a workspace directory"
    );
    assert_eq!(
        git_worktrees(&lab.work),
        worktrees_before,
        "the refusal changed Git worktree registrations"
    );
    std::fs::remove_file(&lock).expect("remove only the test lock");
    let recovered = knives_start(&lab, &home, branch);
    assert!(
        recovered.status.success(),
        "retry failed: {}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_eq!(lab.revision(&workspace, "@-", "commit_id"), trunk.as_str());
    assert_eq!(workspace.join(".git").is_file(), colocated);
}

const FIXTURE_PACKED_REFS_LOCK: &[u8] = b"held by the test\n";

fn hold_packed_refs_lock(lab: &Lab) -> PathBuf {
    lab::git_output(&lab.work, ["pack-refs", "--all"]);
    let lock = lab.work.join(".git/packed-refs.lock");
    std::fs::write(&lock, FIXTURE_PACKED_REFS_LOCK).expect("plant the packed ref lock");
    lock
}

fn start_reports_ref_lock_then_succeeds(
    lab: &Lab,
    home: &tempfile::TempDir,
    lock: &Path,
    cause: &str,
) {
    let branch = "feat/ref-lock";
    let failed = knives_start(lab, home, branch);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success(), "{stderr}");
    assert!(stderr.contains(cause), "{stderr}");
    assert_eq!(
        std::fs::read(lock).expect("Knives left the lock in place"),
        FIXTURE_PACKED_REFS_LOCK
    );

    std::fs::remove_file(lock).expect("remove the test's lock");
    let recovered = knives_start(lab, home, branch);
    assert!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert!(lab.temp_path().join("feat-ref-lock/.jj").is_dir());
    let lock = lock.to_str().expect("UTF-8 lock path");
    assert!(
        stderr.lines().any(|line| {
            line.contains(lock) && line.contains("only if no Git or Jujutsu process uses")
        }),
        "{stderr}"
    );
}

#[test]
fn start_bases_a_new_branch_on_a_flat_releases_fork_point() {
    // Given: a doctrine-flat release — no trunk parent to find — and an
    // upstream that has advanced past the members' fork point.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.jj_work([
        "new",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-m",
        "flat release",
    ]);
    lab.jj_work(["bookmark", "create", "release/2026-08-04", "-r", "@"]);
    lab.jj_work(["new"]);
    let fork_point = Repo::open(&lab.work)
        .expect("open")
        .resolve_commit("main@origin")
        .expect("resolve fork point");
    lab.advance_upstream("upstream advance\n");
    let (home, _consumer) = release_test_home(&lab);

    // When: a branch is started through the binary.
    let output = knives_start(&lab, &home, "feat/gamma");
    assert!(
        output.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Then: the workspace's @ sits on the members' fork point, not the tip.
    let workspace = lab.work.parent().expect("parent").join("feat-gamma");
    let parent = lab.revision(&workspace, "@-", "commit_id");
    assert_eq!(
        parent,
        fork_point.as_str(),
        "based on {parent}, expected the flat release's fork point"
    );
}

#[test]
fn start_on_an_existing_branch_continues_from_its_tip() {
    // Given: a release, an upstream advance, and a branch with work on it. An
    // agent claiming that branch wants its workspace on the work, not one
    // `jj new <branch>` away from it on the shared base.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    lab.advance_upstream("upstream advance\n");
    let (home, _consumer) = release_test_home(&lab);
    let tip = commit_at(&lab, "feat/alpha");

    let output = knives_start(&lab, &home, "feat/alpha");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "start failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let workspace = lab.work.parent().expect("parent").join("feat-alpha");
    let parent = lab.revision(&workspace, "@-", "commit_id");
    assert_eq!(
        parent,
        tip.as_str(),
        "the workspace must sit on the branch tip"
    );
    assert!(stdout.contains("(feat/alpha's tip)"), "{stdout}");
}

#[test]
fn start_on_a_name_that_exists_only_upstream_starts_a_new_branch_on_the_shared_base() {
    // Given: a release whose members fork from today's trunk; upstream advances
    // and grows a branch of its own. An agent starting a fork branch of the same
    // name is starting a new branch here: upstream is somebody else's repository,
    // and basing on its tip would drag the newer trunk into the next cut through
    // one member - the thing `start` exists not to do.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    let shared_base = commit_at(&lab, "main@origin");
    lab.advance_upstream("upstream advance\n");
    lab.upstream_branch(
        "feature/dataframe",
        "theirs.txt",
        "somebody's upstream branch\n",
    );
    let (home, _consumer) = release_test_home(&lab);
    let theirs = commit_at(&lab, "feature/dataframe@upstream");

    let output = knives_start(&lab, &home, "feature/dataframe");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "start failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let workspace = lab.work.parent().expect("parent").join("feature-dataframe");
    let parent = lab.revision(&workspace, "@-", "commit_id");
    assert_eq!(
        parent,
        shared_base.as_str(),
        "a name upstream happens to use must start on the shared base, not upstream's tip {}",
        theirs.short()
    );
    assert!(stdout.contains("(the release's shared base)"), "{stdout}");
}

#[test]
fn a_forced_start_on_a_divergent_branch_refuses_before_seizing_the_claim() {
    // Given: another owner's claim on a branch whose bookmark is divergent.
    let lab = Lab::new();
    lab.branch("feat/alpha", "feature.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    {
        let mut store = Store::open_for_update(
            home.path().join("state.json"),
            &knives::config::FormerNames::new(),
            &[],
        )
        .expect("open store");
        let held = knives::commands::claim::Identity {
            owner: "other-agent".to_owned(),
            kind: OwnerKind::OsUser,
        };
        let _ = store.claim(
            &knives::ids::BranchTarget::new(
                knives::ids::UpstreamName::new("demo"),
                BranchName::new("feat/alpha"),
            ),
            &held,
            "theirs",
        );
        store.save().expect("save claim");
    }
    lab.rewrite_in_both_clones("feat/alpha");

    let output = Command::new(env!("CARGO_BIN_EXE_knives"))
        .args([
            "--text",
            "start",
            "feat/alpha",
            "--repo",
            "demo",
            "--force",
            "--why",
            "seize",
        ])
        .current_dir(&lab.work)
        .env("KNIVES_CONFIG_HOME", home.path())
        .env("HOME", lab.temp_path())
        .output()
        .expect("run forced start");

    // Then: refused with the tips named, nothing seized, no workspace made -
    // a seized claim with no workspace would leave the branch held and the
    // agent one more `--force` from the work.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("feat/alpha is divergent (2 tips:"),
        "{stderr}"
    );
    let store = Store::open(
        home.path().join("state.json"),
        &knives::config::FormerNames::new(),
        &[],
    )
    .expect("reopen store");
    let claim = store
        .claims(Some(&knives::ids::UpstreamName::new("demo")))
        .into_iter()
        .find(|claim| claim.branch == "feat/alpha")
        .expect("the claim is still held");
    assert_eq!(
        claim.owner, "other-agent",
        "the claim was seized: {claim:?}"
    );
    assert!(
        !lab.work
            .parent()
            .expect("parent")
            .join("feat-alpha")
            .exists(),
        "no workspace may be created for a branch with no one tip"
    );
}

#[test]
fn start_on_a_divergent_branch_refuses_and_names_the_tips() {
    // A bookmark with two tips has no one commit to continue from; the agent
    // picks, then starts again.
    let lab = Lab::new();
    lab.branch("feat/alpha", "feature.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    lab.rewrite_in_both_clones("feat/alpha");

    let output = knives_start(&lab, &home, "feat/alpha");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("feat/alpha is divergent (2 tips:")
            && stderr.contains("jj bookmark set feat/alpha"),
        "{stderr}"
    );
    assert!(
        !lab.work
            .parent()
            .expect("parent")
            .join("feat-alpha")
            .exists(),
        "no workspace may be created for a branch with no one tip"
    );
}

#[test]
fn start_makes_a_branch_pinned_only_by_an_untracked_remote_ref_rebasable() {
    // Given: our branch is pushed, and another clone built on top of it and
    // pushed too — the shape a superseded release cut or another fork's pull
    // request head takes. After the fetch that work is an untracked remote
    // bookmark here, and jj's default `immutable_heads()` freezes our own tip
    // beneath it, so the rebase a maintainer asked for is refused.
    let lab = Lab::new();
    lab.branch("feat/ours", "ours.txt", "ours\n");
    lab.push_branch("feat/ours");
    lab.foreign_origin_branch("feat/ours@origin", "theirs", "theirs\n");
    lab.advance_upstream("upstream moved on\n");
    lab.fetch_work();
    assert_eq!(
        lab.revision(&lab.work, "feat/ours", "immutable"),
        "true",
        "the fixture must reproduce jj's default pin or the test proves nothing"
    );
    let (home, _consumer) = release_test_home(&lab);

    // When: any branch is started in the managed fork
    let output = knives_start(&lab, &home, "feat/gamma");

    // Then: the write is disclosed, our tip is mutable again, upstream's trunk
    // is not (jj's `trunk()` here is `main@origin`, pinned by the clone), and the
    // rebase runs
    assert!(
        output.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "jj immutable_heads() written to demo's repository config: trunk() | tags() | remote_bookmarks(exact:\"main\", exact:\"upstream\") | remote_bookmarks(exact:\"main\", exact:\"origin\") | remote_tags(remote=exact:\"upstream\")"
        ),
        "the rule write must be disclosed: {stdout}"
    );
    assert_eq!(
        lab.revision(&lab.work, "feat/ours", "immutable"),
        "false",
        "an untracked remote ref must not freeze commits in a managed fork"
    );
    assert_eq!(
        lab.revision(&lab.work, "main@upstream", "immutable"),
        "true",
        "upstream's trunk stays immutable whatever `trunk()` resolves to"
    );
    lab.jj_work(["rebase", "-b", "feat/ours", "-d", "main@upstream"]);
    let parent = lab.revision(&lab.work, "feat/ours-", "commit_id");
    assert_eq!(parent, commit_at(&lab, "main@upstream").as_str());
    // And: a second start writes nothing, because the rule is now stated
    let again = knives_start(&lab, &home, "feat/delta");
    assert!(again.status.success(), "{again:?}");
    assert!(
        !String::from_utf8_lossy(&again.stdout).contains("immutable_heads()"),
        "a stated rule is written once: {}",
        String::from_utf8_lossy(&again.stdout)
    );
}

#[test]
fn start_keeps_upstreams_tags_and_the_forks_published_release_immutable() {
    // Given: a tag upstream published off its trunk, as most of the upstream
    // tags oh-my-pi fetched are, and the fork's own release tag, pushed to
    // origin as the fork's build publishes it
    let lab = Lab::new();
    lab.upstream_branch("v0.x", "maintenance.txt", "maintenance\n");
    lab.upstream_tag("v0.9.1", "v0.x");
    lab.branch("feat/ours", "ours.txt", "ours\n");
    lab.jj_work(["tag", "set", "v1.0.0-fork.1", "-r", "feat/ours"]);
    lab.jj_work([
        "git",
        "push",
        "--remote",
        "origin",
        "--tag",
        "v1.0.0-fork.1",
    ]);
    assert_eq!(
        lab.revision(&lab.work, "v0.9.1 & ::main@upstream", "commit_id"),
        "",
        "the upstream tag must sit off the upstream trunk or the test proves nothing"
    );
    let (home, _consumer) = release_test_home(&lab);

    // When: the fork's rule is written
    let output = knives_start(&lab, &home, "feat/gamma");

    // Then: upstream's tag stays immutable wherever it sits, and so does the
    // fork's published release, which no hand command may rewrite
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        lab.revision(&lab.work, "v0.9.1", "immutable"),
        "true",
        "a tag upstream published must stay immutable off its trunk too"
    );
    assert_eq!(
        lab.revision(&lab.work, "v1.0.0-fork.1", "immutable"),
        "true",
        "the fork's published release tag must pin the commits beneath it"
    );
}

#[test]
fn start_leaves_a_repo_level_immutable_heads_rule_a_human_set() {
    // Given: a rule already stated in the repository's own jj config — somebody's
    // decision, which `status` reports when it differs and nothing overwrites.
    // jj's documented table form, so a rule is recognised by its key, not its shape.
    let lab = Lab::new();
    lab.jj_work([
        "config",
        "set",
        "--repo",
        "revset-aliases.\"immutable_heads()\"",
        "{ definition = \"trunk() | tags() | bookmarks(exact:\\\"keep\\\")\", doc = \"keep is pinned\" }",
    ]);
    let (home, _consumer) = release_test_home(&lab);

    // When: a branch is started
    let output = knives_start(&lab, &home, "feat/gamma");

    // Then: the stated rule still governs jj here, and nothing claims to have been written
    assert!(
        output.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("immutable_heads()"),
        "nothing was written, so nothing is disclosed: {stdout}"
    );
    lab.branch("keep", "keep.txt", "keep\n");
    assert_eq!(
        lab.revision(&lab.work, "keep", "immutable"),
        "true",
        "the human's rule, not the fork's, decides what is immutable"
    );
}

#[test]
fn start_refreshes_the_rule_it_wrote_when_the_entry_moves_on() {
    // Given: knives' own earlier write — recognisable by its `doc` — stating a
    // rule this entry no longer produces: the one knives wrote while tags were
    // still pinned, which every fork started before the change carries
    let lab = Lab::new();
    lab.jj_work([
        "config",
        "set",
        "--repo",
        "revset-aliases.\"immutable_heads()\"",
        &format!(
            "{{ definition = {}, doc = \"{}\" }}",
            toml::Value::String(
                "trunk() | tags() | remote_bookmarks(exact:\"main\", exact:\"upstream\") | remote_bookmarks(exact:\"main\", exact:\"origin\")"
                    .to_owned()
            ),
            knives::jj::KNIVES_IMMUTABLE_HEADS_DOC
        ),
    ]);
    let (home, _consumer) = release_test_home(&lab);

    // When: a branch is started
    let output = knives_start(&lab, &home, "feat/gamma");

    // Then: the stale rule is replaced by the entry's, and the line says refreshed
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "jj immutable_heads() refreshed in demo's repository config: trunk() | tags() | remote_bookmarks(exact:\"main\", exact:\"upstream\") | remote_bookmarks(exact:\"main\", exact:\"origin\") | remote_tags(remote=exact:\"upstream\")"
        ),
        "was: {stdout}"
    );
    let stated = lab.jj_work_output([
        "config",
        "list",
        "--repo",
        "revset-aliases.\"immutable_heads()\"",
    ]);
    assert!(
        stated.contains("exact:\\\"origin\\\"") || stated.contains("exact:\"origin\""),
        "the entry's rule must now be stated: {stated}"
    );
}

#[test]
fn start_says_when_the_forks_rule_shadows_a_user_level_one() {
    // Given: a human's rule in jj's user layer and none stated for the repository.
    // The repo layer resolves above it, so writing the fork's rule shadows it here.
    let lab = Lab::new();
    let user_config = lab.work.parent().expect("parent").join("user-jj.toml");
    std::fs::write(
        &user_config,
        "[revset-aliases]\n\"immutable_heads()\" = \"none()\"\n",
    )
    .expect("write user config");
    let (home, _consumer) = release_test_home(&lab);

    // When: a branch is started with that user config in force
    let output = start_command(&lab, &home, "feat/gamma")
        .env("JJ_CONFIG", &user_config)
        .output()
        .expect("run knives start");

    // Then: the write happens and names the rule it shadows
    assert!(
        output.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("(shadows the user-level rule none() here)"),
        "the shadowed rule must be named: {stdout}"
    );
}

#[test]
fn start_clears_a_prunable_git_registration_at_its_path() {
    // Given: git still registers the branch's workspace path as a worktree whose
    // directory is gone — a `jj workspace forget` that ran after the directory
    // was removed leaves exactly this. `jj workspace add` refuses the path
    // ("already registered") and leaves an empty directory behind.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = lab.work.parent().expect("parent").join("feat-alpha");
    knives::jj::add_workspace(&lab.work, "feat-alpha", &workspace, "main@upstream")
        .expect("add the workspace");
    // A wrapper on PATH may lock every worktree it adds, and git never calls a
    // locked registration prunable; this case is the unlocked one.
    let _ = Command::new("git")
        .args(["worktree", "unlock"])
        .arg(&workspace)
        .current_dir(&lab.work)
        .output();
    std::fs::remove_dir_all(&workspace).expect("remove the directory first");
    knives::jj::forget_workspace(&lab.work, "feat-alpha").expect("forget the workspace");
    let before = git_worktrees(&lab.work);
    assert!(
        before.contains("prunable"),
        "fixture is not stale:\n{before}"
    );

    let output = knives_start(&lab, &home, "feat/alpha");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("removed a stale Git worktree registration"),
        "{stdout}"
    );
    assert!(
        workspace.join(".jj").is_dir(),
        "the workspace was not created"
    );
    let after = git_worktrees(&lab.work);
    assert!(!after.contains("prunable"), "{after}");
}

#[test]
fn start_keeps_a_locked_git_registration_whose_directory_is_gone() {
    // Given: a locked registration at the branch's workspace path with nothing
    // there. From one machine another's live workspace in a shared store looks
    // exactly like this, which is what the lock protects.
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let workspace = lab.work.parent().expect("parent").join("feat-alpha");
    knives::jj::add_workspace(&lab.work, "feat-alpha", &workspace, "main@upstream")
        .expect("add the workspace");
    let worktree = |args: &[&str]| {
        Command::new("git")
            .arg("worktree")
            .args(args)
            .arg(&workspace)
            .current_dir(&lab.work)
            .output()
            .expect("git worktree")
    };
    let _ = worktree(&["unlock"]);
    assert!(
        worktree(&["lock", "--reason", "test lock"])
            .status
            .success()
    );
    std::fs::remove_dir_all(&workspace).expect("remove the directory first");
    knives::jj::forget_workspace(&lab.work, "feat-alpha").expect("forget the workspace");

    let output = knives_start(&lab, &home, "feat/alpha");

    // Then: start refuses, names `finish`, and the registration stays locked
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("locked Git worktree registration")
            && stderr.contains("knives finish feat/alpha"),
        "{stderr}"
    );
    let after = git_worktrees(&lab.work);
    assert!(after.contains("locked test lock"), "{after}");
    assert!(!workspace.exists(), "start left something at the path");
}

/// Starts `feat/alpha`, removes its workspace directory by hand, then follows
/// the rebuild the resumed `start` prints. `lock` locks the Git registration
/// first, as a wrapper guarding live workspaces does; without it the
/// registration is unlocked whatever a wrapper on PATH did on add.
fn assert_the_printed_rebuild_recreates_a_vanished_workspace(lock: bool) {
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    // One named owner throughout, so the second start resumes its own claim
    // wherever the suite runs (an anonymous identity never matches itself).
    let start = |extra: &[&str]| {
        start_command(&lab, &home, "feat/alpha")
            .args(extra)
            .env("KNIVES_OWNER", "ses_fff688")
            .output()
            .expect("run knives start")
    };
    let started = start(&[]);
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let workspace = lab.work.parent().expect("parent").join("feat-alpha");
    let worktree = |args: &[&str]| {
        Command::new("git")
            .arg("worktree")
            .args(args)
            .arg(&workspace)
            .current_dir(&lab.work)
            .output()
            .expect("git worktree")
    };
    let _ = worktree(&["unlock"]);
    if lock {
        assert!(
            worktree(&["lock", "--reason", "test lock"])
                .status
                .success()
        );
    }
    std::fs::remove_dir_all(&workspace).expect("remove the workspace directory by hand");

    // Given: the resumed start names the rebuild
    let resumed = start(&[]);
    let stdout = String::from_utf8_lossy(&resumed.stdout);
    assert!(
        resumed.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(
        stdout.contains("`knives start feat/alpha --force --why \"…\"` rebuilds it"),
        "{stdout}"
    );

    // When: it is run
    let rebuilt = start(&["--force"]);

    // Then: the workspace is back at its path
    let stdout = String::from_utf8_lossy(&rebuilt.stdout);
    assert!(
        rebuilt.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&rebuilt.stderr)
    );
    assert!(stdout.contains("created missing workspace"), "{stdout}");
    assert!(
        workspace.join(".jj").is_dir(),
        "the workspace was not rebuilt"
    );
}

#[test]
fn the_printed_rebuild_recreates_a_vanished_workspace() {
    assert_the_printed_rebuild_recreates_a_vanished_workspace(false);
}

#[test]
fn the_printed_rebuild_recreates_a_vanished_workspace_whose_registration_is_locked() {
    assert_the_printed_rebuild_recreates_a_vanished_workspace(true);
}

/// Where jj recorded workspace `name` of the lab's work checkout.
fn recorded_workspace_root(lab: &Lab, name: &str) -> String {
    let output = Command::new("jj")
        .args(["--ignore-working-copy", "workspace", "root", "--name", name])
        .current_dir(&lab.work)
        .output()
        .expect("jj workspace root");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[test]
fn the_printed_rebuild_opens_the_workspace_where_jj_recorded_it() {
    // Given: nothing at the branch's derived path, and its workspace registered
    // at another path Q (made under an earlier `workspaces` root)
    let lab = Lab::new();
    let (home, _consumer) = release_test_home(&lab);
    let started = knives_start(&lab, &home, "feat/alpha");
    assert!(started.status.success(), "{started:?}");
    let workspace = lab.work.parent().expect("parent").join("feat-alpha");
    knives::jj::forget_workspace(&lab.work, "feat-alpha").expect("forget the workspace");
    std::fs::remove_dir_all(&workspace).expect("remove the workspace directory");
    let elsewhere = lab.temp_path().join("other-root").join("feat-alpha");
    knives::jj::add_workspace(&lab.work, "feat-alpha", &elsewhere, "main@upstream")
        .expect("add the same name elsewhere");
    let recorded = recorded_workspace_root(&lab, "feat-alpha");

    // When: the rebuild the resumed start prints is run
    let rebuilt = start_command(&lab, &home, "feat/alpha")
        .arg("--force")
        .output()
        .expect("run the rebuild");

    // Then: it opens the workspace at Q, which stays registered there, and
    // creates nothing at the derived path
    let stdout = String::from_utf8_lossy(&rebuilt.stdout);
    assert!(rebuilt.status.success(), "{rebuilt:?}");
    assert!(stdout.contains(&recorded), "{stdout}");
    assert_eq!(recorded_workspace_root(&lab, "feat-alpha"), recorded);
    assert!(
        git_worktrees(&lab.work).contains(&format!("worktree {recorded}")),
        "{}",
        git_worktrees(&lab.work)
    );
    assert!(elsewhere.join(".jj").is_dir());
    assert!(
        !workspace.exists(),
        "the rebuild created a second workspace at the derived path"
    );
}

#[test]
fn a_failed_workspace_add_leaves_no_empty_directory() {
    // jj creates the destination before git registers it as a worktree; when
    // git refuses (a stale registration at the path), the empty directory used
    // to stay behind, and the next attempt then found "something" at the path.
    let lab = Lab::new();
    let workspace = lab.work.parent().expect("parent").join("feat-alpha");
    knives::jj::add_workspace(&lab.work, "feat-alpha", &workspace, "main@upstream")
        .expect("add the workspace");
    std::fs::remove_dir_all(&workspace).expect("remove the directory first");
    knives::jj::forget_workspace(&lab.work, "feat-alpha").expect("forget the workspace");

    let result = knives::jj::add_workspace(&lab.work, "feat-alpha", &workspace, "main@upstream");

    assert!(result.is_err(), "add succeeded over a stale registration");
    assert!(
        !workspace.exists(),
        "an empty directory was left at {}",
        workspace.display()
    );
}

#[test]
fn a_failed_workspace_add_preserves_a_preexisting_partial_workspace() {
    let lab = Lab::new();
    let workspace = lab.temp_path().join("feat-preexisting");
    let state = workspace.join(".jj/working_copy");
    std::fs::create_dir_all(&state).expect("create preexisting working-copy directory");
    let pointer = workspace.join(".jj/repo");
    let linked_repo = "../../work/.jj/repo";
    std::fs::write(&pointer, linked_repo).expect("write preexisting repo pointer");

    let result = knives::jj::add_workspace(&lab.work, "feat-preexisting", &workspace, "root()");

    assert!(result.is_err(), "added a workspace over a preexisting .jj");
    assert_eq!(
        std::fs::read_to_string(pointer).expect("preserved repo pointer"),
        linked_repo
    );
    assert!(
        state.is_dir(),
        "removed the preexisting working-copy directory"
    );
}

#[test]
fn a_failed_workspace_add_preserves_an_initialized_working_copy() {
    let lab = Lab::new();
    lab.jj_work(["config", "set", "--repo", "git.colocate", "false"]);
    let workspace = lab.temp_path().join("feat-bad-base");

    let result = knives::jj::add_workspace(&lab.work, "feat-bad-base", &workspace, "unknown-base");

    assert!(result.is_err(), "added a workspace with an unknown base");
    // Jujutsu initializes the working copy before resolving the requested base.
    let root = lab.revision(&lab.work, "root()", "commit_id");
    assert_eq!(lab.revision(&workspace, "@-", "commit_id"), root);
}

/// Git's registrations of the checkout's worktrees, `prunable` marked where the
/// working tree is gone.
fn git_worktrees(checkout: &std::path::Path) -> String {
    let output = std::process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(checkout)
        .output()
        .expect("git worktree list");
    String::from_utf8_lossy(&output.stdout).into_owned()
}
