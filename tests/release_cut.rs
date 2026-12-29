//! `knives release cut`: a flat merge of every carried branch, and nothing else.
//!
//! The plan says when the release lags the trunk and which base is superseded.
//! The cut is one operation that carries its provenance, refuses a merge that
//! did not get the parents it asked for, audits members from their fork point,
//! returns findings for an inconclusive audit or a dropped test count, and
//! discards a failed candidate without trace. The fixed scheme cuts in place
//! and keeps its published position; a dated cut refuses a sideways move. A
//! cut that lacks a member only the newest recorded write holds is refused,
//! and the refusal says to move the release to that write.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;

use knives::config::RepoEntry;
use knives::ids::ReleaseScheme;
use knives::jj::Repo;
use lab::{
    Lab, ReleaseOutput, commit_at, knives, knives_release, ledger_entries,
    newest_operation_description, operation_ids, release_command, release_parents,
    release_test_home, release_test_home_pinned,
};

#[test]
fn a_first_cut_audits_members_from_their_fork_point_not_the_trunk_tip() {
    // Given: three branches forked from the seed, one of them squash-merged
    // upstream with maintainer edits that rewrite alpha's file. The first cut
    // has no previous composition, so its audit base is chosen from scratch.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "feature.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let (home, _consumer) = release_test_home(&lab);
    lab.publish_pull("feat/gamma", 9);
    lab.squash_merge_pull(9, Some("upstream drift\n"));

    // When: the first cut merges every branch.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);

    // Then: it succeeds, flat, with exactly the three branches as parents.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "first cut failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parents = release_parents(&lab, "release/2026-08-04");
    assert_eq!(parents.len(), 3, "parents: {parents:?}");
    assert!(
        !parents.contains(&commit_at(&lab, "main@upstream")),
        "the trunk must not be a parent"
    );
}

#[test]
fn release_plan_exits_with_findings_when_the_current_release_lags_the_upstream_trunk() {
    // Given: a clean dated release that was cut before upstream advanced.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    lab.advance_upstream("upstream advance\n");
    let (home, _consumer) = release_test_home(&lab);

    // When: the release plan reports its warnings.
    let output = knives_release(&lab, &home, &[]);
    let text = String::from_utf8_lossy(&output.stdout);

    // Then: scripts receive the findings exit code for the actionable trunk warning.
    assert!(
        text.contains("does not contain the upstream trunk"),
        "trunk lag not rendered: {text}"
    );
    assert_eq!(output.status.code(), Some(1), "stdout: {text}");
}

/// The files of a user jj config that signs the user's own commits with a
/// fresh ssh key, the way a signing policy is usually stated.
struct SigningConfig {
    /// The user config file, for `JJ_CONFIG`: the policy at the top level.
    config: std::path::PathBuf,
    /// One line per `ssh-keygen -Y sign` run: the signing program is a wrapper
    /// that records each signature before it runs the real `ssh-keygen`.
    signatures: std::path::PathBuf,
    directory: std::path::PathBuf,
    public_key: std::path::PathBuf,
    program: std::path::PathBuf,
    allowed: std::path::PathBuf,
}

impl SigningConfig {
    fn new(directory: &std::path::Path) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let key = directory.join("signing-key");
        let generated = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "knives-test", "-f"])
            .arg(&key)
            .status()
            .expect("run ssh-keygen");
        assert!(generated.success(), "ssh-keygen failed");
        let public_key = key.with_extension("pub");
        let public = std::fs::read_to_string(&public_key).expect("read public key");
        let allowed = directory.join("allowed-signers");
        std::fs::write(&allowed, format!("knives-lab@example.test {public}"))
            .expect("write allowed signers");
        let signatures = directory.join("signatures.log");
        let program = directory.join("signing-program");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\n\
                 case \" $* \" in *\" -Y sign \"*) echo sign >> '{}' ;; esac\n\
                 exec ssh-keygen \"$@\"\n",
                signatures.display()
            ),
        )
        .expect("write signing program");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("make signing program executable");
        let mut signing = Self {
            config: directory.join("signing.toml"),
            signatures,
            directory: directory.to_owned(),
            public_key,
            program,
            allowed,
        };
        signing.config = signing.write("signing.toml", &signing.public_key);
        signing
    }

    /// A user config file `name` stating this policy with `key`, its tables
    /// after `preamble` and named under `table` (`signing`, or
    /// `--scope.signing` inside a `[[--scope]]` the preamble opens).
    fn write_with(
        &self,
        name: &str,
        (preamble, table): (&str, &str),
        key: &std::path::Path,
    ) -> std::path::PathBuf {
        let config = self.directory.join(name);
        std::fs::write(
            &config,
            format!(
                "{preamble}[{table}]\nbehavior = \"own\"\nbackend = \"ssh\"\nkey = '{}'\n\n\
                 [{table}.backends.ssh]\nprogram = '{}'\nallowed-signers = '{}'\n",
                key.display(),
                self.program.display(),
                self.allowed.display(),
            ),
        )
        .expect("write signing config");
        config
    }

    fn write(&self, name: &str, key: &std::path::Path) -> std::path::PathBuf {
        self.write_with(name, ("", "signing"), key)
    }

    /// How many signatures were made.
    fn signature_count(&self) -> usize {
        std::fs::read_to_string(&self.signatures).map_or(0, |log| log.lines().count())
    }
}

/// `jj` in the lab's work checkout under `jj_config`, which must succeed.
fn work_jj(lab: &Lab, jj_config: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("jj")
        .arg("--ignore-working-copy")
        .args(args)
        .current_dir(lab.work_path())
        .env("JJ_CONFIG", jj_config)
        .env("JJ_USER", "Knives Lab")
        .env("JJ_EMAIL", "knives-lab@example.test")
        .output()
        .expect("run jj");
    assert!(
        output.status.success(),
        "jj {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// The signature of the commit `revision` names, as jj verifies it under
/// `jj_config`, or `unsigned`.
fn signature_of(lab: &Lab, jj_config: &std::path::Path, revision: &str) -> String {
    work_jj(
        lab,
        jj_config,
        &[
            "log",
            "--no-graph",
            "-r",
            revision,
            "-T",
            "if(signature, signature.status(), \"unsigned\")",
        ],
    )
}

fn release_signature(lab: &Lab, jj_config: &std::path::Path) -> String {
    signature_of(lab, jj_config, "release/2026-08-04")
}

#[test]
fn a_cut_is_signed_as_the_users_jj_would_sign_it() {
    // Given: a user jj config that signs the user's own commits with an ssh
    // key. A cut written unsigned under that policy shows Unverified, and
    // re-signing it by hand changes the id the audit knows the cut by.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let signing = SigningConfig::new(lab.temp_path());

    // When: knives cuts the release under that config.
    let output = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["cut", "release/2026-08-04"],
    )
    .env("JJ_CONFIG", &signing.config)
    .output()
    .expect("run knives release cut");
    assert!(output.status.success(), "{output:?}");

    // Then: exactly one commit was signed — the published cut. The audit's
    // candidate is scratch that is dropped, so the jj CLI would never sign it,
    // and the audit reads each member by its own lines, which writes no commit.
    assert_eq!(signing.signature_count(), 1, "{output:?}");
    // And: the cut's signature verifies against that key.
    assert_eq!(release_signature(&lab, &signing.config), "good");
}

#[test]
fn a_cut_without_a_signing_policy_stays_unsigned() {
    // Given: no signing configuration anywhere (the lab's user config is empty).
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);

    // When: knives cuts the release.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(output.status.success(), "{output:?}");

    // Then: the cut is written as before, with no signature.
    assert_eq!(
        release_signature(&lab, std::path::Path::new("/dev/null")),
        "unsigned"
    );
}

#[test]
fn a_read_that_reconciles_divergent_operations_signs_what_it_rebases() {
    // Given: two jj operations made concurrently from the same parent — one
    // rewords feat/alpha, the other adds a child on top of it. Whichever
    // command loads the repository next merges them, rebasing the child onto
    // the reworded alpha and publishing it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let signing = SigningConfig::new(lab.temp_path());
    let unsigned = std::path::Path::new("/dev/null");
    let before = work_jj(
        &lab,
        unsigned,
        &["op", "log", "--no-graph", "-n", "1", "-T", "id"],
    );
    work_jj(
        &lab,
        unsigned,
        &["describe", "feat/alpha", "-m", "alpha reworded"],
    );
    work_jj(
        &lab,
        unsigned,
        &["--at-op", &before, "new", "feat/alpha", "-m", "child"],
    );

    // When: knives only reads (the release plan) under a signing policy.
    let plan = release_command(&lab, &home, ReleaseOutput::Text, &[])
        .env("JJ_CONFIG", &signing.config)
        .output()
        .expect("run knives release");
    assert_ne!(plan.status.code(), Some(3), "{plan:?}");

    // Then: the merge knives published signed the child it rebased, as the
    // jj CLI would have.
    assert_eq!(signing.signature_count(), 1, "{plan:?}");
    assert_eq!(
        signature_of(&lab, &signing.config, "description(exact:\"child\\n\")"),
        "good"
    );
}

#[test]
fn a_cut_is_written_with_the_identity_scoped_to_its_repository() {
    // Given: identity stated only in the user file, the way a per-project
    // identity usually is: a default, a `[[--scope]]` for this repository (by a
    // `~` path) that changes the email, and one for another path that changes
    // the name. The repository's own config states no identity.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let unsigned = std::path::Path::new("/dev/null");
    work_jj(&lab, unsigned, &["config", "unset", "--repo", "user.name"]);
    work_jj(&lab, unsigned, &["config", "unset", "--repo", "user.email"]);
    // jj matches the canonical repository path, so `~` must be canonical too.
    let user_home = lab.temp_path().canonicalize().expect("canonical lab dir");
    let config = lab.temp_path().join("scoped.toml");
    std::fs::write(
        &config,
        format!(
            "user.name = \"Default Name\"\n\
             user.email = \"default@example.test\"\n\n\
             [[--scope]]\n--when.repositories = [\"~/work\"]\n\
             [--scope.user]\nemail = \"scoped@example.test\"\n\n\
             [[--scope]]\n--when.repositories = ['{}']\n\
             [--scope.user]\nname = \"Elsewhere\"\n",
            user_home.join("second").display()
        ),
    )
    .expect("write scoped config");

    // When: knives cuts the release under that config.
    let output = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["cut", "release/2026-08-04"],
    )
    .env("JJ_CONFIG", &config)
    .env("HOME", &user_home)
    .env_remove("JJ_USER")
    .env_remove("JJ_EMAIL")
    .output()
    .expect("run knives release cut");
    assert!(output.status.success(), "{output:?}");

    // Then: the cut carries this repository's scoped email and the default
    // name; the other path's scope did not apply.
    let author = work_jj(
        &lab,
        unsigned,
        &[
            "log",
            "--no-graph",
            "-r",
            "release/2026-08-04",
            "-T",
            "author.name() ++ \" <\" ++ author.email() ++ \">\"",
        ],
    );
    assert_eq!(author, "Default Name <scoped@example.test>");
}

/// The release commit's author email, read under no user config.
fn release_author_email(lab: &Lab) -> String {
    work_jj(
        lab,
        std::path::Path::new("/dev/null"),
        &[
            "log",
            "--no-graph",
            "-r",
            "release/2026-08-04",
            "-T",
            "author.email()",
        ],
    )
}

#[test]
fn a_later_jj_config_path_overrides_an_earlier_one() {
    // Given: identity stated only in two `JJ_CONFIG` files, both setting
    // `user.email`. jj loads the paths in order, so the later one wins.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let unsigned = std::path::Path::new("/dev/null");
    work_jj(&lab, unsigned, &["config", "unset", "--repo", "user.name"]);
    work_jj(&lab, unsigned, &["config", "unset", "--repo", "user.email"]);
    let first = lab.temp_path().join("first.toml");
    let second = lab.temp_path().join("second.toml");
    std::fs::write(
        &first,
        "user.name = \"First\"\nuser.email = \"first@example.test\"\n",
    )
    .expect("write first config");
    std::fs::write(&second, "user.email = \"second@example.test\"\n").expect("write second config");
    let paths = std::env::join_paths([&first, &second]).expect("join JJ_CONFIG");

    // When: knives cuts the release under `JJ_CONFIG=first:second`.
    let output = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["cut", "release/2026-08-04"],
    )
    .env("JJ_CONFIG", &paths)
    .env_remove("JJ_USER")
    .env_remove("JJ_EMAIL")
    .output()
    .expect("run knives release cut");
    assert!(output.status.success(), "{output:?}");

    // Then: the cut carries the second file's email.
    assert_eq!(release_author_email(&lab), "second@example.test");
}

#[test]
fn a_cut_is_signed_by_a_signing_policy_scoped_to_the_environment() {
    // Given: the signing policy stated only inside a `[[--scope]]` that holds
    // when an environment variable is set — a condition jj judges for every
    // command, knives' own in-process writes included.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let signing = SigningConfig::new(lab.temp_path());
    let scoped = signing.write_with(
        "scoped-signing.toml",
        (
            "[[--scope]]\n--when.environments = [\"KNIVES_TEST_SIGNING\"]\n",
            "--scope.signing",
        ),
        &signing.public_key,
    );

    // When: knives cuts the release with that variable set.
    let output = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["cut", "release/2026-08-04"],
    )
    .env("JJ_CONFIG", &scoped)
    .env("KNIVES_TEST_SIGNING", "1")
    .output()
    .expect("run knives release cut");
    assert!(output.status.success(), "{output:?}");

    // Then: the scope applied, and the cut is signed with its key.
    assert_eq!(signing.signature_count(), 1, "{output:?}");
    assert_eq!(release_signature(&lab, &signing.config), "good");
}

#[test]
fn a_cut_whose_signing_key_cannot_be_reached_fails_and_publishes_nothing() {
    // Given: a signing policy whose key file does not exist. Writing the cut
    // unsigned would be the silent failure this policy exists to prevent.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let signing = SigningConfig::new(lab.temp_path());
    let broken = signing.write("broken.toml", &lab.temp_path().join("missing-key.pub"));
    let operations_before = operation_ids(&lab.work);

    // When: knives cuts the release under that policy.
    let output = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["cut", "release/2026-08-04"],
    )
    .env("JJ_CONFIG", &broken)
    .output()
    .expect("run knives release cut");

    // Then: the cut fails, and nothing reached the repository: no new
    // operation, and no release bookmark.
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(operation_ids(&lab.work), operations_before, "{output:?}");
    assert_eq!(
        work_jj(
            &lab,
            std::path::Path::new("/dev/null"),
            &[
                "log",
                "--no-graph",
                "-r",
                "present(release/2026-08-04)",
                "-T",
                "commit_id"
            ],
        ),
        "",
        "{output:?}"
    );
}

#[test]
fn a_release_plan_reads_nothing_about_who_is_asking() {
    // Given: a state file nobody can read. Resolving who is acting reads it (a
    // terminal user inside a fork is named by the fork's claims); a plan writes
    // nothing, so it must never ask.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    std::fs::write(home.path().join("state.json"), "{not json").expect("corrupt state");

    // When: the plan is asked for by an anonymous terminal user.
    let output = release_command(&lab, &home, ReleaseOutput::Text, &[])
        .output()
        .expect("run knives release");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);

    // Then: the plan renders (a first cut has nothing to repair yet); the
    // unreadable state is nobody's problem here.
    assert!(
        text.contains("the first cut has nothing to repair"),
        "stdout: {text}\nstderr: {errors}"
    );
    assert!(!errors.contains("state.json"), "stderr: {errors}");
    assert_ne!(
        output.status.code(),
        Some(3),
        "stdout: {text}\nstderr: {errors}"
    );

    // And: a cut, which writes the ledger in the asker's name, is stopped by it.
    let cut = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["cut", "release/2026-08-05"],
    )
    .output()
    .expect("run knives release cut");
    let errors = String::from_utf8_lossy(&cut.stderr);
    assert_eq!(cut.status.code(), Some(3), "stderr: {errors}");
    assert!(errors.contains("state.json"), "stderr: {errors}");
}

#[test]
fn a_cut_whose_record_fails_after_its_write_names_a_heading_held_twice_once() {
    // Given: alpha; beta, whose changelog's one `[Unreleased]` section holds
    // `### Added` twice; and a state file nobody can read, which the cut
    // reads to name who records its event, after it wrote the release.
    let lab = lab::Lab::new();
    let release = "release/2026-08-04";
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch(
        "feat/beta",
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- Beta's addition.\n\n### Added\n\n\
         - An earlier addition.\n",
    );
    let (home, _consumer) = release_test_home(&lab);
    std::fs::write(home.path().join("state.json"), "{not json").expect("corrupt state");

    // When: an anonymous terminal user cuts the release.
    let output = release_command(&lab, &home, ReleaseOutput::Text, &["cut", release])
        .output()
        .expect("run knives release cut");

    // Then: the command exits with the record's failure, the release is the
    // cut's write, and one line names the file and the heading, for it.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stderr.contains("state.json"), "{stderr}");
    let parents = release_parents(&lab, release);
    assert_eq!(parents.len(), 2, "{stdout}");
    assert!(parents.contains(&commit_at(&lab, "feat/beta")), "{stdout}");
    assert_eq!(
        stdout.matches("[Unreleased] holds").count(),
        1,
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains(
            "  CHANGELOG.md: [Unreleased] holds `### Added` twice; knives changed no line for \
             it; join them by hand before you push\n"
        ),
        "{stdout}"
    );
}

#[test]
fn the_base_parent_is_not_stale_when_a_member_rebases_onto_the_advanced_trunk() {
    // Given: a release whose first parent is the bookmarkless shared base, and
    // one member rebased past it onto the advanced upstream — legitimate
    // upkeep, not a defect: a PR branch is expected to track the trunk it
    // will land on.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    lab.advance_origin_branch("main", "origin advance\n");
    lab.jj_work(["git", "fetch", "--remote", "origin"]);
    lab.advance_upstream("upstream advance\n");
    lab.rebase_and_force_push("feat/beta");
    let (home, _consumer) = release_test_home(&lab);

    // When: the release is planned.
    let output = knives_release(&lab, &home, &[]);
    let text = String::from_utf8_lossy(&output.stdout).to_string();

    // Then: the bookmarkless base is not reported as a stale parent.
    assert!(
        !text.contains("carries no bookmark"),
        "base parent misread as stale: {text}"
    );
    // And: rebasing a member onto the advanced trunk is not itself a finding:
    // no per-branch `!! branch …` line names either member.
    assert!(
        !text
            .lines()
            .any(|line| line.trim_start().starts_with("!! branch ")),
        "a rebased member was reported as a per-branch finding: {text}"
    );
}

#[test]
fn older_upstream_release_parent_is_reported_as_a_superseded_base() {
    // Given: a release that accumulated the old and newer upstream-trunk positions.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let base0 = lab.revision(&lab.work, "main@upstream", "commit_id");
    lab.advance_upstream("upstream advance\n");
    let base1 = lab.revision(&lab.work, "main@upstream", "commit_id");
    lab.jj_work([
        "new",
        "-r",
        base0.trim(),
        "-r",
        base1.trim(),
        "-r",
        "feat/alpha",
        "-m",
        "release/2026-08-04",
    ]);
    lab.jj_work(["bookmark", "create", "release/2026-08-04", "-r", "@"]);
    lab.jj_work(["new"]);
    let (home, _consumer) = release_test_home(&lab);

    // When: the release plan is rendered.
    let output = knives_release(&lab, &home, &[]);
    let text = String::from_utf8_lossy(&output.stdout);

    // Then: the obsolete trunk parent is explicitly classified for repair.
    assert!(
        text.contains("older upstream base superseded by"),
        "superseded base not reported: {text}"
    );
}

#[test]
fn a_cut_is_flat_and_carries_its_provenance() {
    // A release must be a flat merge of exactly the parents intended. The
    // failure this guards is silent: a cut that dropped a parent looks exactly
    // like one that did not, until work goes missing downstream.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");

    let alpha =
        knives::ids::CommitId::new(lab.revision(&lab.work, "feat/alpha", "commit_id").trim());
    let beta = knives::ids::CommitId::new(lab.revision(&lab.work, "feat/beta", "commit_id").trim());

    let request = knives::commands::release::Cut {
        name: "release/2026-07-30".to_owned(),
        parents: vec![alpha.clone(), beta.clone()],
        provenance: vec![
            (alpha, "pull/10/head".to_owned()),
            (beta, "feat/beta".to_owned()),
        ],
    };
    let created =
        knives::commands::release::cut(&lab.work, &request, &ReleaseScheme::Dated).expect("cut");

    // Flat: exactly two parents, no nested integration node.
    let parents = knives::jj::Repo::open(&lab.work)
        .expect("open")
        .parents_of(created.as_str())
        .expect("parents");
    assert_eq!(parents.len(), 2, "a release must be flat");

    // The dated name points at it, and the provenance rode along.
    let named = lab.revision(&lab.work, "release/2026-07-30", "commit_id");
    assert_eq!(named.trim(), created.as_str());
    let message = lab.revision(&lab.work, created.as_str(), "description");
    assert!(
        message.contains("from pull/10/head"),
        "provenance was lost: {message}"
    );
}

#[test]
fn a_cut_refuses_when_the_merge_did_not_get_the_parents_it_asked_for() {
    // The refusal was untested: the whole ensure! block could be deleted and the
    // flatness test still passed. jj dedupes duplicate parents, so asking for
    // the same commit twice produces a merge with fewer parents than requested,
    // which is exactly the "a branch's work was dropped" shape.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let alpha =
        knives::ids::CommitId::new(lab.revision(&lab.work, "feat/alpha", "commit_id").trim());

    let request = knives::commands::release::Cut {
        name: "release/2026-07-30".to_owned(),
        parents: vec![alpha.clone(), alpha.clone()],
        provenance: vec![(alpha, "feat/alpha".to_owned())],
    };
    let outcome = knives::commands::release::cut(&lab.work, &request, &ReleaseScheme::Dated);
    assert!(
        outcome.is_err(),
        "a parent-count mismatch must refuse, got {outcome:?}"
    );

    // And the dated name was not set on a bad cut. Asked of the bookmark list,
    // because resolving a bookmark that rightly does not exist is an error.
    let names = knives::jj::Repo::open(&lab.work)
        .expect("open")
        .bookmark_tips()
        .expect("tips");
    assert!(
        !names
            .keys()
            .any(|reference| reference.branch().as_str() == "release/2026-07-30"),
        "a refused cut still claimed the name"
    );
}

#[test]
fn fixed_previous_position_keeps_the_published_remote_after_a_local_cut() {
    // Given: a fixed integration cut published to origin, then advanced only locally.
    let lab = lab::Lab::new();
    lab.branch("integration", "integration.txt", "published\n");
    lab.push_branch("integration");
    let published = Repo::open(&lab.work)
        .expect("open published repo")
        .resolve_commit("integration@origin")
        .expect("published integration tip");
    lab.jj_work(["new", "-r", "integration", "-m", "local integration cut"]);
    std::fs::write(lab.work.join("integration.txt"), "local cut\n").expect("write local cut");
    lab.jj_work(["bookmark", "set", "integration", "-r", "@"]);
    lab.jj_work(["new"]);
    let entry = RepoEntry {
        release_branch: Some("integration".to_owned()),
        ..RepoEntry::new(
            lab.upstream.display().to_string(),
            lab.work.display().to_string(),
        )
    };
    let repo = Repo::open(&lab.work).expect("open after local cut");
    let local = repo
        .resolve_commit("integration")
        .expect("local integration tip");

    // When: the previous fixed release position is read after the local cut.
    let previous = knives::commands::release::previous_position(&repo, &entry);

    // Then: it is the unchanged published remote, not the new local cut.
    assert_ne!(local, published);
    assert_eq!(previous, Some(("integration@origin".to_owned(), published)));
}

#[test]
fn a_fixed_release_branch_is_cut_in_place_and_its_previous_position_is_the_old_cut() {
    // Given: a fork with one feature branch and a fixed integration branch scheme.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "one\n");
    let entry = lab.repo_entry_with_release_branch("integration");
    let scheme = entry.release_scheme();

    // When: the first fixed cut is made and pushed.
    let opened = Repo::open(lab.work_path()).expect("open");
    let carried = knives::release_model::carried_branches(&opened, entry.trunk(), &scheme)
        .expect("carried branches");
    let trunk = opened
        .resolve_commit(&entry.trunk_ref())
        .expect("upstream trunk");
    let mut parents = vec![trunk];
    parents.extend(carried.into_iter().map(|(_, commit)| commit));
    let first = knives::commands::release::cut(
        lab.work_path(),
        &knives::commands::release::Cut {
            name: "integration".to_owned(),
            parents,
            provenance: vec![],
        },
        &scheme,
    )
    .expect("first cut");
    lab.push_branch("integration");
    lab.fetch_work();

    // MANDATORY reopen: Repo::open reads state at call time, and the first handle
    // predates the push/fetch that made integration@origin available locally.
    let opened = Repo::open(lab.work_path()).expect("reopen after fetch");
    let previous = knives::commands::release::previous_position(&opened, &entry)
        .expect("a pushed cut is a previous position");

    // Then: the remote-tracking ref is the old cut before any subsequent push.
    assert_eq!(
        previous,
        ("integration@origin".to_owned(), first.clone()),
        "the old cut is the previous release"
    );

    lab.branch("feat/beta", "beta.txt", "two\n");
    let opened = Repo::open(lab.work_path()).expect("reopen for second cut");
    let carried = knives::release_model::carried_branches(&opened, entry.trunk(), &scheme)
        .expect("carried branches for second cut");
    let trunk = opened
        .resolve_commit(&entry.trunk_ref())
        .expect("upstream trunk for second cut");
    let mut parents = vec![trunk];
    parents.extend(carried.into_iter().map(|(_, commit)| commit));
    let second = knives::commands::release::cut(
        lab.work_path(),
        &knives::commands::release::Cut {
            name: "integration".to_owned(),
            parents,
            provenance: vec![],
        },
        &scheme,
    )
    .expect("second fixed cut may move integration sideways");
    let opened = Repo::open(lab.work_path()).expect("reopen after second cut");

    assert_eq!(
        opened
            .resolve_commit("integration")
            .expect("integration tip"),
        second,
        "the fixed bookmark advances to the fresh flat merge"
    );
    assert_eq!(
        knives::commands::release::previous_position(&opened, &entry),
        Some(("integration@origin".to_owned(), first)),
        "the still-unpushed second cut keeps the first published cut as previous"
    );
}

#[test]
fn a_fixed_cut_with_a_published_unrecorded_composition_records_instead_of_refusing() {
    // Given: a fixed release cut whose first recorded composition is published.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    std::fs::remove_file(home.path().join("local-consumer")).expect("remove local consumer");
    let registry = home.path().join("repos.toml");
    let config = std::fs::read_to_string(&registry).expect("read registry");
    std::fs::write(
        &registry,
        format!("{config}release_branch = \"integration\"\n"),
    )
    .expect("configure fixed release branch");
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{first:?}");
    lab.push_branch("integration");
    lab.fetch_work();
    let first_published = commit_at(&lab, "integration@origin");

    // When: a composition edit is pushed before a cut records it.
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{included:?}");
    let published = commit_at(&lab, "integration");
    assert_ne!(
        published, first_published,
        "include must move the composition"
    );
    lab.push_branch("integration");
    lab.fetch_work();
    assert_eq!(commit_at(&lab, "integration@origin"), published);

    // Then: cut records the published composition without moving its bookmark.
    let recorded = knives_release(&lab, &home, &["cut"]);
    let stdout = String::from_utf8_lossy(&recorded.stdout);
    assert!(
        recorded.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&recorded.stderr)
    );
    assert!(
        stdout.contains(&format!(
            "demo: recorded published composition integration@origin ({}) as the cut; previous recorded cut integration was {}",
            published.short(),
            first_published.short()
        )),
        "{stdout}"
    );
    assert_eq!(commit_at(&lab, "integration"), published);
    assert_eq!(commit_at(&lab, "integration@origin"), published);
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    let cut = entries
        .iter()
        .rev()
        .find(|entry| {
            entry.subject.as_deref() == Some("integration")
                && entry.text.starts_with("cut integration as ")
        })
        .unwrap_or_else(|| panic!("no recorded fixed cut: {entries:?}"));
    assert_eq!(
        cut.evidence.first().map(String::as_str),
        Some(published.as_str()),
        "the record-only cut must anchor its evidence at the published composition"
    );
    let mut recorded_members: Vec<&str> = cut.evidence[1..].iter().map(String::as_str).collect();
    recorded_members.sort_unstable();
    let alpha = lab.revision(&lab.work, "feat/alpha", "commit_id");
    let beta = lab.revision(&lab.work, "feat/beta", "commit_id");
    let mut published_members = [alpha.trim(), beta.trim()];
    published_members.sort_unstable();
    assert_eq!(
        recorded_members, published_members,
        "the record-only cut must record the members the published composition carries"
    );

    // And: once recorded, the identical published composition keeps the usual refusal.
    let repeated = knives_release(&lab, &home, &["cut"]);
    let repeated_stdout = String::from_utf8_lossy(&repeated.stdout);
    assert_eq!(
        repeated.status.code(),
        Some(i32::from(knives::cli::Exit::Incomplete.code())),
        "{repeated_stdout}"
    );
    assert!(
        repeated_stdout.contains(&format!(
            "demo: refusing to cut integration: identical to integration@origin ({}); nothing to cut\n",
            published.short()
        )),
        "{repeated_stdout}"
    );
}

#[test]
fn a_fixed_cut_records_a_published_composition_that_has_no_recorded_cut_yet() {
    // Given: a fixed release whose bookmark is published but whose ledger has
    // never recorded a cut (an adopted branch, or a ledger started fresh).
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    std::fs::remove_file(home.path().join("local-consumer")).expect("remove local consumer");
    let registry = home.path().join("repos.toml");
    let config = std::fs::read_to_string(&registry).expect("read registry");
    std::fs::write(
        &registry,
        format!("{config}release_branch = \"integration\"\n"),
    )
    .expect("configure fixed release branch");
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{first:?}");
    lab.push_branch("integration");
    lab.fetch_work();
    let published = commit_at(&lab, "integration@origin");
    let ledger_dir = home.path().join("ledger").join("demo");
    std::fs::remove_dir_all(&ledger_dir).expect("forget every recorded cut");

    // When: cut runs with local == origin and nothing recorded.
    let recorded = knives_release(&lab, &home, &["cut"]);
    let stdout = String::from_utf8_lossy(&recorded.stdout);

    // Then: the published composition is recorded as the first cut.
    assert!(
        recorded.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&recorded.stderr)
    );
    assert!(
        stdout.contains(&format!(
            "demo: recorded published composition integration@origin ({}) as the cut; no previous recorded cut",
            published.short()
        )),
        "{stdout}"
    );
    assert_eq!(commit_at(&lab, "integration@origin"), published);
    let entries = knives::ledger::Ledger::at(ledger_dir)
        .read()
        .expect("read ledger")
        .entries;
    let cut = entries
        .iter()
        .rev()
        .find(|entry| {
            entry.subject.as_deref() == Some("integration")
                && entry.text.starts_with("cut integration as ")
        })
        .unwrap_or_else(|| panic!("no recorded fixed cut: {entries:?}"));
    assert_eq!(
        cut.evidence.first().map(String::as_str),
        Some(published.as_str())
    );
}

/// The release-test home with the fixed release branch `integration` and no
/// local consumer.
fn fixed_release_home(lab: &Lab) -> tempfile::TempDir {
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

/// `integration` composed outside knives as a compose script makes a
/// release: one merge whose first parent is the release in hand, then
/// `feat/alpha`, `feat/beta` and `feat/gamma`, four parents in all, not
/// pushed. Returns its commit.
fn compose_by_hand(lab: &Lab) -> knives::ids::CommitId {
    lab.jj_work([
        "new",
        "-r",
        "integration",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/gamma",
        "-m",
        "integration, composed by hand",
    ]);
    lab.jj_work(["bookmark", "set", "integration", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    assert_eq!(release_parents(lab, "integration").len(), 4);
    commit_at(lab, "integration")
}

/// Push `integration` and fetch it back. Returns the publish remote's
/// commit of it, which is the local one.
fn publish_integration(lab: &Lab) -> knives::ids::CommitId {
    lab.push_branch("integration");
    lab.fetch_work();
    let published = commit_at(lab, "integration@origin");
    assert_eq!(commit_at(lab, "integration"), published);
    published
}

/// [`compose_by_hand`], then [`publish_integration`].
fn publish_a_release_made_by_hand(lab: &Lab) -> knives::ids::CommitId {
    let composed = compose_by_hand(lab);
    let published = publish_integration(lab);
    assert_eq!(published, composed);
    published
}

/// The newest event the fork's ledger records about `integration`.
fn newest_integration_event(home: &tempfile::TempDir) -> knives::ledger::Entry {
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    entries
        .into_iter()
        .rev()
        .find(|entry| entry.subject.as_deref() == Some("integration"))
        .expect("an event of integration")
}

/// The release-drift findings of `knives --json audit demo --no-github`,
/// run against the lab's own origin with the same ledger; the registry is
/// put back afterwards.
fn release_drifts(lab: &Lab, home: &tempfile::TempDir) -> Vec<serde_json::Value> {
    let registry = home.path().join("repos.toml");
    let configured = std::fs::read_to_string(&registry).expect("read registry");
    std::fs::write(
        &registry,
        configured.replace(
            "origin = \"https://forge.invalid/acme/work.git\"",
            &format!("origin = \"{}\"", lab.temp_origin().display()),
        ),
    )
    .expect("point the registry at the lab's origin");
    let output = knives(lab, home, &["--json", "audit", "demo", "--no-github"]);
    std::fs::write(&registry, configured).expect("restore the registry");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("audit emits JSON ({error}): {}", both_streams(&output)));
    report["findings"]
        .as_array()
        .map(|findings| {
            findings
                .iter()
                .filter(|finding| finding["kind"] == "release-drift")
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_fixed_cut_records_the_published_merge_whose_first_parent_is_the_previous_cut() {
    // Given: a fixed release branch cut by knives and pushed, then the
    // branch composed by hand as one merge of four parents, the previous cut
    // first, and pushed: the shape a compose script publishes.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    lab.push_branch("integration");
    lab.fetch_work();
    let cut = commit_at(&lab, "integration");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let published = publish_a_release_made_by_hand(&lab);

    // When: a plain cut runs.
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: it records the published commit, makes no commit, and moves no
    // bookmark.
    let out = both_streams(&output);
    assert_ne!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: recorded published composition integration@origin ({}) as the cut; previous \
             recorded cut integration was {}",
            published.short(),
            cut.short()
        )),
        "{out}"
    );
    assert_eq!(commit_at(&lab, "integration"), published, "{out}");
    assert_eq!(commit_at(&lab, "integration@origin"), published);

    // And: its event names the published commit, its three members, and
    // the previous cut as a carrier, never a member.
    let event = newest_integration_event(&home);
    assert_eq!(event.evidence.first(), Some(&published.as_str().to_owned()));
    let mut members: Vec<&str> = event.evidence[1..].iter().map(String::as_str).collect();
    members.sort_unstable();
    let mut wanted = ["feat/alpha", "feat/beta", "feat/gamma"]
        .map(|branch| lab.revision(lab.work_path(), branch, "commit_id"));
    wanted.sort_unstable();
    assert_eq!(
        members,
        wanted
            .iter()
            .map(|commit| commit.trim())
            .collect::<Vec<_>>()
    );
    assert!(
        event
            .parents
            .iter()
            .any(|parent| parent.commit == cut.as_str()
                && parent.branches == ["integration earlier write (carrier, not a member)"]),
        "{event:?}"
    );
    assert!(
        event.text.contains(&format!(
            "; carries integration's earlier write(s), not members: {}",
            cut.short()
        )),
        "{}",
        event.text
    );

    // And: once recorded, the same cut has nothing to do.
    let repeated = knives_release(&lab, &home, &["cut"]);
    let repeated_out = both_streams(&repeated);
    assert_eq!(repeated.status.code(), Some(3), "{repeated_out}");
    assert!(
        repeated_out.contains(&format!(
            "demo: refusing to cut integration: identical to integration@origin ({}); nothing to \
             cut",
            published.short()
        )),
        "{repeated_out}"
    );
}

#[test]
fn a_fixed_cut_records_a_composition_with_more_keepers_than_one_argument_can_hold() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    lab.push_branch("integration");
    lab.fetch_work();
    let previous = commit_at(&lab, "integration");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let published = publish_a_release_made_by_hand(&lab);

    // Import distinct, bookmarked commits in one Git operation. Each is a
    // keeper, but none is a parent of the composition being recorded.
    let git_dir = lab.jj_work_output(["git", "root"]);
    let base = commit_at(&lab, "main@upstream");
    let mut import = Command::new("git")
        .args(["--git-dir", &git_dir, "fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start git fast-import");
    {
        let mut input = std::io::BufWriter::new(import.stdin.take().expect("import stdin"));
        for index in 0..3_300 {
            let message = format!("keeper {index}");
            writeln!(
                input,
                "commit refs/heads/keeper-{index}\ncommitter Lab <lab@example.test> 1 +0000\ndata {}\n{message}\nfrom {}\n",
                message.len(),
                base.as_str()
            )
            .expect("write fixture commit");
        }
    }
    let imported = import.wait_with_output().expect("finish git fast-import");
    assert!(imported.status.success(), "{imported:?}");
    lab.jj_work(["git", "import"]);

    let repo = Repo::open(lab.work_path()).expect("open work checkout");
    let tips = repo.bookmark_tips().expect("read bookmark tips");
    let mut entry = lab::lab_entry(&lab);
    entry.release_branch = Some("integration".to_owned());
    let keep = knives::commands::release::cut_keepers(&repo, &entry, &tips, &previous)
        .expect("read keepers");
    assert!(
        keep.iter().map(|id| id.as_str().len() + 1).sum::<usize>() > 131_072,
        "the fixture must exceed the per-argument limit"
    );

    let output = knives_release(&lab, &home, &["cut"]);
    let out = both_streams(&output);
    assert!(output.status.success(), "{out}");
    assert_eq!(commit_at(&lab, "integration"), published, "{out}");
    assert_eq!(
        newest_integration_event(&home).evidence.first(),
        Some(&published.as_str().to_owned())
    );
    assert_large_orphan_sets(&lab, &tips, &published);
}

fn assert_large_orphan_sets(
    lab: &Lab,
    tips: &knives::detect::BookmarkTips,
    published: &knives::ids::CommitId,
) {
    use knives::commands::release::{OrphanedCommitInput, orphaned_commits};
    use knives::ids::{BookmarkRef, BranchName};
    // Only the final keeper covers `published`. A separate descendant of
    // alpha remains an orphan even with all 3,300 unrelated keepers.
    let alpha = commit_at(lab, "feat/alpha");
    lab.jj_work(["new", "-r", alpha.as_str(), "-m", "orphaned descendant"]);
    std::fs::write(lab.work_path().join("orphan.txt"), "orphan\n").expect("write orphan");
    lab.jj_work(["bookmark", "create", "orphan-descendant", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let orphan = commit_at(lab, "orphan-descendant");
    let no_dates = std::collections::BTreeMap::new();
    let entry = knives::config::RepoEntry::new("u", "o");
    let repo = knives::jj::Repo::open(lab.work_path()).expect("open the work checkout");
    let query_keepers = |keepers: &[_]| {
        orphaned_commits(OrphanedCommitInput {
            repo: &repo,
            previous: &alpha,
            keep: keepers,
            moved: &[],
            tips: &no_dates,
            entry: &entry,
        })
    };
    let small_keepers = query_keepers(std::slice::from_ref(published)).expect("small keepers");
    assert!(small_keepers.contains(&orphan));
    assert!(!small_keepers.contains(published));
    let mut many_keepers: Vec<_> = tips
        .iter()
        .filter_map(|(reference, commit)| match reference {
            BookmarkRef::Local(branch) if branch.as_str().starts_with("keeper-") => {
                Some(commit.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(many_keepers.len(), 3_300);
    many_keepers.push(published.clone());
    assert_eq!(
        query_keepers(&many_keepers).expect("large keepers"),
        small_keepers
    );

    // Dated release ids use a second list in the same orphan query. Adding
    // unrelated dated releases must not change the small query's result.
    let one_keeper = [alpha.clone()];
    let mut dated = std::collections::BTreeMap::new();
    let published_ref = BookmarkRef::Local(BranchName::new("release/2026-08-04.99999"));
    let query = |tips: &_| {
        orphaned_commits(OrphanedCommitInput {
            repo: &repo,
            previous: &alpha,
            keep: &one_keeper,
            moved: &[],
            tips,
            entry: &entry,
        })
    };
    let without_dates = query(&dated).expect("query without dated releases");
    assert!(without_dates.contains(published));
    dated.insert(published_ref, published.clone());
    let small = query(&dated).expect("query with one dated release");
    assert!(!small.contains(published));
    for (reference, commit) in tips {
        if let BookmarkRef::Local(branch) = reference
            && let Some(number) = branch.as_str().strip_prefix("keeper-")
        {
            dated.insert(
                BookmarkRef::Local(BranchName::new(format!("release/2026-08-04.{number}"))),
                commit.clone(),
            );
        }
    }
    assert!(dated.len() >= 3_300, "dated releases: {}", dated.len());
    assert_eq!(query(&dated).expect("large dated-release query"), small);
}

#[test]
fn a_fixed_cut_of_a_published_commit_edited_by_hand_records_it_unchecked_and_makes_nothing() {
    // Given: a fixed release branch cut by knives and pushed, then the branch
    // composed by hand as one merge with `alpha.txt` edited in the merge
    // itself, and pushed. A cut of the composition in hand would make that
    // tree on those parents, its earlier write left out.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    lab.push_branch("integration");
    lab.fetch_work();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose_by_hand(&lab);
    lab.jj_work(["edit", "integration"]);
    std::fs::write(
        lab.work_path().join("alpha.txt"),
        "alpha, edited in the merge\n",
    )
    .expect("edit the merge");
    lab.jj_work(["new", "-r", "main@origin"]);
    let published = publish_integration(&lab);
    let ledger = || {
        knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
            .read()
            .expect("read ledger")
            .entries
            .len()
    };
    let before = ledger();

    // When: a plain cut runs.
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: it records the published commit, says knives could not check
    // it against its recorded writes and that the cut records it as it is
    // (the event carries the unchecked mark), never that the maintainer
    // must edit the composition first; writes one event, makes no commit,
    // and leaves the bookmark on it.
    let out = both_streams(&output);
    assert_ne!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: recorded published composition integration@origin ({}) as the cut",
            published.short()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "demo: knives could not check integration at {} against its recorded writes: its \
             members match no recorded write, so they changed outside knives; knives did not \
             fetch; a cut records its composition as it is, the cut's event marked unchecked\n",
            published.short()
        )) && !out.contains("make the change with"),
        "{out}"
    );
    assert_eq!(ledger(), before + 1, "{out}");
    assert_eq!(commit_at(&lab, "integration"), published, "{out}");
}

/// What [`unpushed_cut_lab`] makes: the lab and home, the first cut, the cut
/// the publish remote never held, and the published commit.
struct UnpushedCut {
    lab: Lab,
    home: tempfile::TempDir,
    cut: knives::ids::CommitId,
    wrong: knives::ids::CommitId,
    published: knives::ids::CommitId,
}

impl UnpushedCut {
    /// How many entries the fork's ledger holds.
    fn events(&self) -> usize {
        knives::ledger::Ledger::at(self.home.path().join("ledger").join("demo"))
            .read()
            .expect("read ledger")
            .entries
            .len()
    }
}

/// A fixed release branch cut by knives and pushed; then the branch composed
/// by hand of the previous cut, `feat/alpha`, `feat/beta` and `feat/gamma`;
/// then a cut of the three members alone that the publish remote's history
/// does not hold. A fixed branch's cut now records only
/// the publish remote's commit, so that cut is made by pushing a composition
/// afresh of the three members and recording it, then pushing the
/// composition by hand over it: the remote's history no longer holds it.
/// That cut is then abandoned. The ledger's newest write is the cut the
/// remote's history does not hold.
fn unpushed_cut_lab() -> UnpushedCut {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    lab.push_branch("integration");
    lab.fetch_work();
    let cut = commit_at(&lab, "integration");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let composed = compose_by_hand(&lab);
    // A bookmark keeps the composition out of the cut's orphan gate.
    lab.jj_work(["bookmark", "create", "keep", "-r", composed.as_str()]);
    let wrong = compose_integration(&lab, &["feat/alpha", "feat/beta", "feat/gamma"]);
    publish_integration(&lab);
    let recorded = knives_release(&lab, &home, &["cut"]);
    assert_ne!(
        recorded.status.code(),
        Some(3),
        "{}",
        both_streams(&recorded)
    );
    assert_eq!(
        newest_integration_event(&home).evidence.first(),
        Some(&wrong.as_str().to_owned()),
        "fixture: the fresh composition is the newest recorded write"
    );
    lab.jj_work(["bookmark", "delete", "keep"]);
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        composed.as_str(),
        "--allow-backwards",
    ]);
    let published = publish_integration(&lab);
    assert_eq!(published, composed);
    lab.jj_work(["abandon", wrong.as_str()]);
    assert!(
        !release_drifts(&lab, &home).is_empty(),
        "control: the audit reads the unpushed cut as the newest"
    );
    UnpushedCut {
        lab,
        home,
        cut,
        wrong,
        published,
    }
}

#[test]
fn a_fixed_cut_over_an_abandoned_write_never_pushed_is_refused_naming_corrects() {
    // Given: [`unpushed_cut_lab`].
    let state = unpushed_cut_lab();
    let (lab, home, before) = (&state.lab, &state.home, state.events());

    // When: a plain cut runs.
    let refused = knives_release(lab, home, &["cut"]);

    // Then: it is refused, naming the unpushed cut and `--corrects`, and
    // nothing is written or moved.
    let out = both_streams(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut integration: its newest write, the recorded cut {}, is \
             abandoned and not in integration@origin ({})'s history, so the publish remote never \
             held it; `knives release cut --corrects {}` withdraws it and records {} in its \
             place; nothing was written",
            state.wrong.short(),
            state.published.short(),
            state.wrong.short(),
            state.published.short()
        )),
        "{out}"
    );
    assert_eq!(state.events(), before, "{out}");
    assert_eq!(commit_at(lab, "integration"), state.published, "{out}");

    // When: --corrects names another write.
    let other = knives_release(lab, home, &["cut", "--corrects", state.cut.as_str()]);

    // Then: it is refused, naming the newest write, and nothing is written.
    let other_out = both_streams(&other);
    assert_eq!(other.status.code(), Some(3), "{other_out}");
    assert!(
        other_out.contains(&format!(
            "integration's newest write is the recorded cut {}, and --corrects withdraws only \
             that one",
            state.wrong.short()
        )),
        "{other_out}"
    );
    assert_eq!(state.events(), before, "{other_out}");
}

#[test]
fn a_fixed_cut_with_corrects_withdraws_the_write_never_pushed_and_records_the_published_commit() {
    // Given: [`unpushed_cut_lab`].
    let state = unpushed_cut_lab();
    let (lab, home, before) = (&state.lab, &state.home, state.events());
    let (wrong, published) = (&state.wrong, &state.published);

    // When: the cut runs with --corrects naming the unpushed cut.
    let corrected = knives_release(lab, home, &["cut", "--corrects", wrong.as_str()]);

    // Then: the ledger withdraws that cut, then records the published commit
    // after the cut it follows; the audit finds no drift; and the bookmark
    // stays.
    let out = both_streams(&corrected);
    assert_ne!(corrected.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: recorded published composition integration@origin ({}) as the cut; previous \
             recorded cut integration was {}",
            published.short(),
            state.cut.short()
        )),
        "{out}"
    );
    // And: the withdrawal's line is printed, saying the published commit
    // carries every member of the withdrawn cut.
    assert!(
        out.contains(&format!(
            "demo: withdrew integration's recorded write (a cut) {}: integration@origin never \
             held it, and the cut of {} records the published commit in its place; {} carries \
             every member of it\n",
            wrong.short(),
            published.short(),
            published.short()
        )),
        "{out}"
    );
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    assert_eq!(entries.len(), before + 2, "{out}");
    let withdrawal = &entries[entries.len() - 2];
    assert!(
        withdrawal.text.starts_with(&format!(
            "withdrew integration's recorded write (a cut) {}: integration@origin never held it",
            wrong.short()
        )),
        "{}",
        withdrawal.text
    );
    assert_eq!(
        withdrawal.evidence,
        [wrong.as_str().to_owned(), published.as_str().to_owned()]
    );
    let recorded = &entries[entries.len() - 1];
    assert_eq!(
        recorded.evidence.first(),
        Some(&published.as_str().to_owned())
    );
    let drifts = release_drifts(lab, home);
    assert!(drifts.is_empty(), "{drifts:?}");
    assert_eq!(commit_at(lab, "integration"), *published);

    // And: the same correction again is refused, as the published commit is
    // the newest write now, and a plain cut has nothing to do.
    let again = knives_release(lab, home, &["cut", "--corrects", wrong.as_str()]);
    assert_eq!(again.status.code(), Some(3), "{}", both_streams(&again));
    let plain = knives_release(lab, home, &["cut"]);
    let plain_out = both_streams(&plain);
    assert_eq!(plain.status.code(), Some(3), "{plain_out}");
    assert!(plain_out.contains("nothing to cut"), "{plain_out}");
}

/// What [`unpushed_edit_chain_lab`] makes.
struct UnpushedEditChain {
    lab: Lab,
    home: tempfile::TempDir,
    /// The first cut, which the publish remote's history holds.
    cut: knives::ids::CommitId,
    /// The `include` of `feat/delta`, made on the first cut.
    include: knives::ids::CommitId,
    /// The commit of `feat/delta` that the include holds, which no bookmark
    /// holds once the branch moves on.
    included_delta: knives::ids::CommitId,
    /// The `advance` of `feat/delta`, made on the include: the newest
    /// recorded write.
    advance: knives::ids::CommitId,
    /// The commit of `feat/delta` that the advance holds, its tip.
    advanced_delta: knives::ids::CommitId,
    /// The publish remote's commit of `integration`, composed by hand.
    published: knives::ids::CommitId,
}

/// [`first_fixed_cut`]; then two edits of `integration`, each made on the
/// one before and neither pushed: `feat/delta` included, then extended and
/// advanced. Then the branch moved back to the first cut, composed by hand
/// of it, `feat/alpha`, `feat/beta` and `feat/gamma` ([`compose_by_hand`]),
/// and pushed: the publish remote's commit is beside the edits and carries
/// no commit of `feat/delta`. The work checkout made both edits and
/// abandoned both: the advance abandoned the include it was written over,
/// and the advance is abandoned by hand. The ledger's newest write is the
/// advance, then the include, then the first cut.
fn unpushed_edit_chain_lab() -> UnpushedEditChain {
    let (lab, home, cut) = first_fixed_cut();
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let include = commit_at(&lab, "integration");
    let included_delta = commit_at(&lab, "feat/delta");
    lab::extend_branch(&lab, "feat/delta", "delta.txt", "delta\nmore\n");
    let advanced = knives_release(&lab, &home, &["advance", "feat/delta"]);
    assert!(advanced.status.success(), "{}", both_streams(&advanced));
    let advance = commit_at(&lab, "integration");
    let advanced_delta = commit_at(&lab, "feat/delta");
    assert!(
        !lab::is_visible(&lab, &include),
        "fixture: the advance abandoned the include it was written over"
    );
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        cut.as_str(),
        "--allow-backwards",
    ]);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let published = publish_a_release_made_by_hand(&lab);
    lab.jj_work(["abandon", advance.as_str()]);
    assert!(
        !lab::is_visible(&lab, &advance),
        "fixture: nothing keeps the advance visible"
    );
    assert_eq!(
        integration_writes(&home),
        [advance.clone(), include.clone(), cut.clone()],
        "fixture: the advance, then the include, then the first cut"
    );
    UnpushedEditChain {
        lab,
        home,
        cut,
        include,
        included_delta,
        advance,
        advanced_delta,
        published,
    }
}

#[test]
fn a_fixed_cut_with_corrects_withdraws_a_chain_of_unpushed_edits() {
    // Given: [`unpushed_edit_chain_lab`]: the newest recorded write is an
    // `advance` made on an `include`, neither pushed, and the publish
    // remote's commit is a composition by hand beside them.
    let state = unpushed_edit_chain_lab();
    let (lab, home, before) = (&state.lab, &state.home, ledger_len(&state.home));
    let (published, advance, cut) = (&state.published, &state.advance, &state.cut);

    // When: a plain cut runs.
    let plain = knives_release(lab, home, &["cut"]);

    // Then: it is refused, naming the advance and `--corrects` for it, and
    // nothing is written.
    let plain_out = both_streams(&plain);
    assert_eq!(plain.status.code(), Some(3), "{plain_out}");
    assert!(
        plain_out.contains(&format!(
            "demo: refusing to cut integration: its newest write, the recorded edit {a}, is \
             abandoned and not in integration@origin ({p})'s history, so the publish remote never \
             held it; `knives release cut --corrects {a}` withdraws it and records {p} in its \
             place; nothing was written",
            a = advance.short(),
            p = published.short()
        )),
        "{plain_out}"
    );
    assert_eq!(ledger_len(home), before, "{plain_out}");

    // When: the cut runs with --corrects naming the advance.
    let corrected = knives_release(lab, home, &["cut", "--corrects", advance.as_str()]);

    // Then: it is not refused for the include the advance was made on, and
    // records the published commit after the first cut.
    let out = both_streams(&corrected);
    assert_ne!(
        corrected.status.code(),
        Some(3),
        "{out}\nintegration's recorded writes, newest first: {:?}",
        integration_writes(home)
    );
    assert!(
        out.contains(&format!(
            "demo: recorded published composition integration@origin ({}) as the cut; previous \
             recorded cut integration was {}",
            published.short(),
            cut.short()
        )),
        "{out}"
    );
    // And: it prints the withdrawal of each edit, naming the commit of
    // `feat/delta` that edit holds, which the published commit does not
    // carry: the advance's with its bookmark, the include's, which no
    // bookmark holds now, by its commit alone.
    let tip = format!("feat/delta@{}", state.advanced_delta.short());
    for (edit, delta) in [
        (advance, tip.as_str()),
        (&state.include, state.included_delta.short()),
    ] {
        assert!(
            out.contains(&format!(
                "demo: withdrew integration's recorded write (an edit) {}: integration@origin \
                 never held it, and the cut of {p} records the published commit in its place; \
                 {p} does not carry 1 member(s) of it: {delta}\n",
                edit.short(),
                p = published.short()
            )),
            "{out}"
        );
    }
    // And: the ledger gains a withdrawal of each edit, the advance first,
    // each with its edit first in its evidence, then the record of the
    // published commit. Read again, the published commit is the newest
    // write, over the first cut; the audit finds no drift, and the bookmark
    // stays.
    let entries = ledger_entries(home);
    assert_eq!(entries.len(), before + 3, "{out}");
    for (entry, edit) in entries[before..].iter().zip([advance, &state.include]) {
        assert_eq!(
            entry.evidence,
            [edit.as_str().to_owned(), published.as_str().to_owned()],
            "{}",
            entry.text
        );
    }
    assert_eq!(
        entries[before + 2].evidence.first(),
        Some(&published.as_str().to_owned()),
        "{out}"
    );
    assert_eq!(integration_writes(home), [published.clone(), cut.clone()]);
    let drifts = release_drifts(lab, home);
    assert!(drifts.is_empty(), "{drifts:?}");
    assert_eq!(commit_at(lab, "integration"), *published);

    // When: the same correction runs again.
    let events = ledger_len(home);
    let again = knives_release(lab, home, &["cut", "--corrects", advance.as_str()]);

    // Then: it is refused, as the record of the published commit is the
    // newest write now, and nothing is written.
    let again_out = both_streams(&again);
    assert_eq!(again.status.code(), Some(3), "{again_out}");
    assert!(
        again_out.contains(&format!(
            "integration's newest write is the recorded cut {}, and --corrects withdraws only \
             that one",
            published.short()
        )),
        "{again_out}"
    );
    assert_eq!(ledger_len(home), events, "{again_out}");
}

/// In the lab's second clone, as another session's machine, an `include`
/// of `feat/peer`, a branch the work checkout pushes, over `feat/alpha` and
/// `feat/beta`: recorded in `home`'s ledger in the shape `include` writes
/// it, kept visible there under `peer-release` and never pushed, so the work
/// checkout never holds it. Returns its commit.
fn peer_include(lab: &Lab, home: &tempfile::TempDir) -> knives::ids::CommitId {
    lab.branch("feat/peer", "peer.txt", "peer\n");
    let members = [
        ("feat/alpha", commit_at(lab, "feat/alpha")),
        ("feat/beta", commit_at(lab, "feat/beta")),
        ("feat/peer", commit_at(lab, "feat/peer")),
    ];
    for (branch, _) in &members {
        lab.push_branch(branch);
    }
    let other = lab.second.as_path();
    lab.jj_at(other, ["git", "fetch", "--remote", "origin"]);
    let mut compose = vec!["new"];
    for (_, member) in &members {
        compose.extend(["-r", member.as_str()]);
    }
    compose.extend(["-m", "integration, a peer's include"]);
    lab::jj_in(other, &compose);
    lab.jj_at(other, ["bookmark", "create", "peer-release", "-r", "@"]);
    lab.jj_at(other, ["new", "-r", "main@origin"]);
    let peer = commit_in(other, "peer-release");
    let delta = "included feat/peer (a member another session carries)";
    append_edit_event((other, home), (&peer, delta), (&members, None));
    peer
}

#[test]
fn a_fixed_cut_with_corrects_keeps_a_peers_edit_between_its_own_edits_recorded() {
    // Given: [`first_fixed_cut`]; then `feat/delta` included here; then a
    // peer's include, recorded and never pushed ([`peer_include`]); then
    // `feat/delta` extended and advanced here, on this clone's include. The
    // ledger's writes, newest first, are the advance, the peer's include,
    // this clone's include and the cut. Then the branch moved back to the
    // cut, composed by hand and pushed beside them, and the advance
    // abandoned.
    let (lab, home, cut) = first_fixed_cut();
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let include = commit_at(&lab, "integration");
    let peer = peer_include(&lab, &home);
    lab::extend_branch(&lab, "feat/delta", "delta.txt", "delta\nmore\n");
    let advanced = knives_release(&lab, &home, &["advance", "feat/delta"]);
    assert!(advanced.status.success(), "{}", both_streams(&advanced));
    let advance = commit_at(&lab, "integration");
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        cut.as_str(),
        "--allow-backwards",
    ]);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    publish_a_release_made_by_hand(&lab);
    lab.jj_work(["abandon", advance.as_str()]);
    let work = Repo::open(lab.work_path()).expect("open the work checkout");
    assert!(
        work.resolve_commit(peer.as_str()).is_err(),
        "fixture: this clone does not hold the peer's include"
    );
    let writes = [advance.clone(), peer.clone(), include, cut];
    assert_eq!(
        integration_writes(&home),
        writes,
        "fixture: the advance, the peer's include, this clone's include, the cut"
    );
    let before = ledger_len(&home);

    // When: the cut runs with --corrects naming the advance.
    let corrected = knives_release(&lab, &home, &["cut", "--corrects", advance.as_str()]);

    // Then: the chain ends at the peer's include, which this clone does not
    // hold, so neither it nor this clone's include below it is withdrawn;
    // the record is held against the peer's include as the newest write and
    // refused, naming it; nothing is written.
    let out = both_streams(&corrected);
    assert_eq!(corrected.status.code(), Some(3), "{out}");
    assert!(out.contains(peer.short()), "{out}");
    assert!(!out.contains("withdrew"), "{out}");
    assert_eq!(ledger_len(&home), before, "{out}");
    assert_eq!(integration_writes(&home), writes, "{out}");
}

#[test]
fn a_fixed_cut_with_corrects_keeps_an_older_edit_this_clone_keeps_visible() {
    // Given: [`first_fixed_cut`]; then `feat/delta` included, and that
    // include kept visible by the bookmark `keep-delta`; then the branch
    // moved back to the cut and `feat/epsilon` included on it, an edit made
    // on an older write than the newest. Neither edit is pushed. Then the
    // branch moved back to the cut again, composed by hand and pushed beside
    // them, and only the newer include abandoned.
    let (lab, home, cut) = first_fixed_cut();
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let included = knives_release(&lab, &home, &["include", "feat/delta"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let older = commit_at(&lab, "integration");
    let delta = commit_at(&lab, "feat/delta");
    lab.jj_work(["bookmark", "create", "keep-delta", "-r", older.as_str()]);
    let to_cut = [
        "bookmark",
        "set",
        "integration",
        "-r",
        cut.as_str(),
        "--allow-backwards",
    ];
    lab.jj_work(to_cut);
    lab.branch("feat/epsilon", "epsilon.txt", "epsilon\n");
    let included = knives_release(&lab, &home, &["include", "feat/epsilon"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let newer = commit_at(&lab, "integration");
    lab.jj_work(to_cut);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    publish_a_release_made_by_hand(&lab);
    lab.jj_work(["abandon", newer.as_str()]);
    assert!(
        lab::is_visible(&lab, &older),
        "fixture: `keep-delta` keeps the older include visible"
    );
    let writes = [newer.clone(), older.clone(), cut];
    assert_eq!(
        integration_writes(&home),
        writes,
        "fixture: the newer include, the older include, the cut"
    );
    let before = ledger_len(&home);

    // When: the cut runs with --corrects naming the newer include.
    let corrected = knives_release(&lab, &home, &["cut", "--corrects", newer.as_str()]);

    // Then: the chain ends at the older include, which this clone keeps
    // visible, so it stays recorded; the record is held against it and
    // refused for `feat/delta`, which only it holds and no `--allow-drop`
    // states; nothing is written, and the older include stays visible.
    let out = both_streams(&corrected);
    assert_eq!(corrected.status.code(), Some(3), "{out}");
    assert!(out.contains(delta.short()), "{out}");
    assert!(!out.contains("withdrew"), "{out}");
    assert_eq!(ledger_len(&home), before, "{out}");
    assert_eq!(integration_writes(&home), writes, "{out}");
    assert!(lab::is_visible(&lab, &older), "{out}");
}

#[test]
fn a_fixed_cut_with_corrects_whose_push_is_refused_appends_no_withdrawal_and_records_both_later() {
    // Given: [`unpushed_cut_lab`], and a publish remote whose pre-receive
    // hook refuses every `refs/knives/*` ref.
    let state = unpushed_cut_lab();
    let (lab, home, before) = (&state.lab, &state.home, state.events());
    let (wrong, published) = (&state.wrong, &state.published);
    let hook = lab::refuse_knives_refs(&lab.temp_origin(), "");

    // When: the cut runs with --corrects naming the unpushed cut.
    let refused = knives_release(lab, home, &["cut", "--corrects", wrong.as_str()]);

    // Then: it exits 3, appends neither the withdrawal nor the cut event,
    // leaves the branch where it was, and names the published commit, the
    // remote, the cut ref and git's answer.
    let out = both_streams(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(state.events(), before, "{out}");
    assert_eq!(commit_at(lab, "integration"), *published, "{out}");
    let reference = format!("refs/knives/cuts/{}", published.as_str());
    for expected in [
        format!(
            "the write {} was not published to origin",
            published.as_str()
        ),
        format!("`git push origin {reference}:{reference}`"),
        lab::REFUSED_BY_HOOK.to_owned(),
        "no event was appended".to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }

    // When: the hook is removed and the same command runs again.
    std::fs::remove_file(&hook).expect("remove the hook");
    let corrected = knives_release(lab, home, &["cut", "--corrects", wrong.as_str()]);

    // Then: it withdraws the unpushed cut, then records the published
    // commit, whose cut ref the publish remote now holds.
    let corrected_out = both_streams(&corrected);
    assert_ne!(corrected.status.code(), Some(3), "{corrected_out}");
    let entries = ledger_entries(home);
    assert_eq!(entries.len(), before + 2, "{corrected_out}");
    assert_eq!(
        entries[entries.len() - 2].evidence,
        [wrong.as_str().to_owned(), published.as_str().to_owned()],
        "{corrected_out}"
    );
    assert_eq!(
        entries[entries.len() - 1].evidence.first(),
        Some(&published.as_str().to_owned()),
        "{corrected_out}"
    );
    assert_eq!(
        lab::git_output(&lab.temp_origin(), ["rev-parse", "--verify", &reference]),
        published.as_str()
    );
}

#[test]
fn a_fixed_cut_with_corrects_whose_withdrawn_write_turns_visible_during_its_push_appends_nothing() {
    // Given: [`unpushed_cut_lab`], and a publish remote whose pre-receive
    // hook, before it takes the cut's ref, makes the abandoned cut visible
    // again with a bookmark, as another writer of the fork would.
    let state = unpushed_cut_lab();
    let (lab, home, before) = (&state.lab, &state.home, state.events());
    let (wrong, published) = (&state.wrong, &state.published);
    let marker = lab.temp_path().join("hook-kept-the-withdrawn-write");
    let _hook = lab::take_knives_refs_after(
        &lab.temp_origin(),
        &lab::jj_once_from_hook(
            lab.work_path(),
            &marker,
            &format!("bookmark create keep-wrong -r {}", wrong.as_str()),
        ),
    );

    // When: the cut runs with --corrects naming the abandoned cut.
    let refused = knives_release(lab, home, &["cut", "--corrects", wrong.as_str()]);

    // Then: it exits 3, appends neither the withdrawal nor the cut event,
    // and leaves the branch where it was; the publish remote keeps the cut's
    // ref, which no event records; the withdrawn write is visible; and the
    // correction's own refusal, run again after the push, names it.
    let out = both_streams(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert_eq!(state.events(), before, "{out}");
    assert_eq!(commit_at(lab, "integration"), *published, "{out}");
    let reference = format!("refs/knives/cuts/{}", published.as_str());
    assert_eq!(
        lab::git_output(&lab.temp_origin(), ["rev-parse", "--verify", &reference]),
        published.as_str()
    );
    assert!(lab::is_visible(lab, wrong), "{out}");
    for expected in [
        format!(
            "the recorded cut {} is visible, so it is not abandoned",
            wrong.short()
        ),
        "the fork changed while".to_owned(),
        "a check gave another answer".to_owned(),
        "moved no bookmark and appended no event".to_owned(),
        "the same command can run again".to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }
}

#[test]
fn a_fixed_cut_with_corrects_records_the_newer_of_two_unrecorded_releases_over_the_older() {
    // Given: [`unpushed_cut_lab`], whose published release P8 the ledger does
    // not record; then `feat/delta` added and the branch composed by hand
    // again, P9: a merge of P8, then `feat/alpha`, `feat/beta`, `feat/gamma`
    // and `feat/delta`, pushed. P8 and P9 are both published, and neither is
    // recorded; the ledger's newest write is the abandoned cut.
    let state = unpushed_cut_lab();
    let (lab, home, before) = (&state.lab, &state.home, state.events());
    let (p8, wrong) = (&state.published, &state.wrong);
    lab.branch("feat/delta", "delta.txt", "delta\n");
    lab.jj_work([
        "new",
        "-r",
        "integration",
        "-r",
        "feat/alpha",
        "-r",
        "feat/beta",
        "-r",
        "feat/gamma",
        "-r",
        "feat/delta",
        "-m",
        "integration, composed by hand again",
    ]);
    lab.jj_work(["bookmark", "set", "integration", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let p9 = publish_integration(lab);
    assert_eq!(release_parents(lab, "integration").first(), Some(p8));

    // When: the cut runs with --corrects naming the abandoned cut; then
    // again with --at naming P8; then a plain cut.
    let entries_before = ledger_len(home);
    let refused = knives_release(lab, home, &["cut", "--corrects", wrong.as_str()]);
    assert_refused_until_recorded(&refused, (home, entries_before), &p9, &[p8]);
    let older = knives_release(
        lab,
        home,
        &["cut", "--corrects", wrong.as_str(), "--at", p8.as_str()],
    );
    assert_ne!(older.status.code(), Some(3), "{}", both_streams(&older));
    let corrected = knives_release(lab, home, &["cut"]);

    // Then: the ledger withdraws that cut and records P8, then P9, with P8
    // as an earlier write it carries and the four branches as its members;
    // the audit finds no drift, and the bookmark stays on P9.
    let out = both_streams(&corrected);
    assert_ne!(corrected.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: recorded published composition integration@origin ({}) as the cut",
            p9.short()
        )),
        "{out}"
    );
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    assert_eq!(entries.len(), before + 3, "{out}");
    let withdrawal = &entries[entries.len() - 3];
    assert_eq!(
        withdrawal.evidence,
        [wrong.as_str().to_owned(), p8.as_str().to_owned()]
    );
    assert_eq!(
        entries[entries.len() - 2].evidence.first(),
        Some(&p8.as_str().to_owned())
    );
    let recorded = &entries[entries.len() - 1];
    assert_eq!(recorded.evidence.first(), Some(&p9.as_str().to_owned()));
    assert!(
        recorded
            .parents
            .iter()
            .any(|parent| parent.commit == p8.as_str()
                && parent.branches == ["integration earlier write (carrier, not a member)"]),
        "{recorded:?}"
    );
    assert_eq!(recorded.evidence.len(), 5, "{recorded:?}");
    let drifts = release_drifts(lab, home);
    assert!(drifts.is_empty(), "{drifts:?}");
    assert_eq!(commit_at(lab, "integration"), p9);
}

/// The commit `revision` resolves to in the checkout `clone`.
fn commit_in(clone: &std::path::Path, revision: &str) -> knives::ids::CommitId {
    Repo::open(clone)
        .expect("open the clone")
        .resolve_commit(revision)
        .expect("resolve the revision")
}

/// Record an edit event of `integration` in `home`'s ledger with knives' own
/// `Scribe` and `Draft`, in the shape `include` and `adopt` write one, from
/// `clone`, the checkout that holds `commit`, the write. Its text says
/// `delta` (`included …`, or `adopted: replaces the recorded …`); its
/// evidence is the commit, then each of `members` (its branch and commit),
/// then `carrier`, its fast-forward parent, where it has one, which its
/// parent set records under the carrier label.
fn append_edit_event(
    (clone, home): (&std::path::Path, &tempfile::TempDir),
    (commit, delta): (&knives::ids::CommitId, &str),
    (members, carrier): (
        &[(&str, knives::ids::CommitId)],
        Option<&knives::ids::CommitId>,
    ),
) {
    let change = Repo::open(clone)
        .expect("open the clone")
        .change_id_of(commit.as_str())
        .expect("change id of the write");
    let mut provenance: Vec<(String, knives::ids::CommitId)> = members
        .iter()
        .map(|(branch, member)| ((*branch).to_owned(), member.clone()))
        .collect();
    let mut parents: Vec<knives::ledger::RecordedParent> = members
        .iter()
        .map(|(branch, member)| knives::ledger::RecordedParent {
            commit: member.as_str().to_owned(),
            branches: vec![(*branch).to_owned()],
        })
        .collect();
    if let Some(carrier) = carrier {
        let label = knives::release_model::carrier_label("integration");
        parents.push(knives::ledger::RecordedParent {
            commit: carrier.as_str().to_owned(),
            branches: vec![label.clone()],
        });
        provenance.push((label, carrier.clone()));
    }
    let text = format!(
        "edited integration as {} (change {}) with {} parent(s): {delta}; parents: {}",
        commit.short(),
        change.short(),
        provenance.len(),
        knives::release_model::members_event_text(&provenance)
    );
    knives::ledger::Scribe::new(
        knives::ledger::Ledger::at(home.path().join("ledger").join("demo")),
        knives::ids::UpstreamName::new("demo"),
        clone.to_owned(),
        "fixture".to_owned(),
    )
    .record(&knives::ledger::Draft {
        evidence: std::iter::once(commit)
            .chain(provenance.iter().map(|(_, parent)| parent))
            .map(|recorded| recorded.as_str().to_owned())
            .collect(),
        parents,
        ..knives::ledger::Draft::event(Some("integration"), text, None)
    })
    .expect("append the edit event");
}

/// The delta of an adopt event that replaces `replaced`, a recorded write
/// (its kind, `cut` or `edit`, and its commit), and is measured against it,
/// as `adopt` writes one; `parts` follow its baseline.
fn adopted_delta((kind, replaced): (&str, &knives::ids::CommitId), parts: &str) -> String {
    format!(
        "adopted: replaces the recorded {kind} {0}; measured against the recorded {kind} {0}; \
         {parts}",
        replaced.short()
    )
}

/// A fixed release branch whose newest recorded write ends a chain of writes
/// that its publish remote never held ([`adopt_chain_lab`]).
struct AdoptChain {
    lab: Lab,
    home: tempfile::TempDir,
    /// The first cut, which the publish remote's history holds.
    cut: knives::ids::CommitId,
    /// The publish remote's commit of the branch, which no event records.
    published: knives::ids::CommitId,
    /// The chain, newest first: the adopt this clone holds and nothing keeps
    /// visible, then each write it replaces, directly or through another
    /// adopt, which only the other clone holds.
    chain: Vec<knives::ids::CommitId>,
}

/// `release-candidate`, in the lab's second clone, made a fast-forward of
/// `published` (its `members`, then `published`, one more parent) and
/// pushed, the working copy off it. Returns its commit.
fn fast_forward_elsewhere(
    lab: &Lab,
    members: &[(&str, knives::ids::CommitId)],
    published: &knives::ids::CommitId,
) -> knives::ids::CommitId {
    lab.jj_at(&lab.second, ["git", "fetch", "--remote", "origin"]);
    let mut rebase = vec!["rebase", "-r", "release-candidate"];
    for (_, member) in members {
        rebase.extend(["-d", member.as_str()]);
    }
    rebase.extend(["-d", published.as_str()]);
    lab::jj_in(&lab.second, &rebase);
    lab.jj_at(&lab.second, ["new", "-r", "main@origin"]);
    lab.jj_at(
        &lab.second,
        [
            "git",
            "push",
            "--remote",
            "origin",
            "--bookmark",
            "release-candidate",
        ],
    );
    commit_in(&lab.second, "release-candidate")
}

/// [`first_fixed_cut`] W0; then, in the second clone, as another session's
/// machine, a chain of writes of `integration` that the publish remote never
/// held, each recorded in the shape its verb writes it. Where `edit`, E: an
/// `include` of `feat/delta`, a merge of `feat/alpha`, `feat/beta` and
/// `feat/delta`, which names no write it replaces. A1: that commit, or with
/// no edit a merge of W0's members, fixed by hand in place and adopted; it
/// replaces E, or with no edit W0. Then `integration` published outside
/// knives as P, a merge of W0 and `feat/gamma` that no event records. A2: A1
/// made a fast-forward of P and adopted, which replaces A1, pushed as
/// `release-candidate`. The work checkout fetches A2, forgets
/// `release-candidate` and abandons A2, so nothing keeps it visible; it
/// never holds E or A1.
fn adopt_chain_lab(edit: bool) -> AdoptChain {
    let (lab, home, cut) = first_fixed_cut();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let mut members = vec![
        ("feat/alpha", commit_at(&lab, "feat/alpha")),
        ("feat/beta", commit_at(&lab, "feat/beta")),
    ];
    if edit {
        lab.branch("feat/delta", "delta.txt", "delta\n");
        members.push(("feat/delta", commit_at(&lab, "feat/delta")));
    }
    for (branch, _) in &members {
        lab.push_branch(branch);
    }
    let other = (lab.second.as_path(), &home);
    lab.jj_at(other.0, ["git", "fetch", "--remote", "origin"]);
    let mut compose = vec!["new"];
    for (_, member) in &members {
        compose.extend(["-r", member.as_str()]);
    }
    compose.extend(["-m", "integration, written in another clone"]);
    lab::jj_in(other.0, &compose);
    lab.jj_at(
        other.0,
        ["bookmark", "create", "release-candidate", "-r", "@"],
    );
    let mut chain = Vec::new();
    let replaced = if edit {
        let edited = commit_in(other.0, "release-candidate");
        let delta = "included feat/delta (a member to carry)";
        append_edit_event(other, (&edited, delta), (&members, None));
        chain.push(edited.clone());
        ("edit", edited)
    } else {
        ("cut", cut.clone())
    };
    std::fs::write(other.0.join("fix.txt"), "fixed by hand\n").expect("fix by hand");
    lab.jj_at(other.0, ["describe", "-m", "integration, fixed by hand"]);
    let fixed = commit_in(other.0, "release-candidate");
    let beyond = "changed beyond the baseline's conflicts: fix.txt (why: a fix by hand)";
    let delta = adopted_delta((replaced.0, &replaced.1), beyond);
    append_edit_event(other, (&fixed, &delta), (&members, None));
    chain.push(fixed.clone());
    compose_integration(&lab, &["integration", "feat/gamma"]);
    let published = publish_integration(&lab);
    let newest = fast_forward_elsewhere(&lab, &members, &published);
    let onto = format!(
        "why: fast-forward onto the published head {0}; carriers: {0}",
        published.short()
    );
    let delta = adopted_delta(("edit", &fixed), &onto);
    append_edit_event(other, (&newest, &delta), (&members, Some(&published)));
    chain.push(newest.clone());
    chain.reverse();
    lab.fetch_work();
    assert_eq!(
        commit_at(&lab, "release-candidate@origin"),
        newest,
        "fixture: this clone fetched the newest adopt"
    );
    lab.jj_work([
        "bookmark",
        "forget",
        "--include-remotes",
        "release-candidate",
    ]);
    lab.jj_work(["abandon", newest.as_str()]);
    let work = Repo::open(lab.work_path()).expect("open the work checkout");
    assert!(
        !work.is_visible(&newest).expect("read what is visible"),
        "fixture: nothing keeps the newest adopt visible"
    );
    for earlier in &chain[1..] {
        assert!(
            work.resolve_commit(earlier.as_str()).is_err(),
            "fixture: this clone does not hold {}",
            earlier.short()
        );
    }
    assert_eq!(
        newest_integration_event(&home).evidence.first(),
        Some(&newest.as_str().to_owned()),
        "fixture: the newest adopt is the newest recorded write"
    );
    AdoptChain {
        lab,
        home,
        cut,
        published,
        chain,
    }
}

/// The recorded writes of `integration` that no event withdraws, newest
/// first, as the fork's ledger holds them when it is read anew.
fn integration_writes(home: &tempfile::TempDir) -> Vec<knives::ids::CommitId> {
    knives::release_model::recorded_write_events(&ledger_entries(home), "integration")
        .map(|(_, write)| write.commit)
        .collect()
}

/// Assert that `corrected`, a cut with `--corrects` over a ledger that held
/// `before` entries, was not refused and recorded `state`'s published
/// commit after its first cut. A refusal's message gives its output, how
/// many entries the ledger holds and `integration`'s recorded writes.
fn assert_chain_corrected(corrected: &std::process::Output, state: &AdoptChain, before: usize) {
    let out = both_streams(corrected);
    assert_ne!(
        corrected.status.code(),
        Some(3),
        "{out}\nthe ledger held {before} entries and holds {}; integration's recorded writes, \
         newest first: {:?}",
        ledger_len(&state.home),
        integration_writes(&state.home)
    );
    assert!(
        out.contains(&format!(
            "demo: recorded published composition integration@origin ({}) as the cut; previous \
             recorded cut integration was {}",
            state.published.short(),
            state.cut.short()
        )),
        "{out}"
    );
}

#[test]
fn a_fixed_cut_with_corrects_withdraws_an_adopt_chain_whose_earlier_commits_this_clone_does_not_hold()
 {
    // Given: [`adopt_chain_lab`] with its edit: the newest
    // recorded write is an adopt that replaces an adopt, which replaces an
    // edit, which names no write it replaces. The publish remote held none
    // of the three, and this clone holds only the newest, which nothing
    // keeps visible.
    let state = adopt_chain_lab(true);
    let (lab, home, before) = (&state.lab, &state.home, ledger_len(&state.home));
    let (published, newest) = (&state.published, &state.chain[0]);

    // When: the cut runs with --corrects naming the newest adopt.
    let corrected = knives_release(lab, home, &["cut", "--corrects", newest.as_str()]);

    // Then: it is not refused for the adopt that the newest one replaced,
    // which this clone does not hold, and records the published commit.
    assert_chain_corrected(&corrected, &state, before);
    // And: its output names each write it withdrew, with `feat/delta`, which
    // only the chain held and the published commit does not carry.
    let (out, delta) = (both_streams(&corrected), commit_at(lab, "feat/delta"));
    for withdrawn in &state.chain {
        assert!(
            out.contains(&format!(
                "demo: withdrew integration's recorded write (an edit) {}: integration@origin \
                 never held it, and the cut of {p} records the published commit in its place; \
                 {p} does not carry 1 member(s) of it: feat/delta@{}\n",
                withdrawn.short(),
                delta.short(),
                p = published.short()
            )),
            "{out}"
        );
    }
    // And: the ledger holds a withdrawal of each, the newest first, the
    // write first in its evidence, then the cut.
    let entries = ledger_entries(home);
    assert_eq!(entries.len(), before + 4, "{out}");
    for (entry, withdrawn) in entries[before..].iter().zip(&state.chain) {
        assert_eq!(
            entry.evidence,
            [withdrawn.as_str().to_owned(), published.as_str().to_owned()],
            "{}",
            entry.text
        );
    }
    // And: read again, the ledger's recorded writes hold none of the three,
    // and the newest is the record of the published commit, over the first
    // cut; the audit finds no drift, and the bookmark stays.
    let writes = integration_writes(home);
    for withdrawn in &state.chain {
        assert!(!writes.contains(withdrawn), "{withdrawn:?}: {writes:?}");
    }
    assert_eq!(writes, [published.clone(), state.cut.clone()]);
    let drifts = release_drifts(lab, home);
    assert!(drifts.is_empty(), "{drifts:?}");
    assert_eq!(commit_at(lab, "integration"), *published);
}

#[test]
fn a_fixed_cut_with_corrects_stops_its_chain_at_a_write_the_release_branch_holds() {
    // Given: [`adopt_chain_lab`] with no edit: the newest recorded write is
    // an adopt that replaces an adopt, which this clone does not hold and
    // which replaces the first cut, a write the publish remote's history
    // holds.
    let state = adopt_chain_lab(false);
    let (lab, home, before) = (&state.lab, &state.home, ledger_len(&state.home));
    let (published, cut) = (&state.published, &state.cut);
    assert_eq!(state.chain.len(), 2, "fixture: two adopts over the cut");

    // When: the cut runs with --corrects naming the newest adopt.
    let corrected = knives_release(lab, home, &["cut", "--corrects", state.chain[0].as_str()]);

    // Then: it records the published commit, and its output names the two
    // adopts it withdrew, each of whose members the published commit
    // carries.
    assert_chain_corrected(&corrected, &state, before);
    let out = both_streams(&corrected);
    for withdrawn in &state.chain {
        assert!(
            out.contains(&format!(
                "demo: withdrew integration's recorded write (an edit) {}: integration@origin \
                 never held it, and the cut of {p} records the published commit in its place; \
                 {p} carries every member of it\n",
                withdrawn.short(),
                p = published.short()
            )),
            "{out}"
        );
    }
    // And: the chain stops at the first cut: no event withdraws it, and it
    // stays a recorded write, under the record of the published commit.
    let entries = ledger_entries(home);
    assert_eq!(entries.len(), before + 3, "{out}");
    let withdrawals: Vec<knives::ids::CommitId> = entries
        .iter()
        .filter_map(|entry| knives::release_model::withdrawn_write(entry, "integration"))
        .collect();
    assert_eq!(withdrawals, state.chain, "{out}");
    assert!(
        !out.contains(&format!(
            "withdrew integration's recorded write (a cut) {}",
            cut.short()
        )),
        "{out}"
    );
    assert_eq!(integration_writes(home), [published.clone(), cut.clone()]);
    assert_eq!(commit_at(lab, "integration"), *published);
}

/// An unpublished adopt on top of [`first_fixed_cut`] W0 that the publish
/// remote never held, then a release of plain commits P published by hand
/// as two commits of one parent each on W0 and tagged (the publish head);
/// the adopt is abandoned so nothing keeps it visible. Returns the lab, its
/// home, W0, the unpublished adopt and P.
fn adopt_and_plain_commits_lab() -> (
    Lab,
    tempfile::TempDir,
    knives::ids::CommitId,
    knives::ids::CommitId,
    knives::ids::CommitId,
) {
    let (lab, home, cut) = first_fixed_cut();
    let members = vec![
        ("feat/alpha", commit_at(&lab, "feat/alpha")),
        ("feat/beta", commit_at(&lab, "feat/beta")),
    ];
    for (branch, _) in &members {
        lab.push_branch(branch);
    }
    let other = (lab.second.as_path(), &home);
    lab.jj_at(other.0, ["git", "fetch", "--remote", "origin"]);
    let mut compose = vec!["new"];
    for (_, member) in &members {
        compose.extend(["-r", member.as_str()]);
    }
    compose.extend(["-m", "integration, fixed by hand in another clone"]);
    lab::jj_in(other.0, &compose);
    std::fs::write(other.0.join("fix.txt"), "fixed by hand\n").expect("fix by hand");
    lab.jj_at(
        other.0,
        ["bookmark", "create", "release-candidate", "-r", "@"],
    );
    lab.jj_at(other.0, ["new", "-r", "main@origin"]);
    lab.jj_at(
        other.0,
        [
            "git",
            "push",
            "--remote",
            "origin",
            "--bookmark",
            "release-candidate",
        ],
    );
    let adopt = commit_in(other.0, "release-candidate");
    let beyond = "changed beyond the baseline's conflicts: fix.txt (why: a fix by hand)";
    let delta = adopted_delta(("cut", &cut), beyond);
    append_edit_event(other, (&adopt, &delta), (&members, None));

    // Publish P as two commits of one parent each on W0, and tag it.
    lab.jj_work(["new", "-r", cut.as_str(), "-m", "plain fix one"]);
    std::fs::write(lab.work_path().join("plain-one.txt"), "one\n").expect("write plain-one.txt");
    lab.jj_work(["new", "-r", "@", "-m", "plain fix two"]);
    std::fs::write(lab.work_path().join("plain-two.txt"), "two\n").expect("write plain-two.txt");
    lab.jj_work(["bookmark", "set", "integration", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let head = publish_integration(&lab);
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", head.as_str()]);

    lab.fetch_work();
    assert_eq!(
        commit_at(&lab, "release-candidate@origin"),
        adopt,
        "fixture: this clone fetched the unpublished adopt"
    );
    lab.jj_work([
        "bookmark",
        "forget",
        "--include-remotes",
        "release-candidate",
    ]);
    lab.jj_work(["abandon", adopt.as_str()]);
    let work = Repo::open(lab.work_path()).expect("open work checkout");
    assert!(
        !work.is_visible(&adopt).expect("read visibility"),
        "fixture: nothing keeps the adopt visible"
    );
    assert_eq!(
        newest_integration_event(&home).evidence.first(),
        Some(&adopt.as_str().to_owned()),
        "fixture: the adopt is the newest recorded write"
    );
    (lab, home, cut, adopt, head)
}

#[test]
fn a_fixed_cut_with_corrects_records_a_published_head_of_plain_commits_in_place_of_the_chain() {
    // Given: [`adopt_and_plain_commits_lab`]: W0 is cut and pushed; the
    // newest recorded write is an unpublished adopt that nothing keeps
    // visible; the published head P is two plain commits on W0, tagged.
    let (lab, home, cut, adopt, head) = adopt_and_plain_commits_lab();
    let before = ledger_len(&home);

    // When: `cut --corrects <adopt>` runs.
    let corrected = knives_release(&lab, &home, &["cut", "--corrects", adopt.as_str()]);
    let out = both_streams(&corrected);

    // Then: it withdraws the adopt and records the head as a cut of plain
    // commits: one withdrawal event and one cut event at `head`, whose
    // carrier is W0; after the ledger is opened again,
    // `recorded_write_events` no longer holds the adopt.
    assert_ne!(corrected.status.code(), Some(3), "{out}");
    let entries = ledger_entries(&home);
    assert_eq!(entries.len(), before + 2, "{out}");
    assert_eq!(
        knives::release_model::withdrawn_write(&entries[before], "integration"),
        Some(adopt.clone()),
        "{:?}",
        entries[before]
    );
    let recorded = &entries[before + 1];
    assert!(
        recorded.text.starts_with("cut integration as "),
        "{recorded:?}"
    );
    assert_eq!(
        recorded.evidence.first(),
        Some(&head.as_str().to_owned()),
        "{recorded:?}"
    );
    assert!(records_carrier(recorded, &cut), "{recorded:?}");
    let writes = integration_writes(&home);
    assert!(!writes.contains(&adopt), "{writes:?}");
    assert_eq!(writes, [head.clone(), cut]);
    assert_eq!(commit_at(&lab, "integration"), head);
}

/// [`adopt_and_plain_commits_lab`] with one more member and a lost line: W0,
/// a cut of `feat/alpha` (`alpha one`, `alpha two`) and `feat/beta`, pushed;
/// then an adopt of W0's members and `feat/gamma` made in another clone,
/// which the publish remote never held, abandoned here; then P, published
/// by hand as two commits of one parent each on W0 and tagged, the second
/// of which drops `alpha two`. Returns the lab, its home, the adopt, P and
/// `feat/gamma`.
fn adopt_of_one_more_member_and_plain_commits_lab() -> (
    Lab,
    tempfile::TempDir,
    knives::ids::CommitId,
    knives::ids::CommitId,
    knives::ids::CommitId,
) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    let cut = publish_integration(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let gamma = commit_at(&lab, "feat/gamma");
    let members = vec![
        ("feat/alpha", commit_at(&lab, "feat/alpha")),
        ("feat/beta", commit_at(&lab, "feat/beta")),
        ("feat/gamma", gamma.clone()),
    ];
    for (branch, _) in &members {
        lab.push_branch(branch);
    }
    let other = (lab.second.as_path(), &home);
    lab.jj_at(other.0, ["git", "fetch", "--remote", "origin"]);
    let mut compose = vec!["new"];
    for (_, member) in &members {
        compose.extend(["-r", member.as_str()]);
    }
    compose.extend(["-m", "integration, fixed by hand in another clone"]);
    lab::jj_in(other.0, &compose);
    std::fs::write(other.0.join("fix.txt"), "fixed by hand\n").expect("fix by hand");
    lab.jj_at(
        other.0,
        ["bookmark", "create", "release-candidate", "-r", "@"],
    );
    lab.jj_at(other.0, ["new", "-r", "main@origin"]);
    lab.jj_at(
        other.0,
        [
            "git",
            "push",
            "--remote",
            "origin",
            "--bookmark",
            "release-candidate",
        ],
    );
    let adopt = commit_in(other.0, "release-candidate");
    let beyond = "changed beyond the baseline's conflicts: fix.txt (why: a fix by hand)";
    let delta = adopted_delta(("cut", &cut), beyond);
    append_edit_event(other, (&adopt, &delta), (&members, None));

    // Publish P as two commits of one parent each on W0, the second
    // dropping `alpha two`, and tag it.
    lab.jj_work(["new", "-r", cut.as_str(), "-m", "plain fix one"]);
    std::fs::write(lab.work_path().join("plain-one.txt"), "one\n").expect("write plain-one.txt");
    lab.jj_work(["new", "-r", "@", "-m", "plain fix two"]);
    std::fs::write(lab.work_path().join("plain-two.txt"), "two\n").expect("write plain-two.txt");
    std::fs::write(lab.work_path().join("alpha.txt"), "alpha one\n").expect("drop alpha two");
    lab.jj_work(["bookmark", "set", "integration", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let head = publish_integration(&lab);
    lab.jj_work(["tag", "set", "v1.0.0-int.1", "-r", head.as_str()]);

    lab.fetch_work();
    assert_eq!(
        commit_at(&lab, "release-candidate@origin"),
        adopt,
        "fixture: this clone fetched the unpublished adopt"
    );
    lab.jj_work([
        "bookmark",
        "forget",
        "--include-remotes",
        "release-candidate",
    ]);
    lab.jj_work(["abandon", adopt.as_str()]);
    let work = Repo::open(lab.work_path()).expect("open work checkout");
    assert!(
        !work.is_visible(&adopt).expect("read visibility"),
        "fixture: nothing keeps the adopt visible"
    );
    (lab, home, adopt, head, gamma)
}

#[test]
fn a_fixed_cut_with_corrects_over_a_release_of_plain_commits_names_only_the_members_it_lacks() {
    // Given: [`adopt_of_one_more_member_and_plain_commits_lab`]: the newest
    // recorded write is an unpublished adopt of W0's members and
    // `feat/gamma`; the published head P is two plain commits on W0, the
    // second dropping `alpha two`.
    let (lab, home, adopt, head, gamma) = adopt_of_one_more_member_and_plain_commits_lab();
    let before = ledger_len(&home);

    // When: `cut --corrects <adopt>` runs, stating the loss of `alpha two`.
    let corrected = knives_release(
        &lab,
        &home,
        &[
            "cut",
            "--corrects",
            adopt.as_str(),
            "--allow-loss",
            "review: alpha two left out",
        ],
    );
    let out = both_streams(&corrected);

    // Then: it withdraws the adopt and records P; the withdrawal names
    // `feat/gamma` alone as a member of the adopt that P does not carry. P
    // carries W0's members through its plain commits, as its record reads
    // them, whatever line of theirs it lost, so neither `feat/alpha` nor
    // `feat/beta` is named.
    assert_ne!(corrected.status.code(), Some(3), "{out}");
    let entries = ledger_entries(&home);
    assert_eq!(entries.len(), before + 2, "{out}");
    let withdrawal = &entries[before];
    assert_eq!(
        knives::release_model::withdrawn_write(withdrawal, "integration"),
        Some(adopt),
        "{withdrawal:?}"
    );
    let lacks = format!(
        "{p} does not carry 1 member(s) of it: feat/gamma@{}",
        gamma.short(),
        p = head.short()
    );
    assert!(withdrawal.text.ends_with(&lacks), "{withdrawal:?}");
    assert!(out.contains(&format!("{lacks}\n")), "{out}");
    assert_eq!(
        entries[before + 1].evidence.first(),
        Some(&head.as_str().to_owned()),
        "{:?}",
        entries[before + 1]
    );
}

#[test]
fn a_fixed_cut_with_corrects_at_records_an_older_release_in_place_of_the_chain() {
    // Given: [`adopt_and_plain_commits_lab`] (W0 cut, unpublished adopt,
    // older release P of plain commits on W0, tagged); then a later release
    // Q published as a merge of P and `feat/gamma` and tagged, then a third
    // release R published as a merge of Q and `feat/delta` (the published
    // head). `publish_integration` fetches `origin` (which holds
    // `release-candidate`), so hide the unpublished adopt again after the
    // pushes, as in a clone where nothing keeps it visible.
    let (lab, home, cut, adopt, older) = adopt_and_plain_commits_lab();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let middle = compose_integration(&lab, &[older.as_str(), "feat/gamma"]);
    assert_eq!(
        publish_integration(&lab),
        middle,
        "fixture: middle release is published"
    );
    lab.jj_work(["tag", "set", "v1.0.0-int.2", "-r", middle.as_str()]);
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let head = compose_integration(&lab, &[middle.as_str(), "feat/delta"]);
    assert_eq!(
        publish_integration(&lab),
        head,
        "fixture: head release is published"
    );
    lab.jj_work(["tag", "set", "v1.0.0-int.3", "-r", head.as_str()]);
    lab.jj_work([
        "bookmark",
        "forget",
        "--include-remotes",
        "release-candidate",
    ]);
    lab.jj_work(["abandon", adopt.as_str()]);
    let work = Repo::open(lab.work_path()).expect("open work checkout");
    assert!(
        !work.is_visible(&adopt).expect("read visibility"),
        "fixture: nothing keeps the adopt visible"
    );
    let before = ledger_len(&home);

    // When: `cut --corrects <adopt> --at <older>` withdraws the adopt and
    // records the older release in its place.
    let at_older = knives_release(
        &lab,
        &home,
        &["cut", "--corrects", adopt.as_str(), "--at", older.as_str()],
    );
    let older_out = both_streams(&at_older);

    // Then: one withdrawal of `adopt` and one cut event at `older` whose
    // carrier is W0, and `recorded_write_events` no longer holds `adopt`.
    assert_ne!(at_older.status.code(), Some(3), "{older_out}");
    let entries_after_older = ledger_entries(&home);
    assert_eq!(entries_after_older.len(), before + 2, "{older_out}");
    assert_eq!(
        knives::release_model::withdrawn_write(&entries_after_older[before], "integration"),
        Some(adopt.clone()),
        "{:?}",
        entries_after_older[before]
    );
    let older_event = &entries_after_older[before + 1];
    assert!(
        older_event.text.starts_with("cut integration as "),
        "{older_event:?}"
    );
    assert_eq!(
        older_event.evidence.first(),
        Some(&older.as_str().to_owned()),
        "{older_event:?}"
    );
    assert!(records_carrier(older_event, &cut), "{older_event:?}");
    assert!(!integration_writes(&home).contains(&adopt));

    // When: the newer releases are recorded oldest first: `--at` for the
    // middle release, then a plain cut for the head.
    let at_middle = knives_release(&lab, &home, &["cut", "--at", middle.as_str()]);
    let middle_out = both_streams(&at_middle);
    assert_ne!(at_middle.status.code(), Some(3), "{middle_out}");
    let plain_head = knives_release(&lab, &home, &["cut"]);
    let head_out = both_streams(&plain_head);
    assert_ne!(plain_head.status.code(), Some(3), "{head_out}");

    // Then: each is a cut event at its commit, in order, and the adopt is
    // absent from `recorded_write_events`.
    let entries = ledger_entries(&home);
    assert_eq!(entries.len(), before + 4, "{head_out}");
    let middle_event = &entries[before + 2];
    assert!(
        middle_event.text.starts_with("cut integration as "),
        "{middle_event:?}"
    );
    assert_eq!(
        middle_event.evidence.first(),
        Some(&middle.as_str().to_owned()),
        "{middle_event:?}"
    );
    assert!(records_carrier(middle_event, &older), "{middle_event:?}");
    let head_event = &entries[before + 3];
    assert!(
        head_event.text.starts_with("cut integration as "),
        "{head_event:?}"
    );
    assert_eq!(
        head_event.evidence.first(),
        Some(&head.as_str().to_owned()),
        "{head_event:?}"
    );
    assert!(records_carrier(head_event, &middle), "{head_event:?}");
    assert_eq!(
        integration_writes(&home),
        [head.clone(), middle, older, cut]
    );
    assert_eq!(commit_at(&lab, "integration"), head);
}

/// A bookmark `name` at a merge of `parents`, the working copy off it.
/// Returns its commit.
fn merge_branch(lab: &Lab, name: &str, parents: &[&str]) -> knives::ids::CommitId {
    let mut args = vec!["new"];
    for parent in parents {
        args.extend(["-r", parent]);
    }
    let message = format!("{name}: a merge");
    args.extend(["-m", message.as_str()]);
    lab::jj_in(lab.work_path(), &args);
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, name)
}

/// A bookmark `name` at one commit on `base` that writes `file`, the working
/// copy off it. Returns its commit.
fn commit_on(lab: &Lab, name: &str, base: &str, file: &str) -> knives::ids::CommitId {
    lab.jj_work(["new", "-r", base, "-m", name]);
    std::fs::write(lab.work_path().join(file), format!("{name}\n")).expect("write the file");
    lab.jj_work(["bookmark", "create", name, "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    commit_at(lab, name)
}

/// `integration` moved to a merge of `parents` composed by hand, not pushed,
/// the working copy off it. Returns its commit.
fn compose_integration(lab: &Lab, parents: &[&str]) -> knives::ids::CommitId {
    let mut args = vec!["new"];
    for parent in parents {
        args.extend(["-r", parent]);
    }
    args.extend(["-m", "integration, composed by hand"]);
    lab::jj_in(lab.work_path(), &args);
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

/// A fixed release branch cut by knives of `feat/alpha` and `feat/beta`,
/// and pushed. Returns the lab, its home and the cut.
fn first_fixed_cut() -> (Lab, tempfile::TempDir, knives::ids::CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    let cut = publish_integration(&lab);
    (lab, home, cut)
}

/// How many entries the fork's ledger holds.
fn ledger_len(home: &tempfile::TempDir) -> usize {
    knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries
        .len()
}

/// Whether `event` records `commit` as an earlier write it carries: a
/// parent with the carrier label.
fn records_carrier(event: &knives::ledger::Entry, commit: &knives::ids::CommitId) -> bool {
    event.parents.iter().any(|parent| {
        parent.commit == commit.as_str()
            && parent.branches == ["integration earlier write (carrier, not a member)"]
    })
}

/// Whether `event` records `commit` as a member: in its evidence after the
/// write, and no carrier.
fn records_member(event: &knives::ledger::Entry, commit: &knives::ids::CommitId) -> bool {
    event
        .evidence
        .iter()
        .skip(1)
        .any(|member| member == commit.as_str())
        && !records_carrier(event, commit)
}

/// Assert that `output`, a cut, recorded `published` with `carrier` as its
/// earlier write and each of `members` as a member.
fn assert_recorded_with(
    (output, home): (&std::process::Output, &tempfile::TempDir),
    published: &knives::ids::CommitId,
    carrier: &knives::ids::CommitId,
    members: &[&knives::ids::CommitId],
) {
    let out = both_streams(output);
    assert_ne!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: recorded published composition integration@origin ({}) as the cut",
            published.short()
        )),
        "{out}"
    );
    let event = newest_integration_event(home);
    assert_eq!(event.evidence.first(), Some(&published.as_str().to_owned()));
    assert!(records_carrier(&event, carrier), "{event:?}");
    for member in members {
        assert!(records_member(&event, member), "{member:?}: {event:?}");
    }
}

/// Assert that `output`, a cut of `published`, a commit made on a release
/// published on the newest recorded write and never recorded, refused to
/// read which parent is that release: it names each of `unknown` and the
/// record of that release first with `--at`, and the ledger still holds
/// `before` entries.
fn assert_refused_until_recorded(
    output: &std::process::Output,
    (home, before): (&tempfile::TempDir, usize),
    published: &knives::ids::CommitId,
    unknown: &[&knives::ids::CommitId],
) {
    let out = both_streams(output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "refusing to cut integration: no parent of {} is a write of integration the ledger \
             records",
            published.short()
        )),
        "{out}"
    );
    assert!(
        out.contains("record it first (`knives release cut --at <commit>`)"),
        "{out}"
    );
    for parent in unknown {
        assert!(
            out.contains(&format!(
                "{}, a parent of {}, holds integration's earlier write",
                parent.short(),
                published.short()
            )),
            "{out}"
        );
    }
    assert_eq!(ledger_len(home), before, "{out}");
}

/// `cut --at <commit>` on the fixed branch, which must record it.
fn record_at(lab: &Lab, home: &tempfile::TempDir, commit: &knives::ids::CommitId) {
    let output = knives_release(lab, home, &["cut", "--at", commit.as_str()]);
    assert_ne!(output.status.code(), Some(3), "{}", both_streams(&output));
    assert_eq!(
        newest_integration_event(home).evidence.first(),
        Some(&commit.as_str().to_owned())
    );
}

#[test]
fn a_fixed_cut_records_a_member_merged_into_the_previous_cut_as_a_member() {
    // Given: [`first_fixed_cut`]; `feat/delta`, a merge of `feat/x` into
    // that cut, as a branch merged into the release is; then the branch
    // composed by hand of the cut, `feat/gamma` and `feat/delta`, pushed.
    let (lab, home, cut) = first_fixed_cut();
    lab.branch("feat/x", "x.txt", "x\n");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let delta = merge_branch(&lab, "feat/delta", &["integration", "feat/x"]);
    compose_integration(&lab, &["integration", "feat/gamma", "feat/delta"]);
    let published = publish_integration(&lab);

    // When: a plain cut runs.
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: it records the published commit with the cut, its first parent,
    // as its carrier, and `feat/gamma` and `feat/delta`, which descends from
    // the cut, as members.
    let gamma = commit_at(&lab, "feat/gamma");
    assert_recorded_with((&output, &home), &published, &cut, &[&gamma, &delta]);
}

#[test]
fn a_fixed_cut_records_members_built_on_releases_beside_the_unrecorded_release_they_follow() {
    // Given: [`first_fixed_cut`] W1; P8 composed by hand of W1 and
    // `feat/gamma`, pushed and not recorded; then P9:
    // a merge of P8, `feat/d1`, a merge of `feat/y` into P8, and `fix/d2`, a
    // commit on W1; pushed. Every parent of P9 descends from W1.
    let (lab, home, w1) = first_fixed_cut();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let p8 = compose_integration(&lab, &["integration", "feat/gamma"]);
    publish_integration(&lab);
    lab.branch("feat/y", "y.txt", "y\n");
    let d1 = merge_branch(&lab, "feat/d1", &[p8.as_str(), "feat/y"]);
    let d2 = commit_on(&lab, "fix/d2", w1.as_str(), "d2.txt");
    compose_integration(&lab, &[p8.as_str(), "feat/d1", "fix/d2"]);
    let p9 = publish_integration(&lab);

    // When: a plain cut runs; then P8 is recorded with --at, and the plain
    // cut runs again.
    let before = ledger_len(&home);
    let refused = knives_release(&lab, &home, &["cut"]);
    assert_refused_until_recorded(&refused, (&home, before), &p9, &[&p8, &d1, &d2]);
    record_at(&lab, &home, &p8);
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: it records P9 with P8, its first parent, as its carrier, and
    // both other parents as members.
    assert_recorded_with((&output, &home), &p9, &p8, &[&d1, &d2]);
}

#[test]
fn a_fixed_cut_records_a_landing_on_an_unrecorded_release_as_a_member_beside_it() {
    // Given: [`first_fixed_cut`] W1; P8 composed by hand of W1 and
    // `feat/gamma`, pushed and not recorded; then P9, a merge of P8 and
    // `fix/landing`, a branch whose base is P8; pushed.
    let (lab, home, _) = first_fixed_cut();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let p8 = compose_integration(&lab, &["integration", "feat/gamma"]);
    publish_integration(&lab);
    let landing = commit_on(&lab, "fix/landing", p8.as_str(), "landing.txt");
    compose_integration(&lab, &[p8.as_str(), "fix/landing"]);
    let p9 = publish_integration(&lab);

    // When: a plain cut runs; then P8 is recorded with --at, and the plain
    // cut runs again.
    let before = ledger_len(&home);
    let refused = knives_release(&lab, &home, &["cut"]);
    assert_refused_until_recorded(&refused, (&home, before), &p9, &[&p8, &landing]);
    record_at(&lab, &home, &p8);
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: it records P9 with P8 as its carrier and the landing as a
    // member.
    assert_recorded_with((&output, &home), &p9, &p8, &[&landing]);
}

/// A fixed release branch cut of `feat/alpha` and pushed; `feat/beta`
/// included and pushed; `feat/gamma` included and not pushed, so that edit
/// stays visible; then the release's bookmark moved back to the pushed
/// edit. Returns the lab, its home, the pushed edit, the edit not pushed and
/// `feat/gamma`'s commit.
fn visible_unpushed_edit_lab() -> (
    Lab,
    tempfile::TempDir,
    knives::ids::CommitId,
    knives::ids::CommitId,
    knives::ids::CommitId,
) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    publish_integration(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let published = publish_integration(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let unpushed = commit_at(&lab, "integration");
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        published.as_str(),
        "--allow-backwards",
    ]);
    assert!(
        lab::is_visible(&lab, &unpushed),
        "fixture: the edit stays visible"
    );
    let gamma = commit_at(&lab, "feat/gamma");
    (lab, home, published, unpushed, gamma)
}

#[test]
fn a_fixed_cut_with_corrects_refuses_another_clones_never_visible_published_write() {
    // Given: a visible edit not pushed to the release branch, and a second
    // clone with its own object store that fetches the edit through knives.
    let (lab, home, _, unpushed, _) = visible_unpushed_edit_lab();
    let clone = lab::own_store_clone(&lab, "correction-reader");
    let fetched = lab::knives_sync(&lab, &home, &clone);
    assert_ne!(fetched.status.code(), Some(3), "{}", both_streams(&fetched));
    let opened = Repo::open(&clone).expect("open the second clone");
    assert_eq!(
        opened
            .resolve_commit(unpushed.as_str())
            .expect("knives indexed the published edit"),
        unpushed
    );
    assert!(
        !opened.is_visible(&unpushed).expect("read visibility"),
        "the imported edit must stay hidden"
    );
    assert!(
        lab::is_visible(&lab, &unpushed),
        "the clone that made the edit still keeps it visible"
    );
    let before = ledger_entries(&home).len();

    // When: that second clone cuts, then tries to withdraw the imported edit.
    let plain = release_command(&lab, &home, ReleaseOutput::Text, &["cut"])
        .current_dir(&clone)
        .output()
        .expect("cut in the second clone");
    let corrected = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["cut", "--corrects", unpushed.as_str()],
    )
    .current_dir(&clone)
    .output()
    .expect("correct in the second clone");

    // Then: neither cut calls the edit abandoned or withdraws it. Only the
    // clone that made it can supply evidence of its abandonment.
    let out = both_streams(&corrected);
    assert_eq!(corrected.status.code(), Some(3), "{out}");
    assert_eq!(plain.status.code(), Some(3), "{}", both_streams(&plain));
    assert!(!both_streams(&plain).contains("is abandoned"), "{plain:?}");
    assert!(
        out.contains(
            "is another clone's write: this clone holds it only as an import that it never kept \
             visible, and a correction withdraws only a write that this clone made and then \
             abandoned"
        ),
        "{out}"
    );
    assert_eq!(ledger_entries(&home).len(), before, "{out}");
}

/// What [`imported_drop_lab`] makes.
struct ImportedDrop {
    lab: Lab,
    home: tempfile::TempDir,
    /// A clone with its own object store that holds the drop only as a
    /// hidden import.
    clone: std::path::PathBuf,
    /// The publish remote's commit of `integration`: the `include`.
    published: knives::ids::CommitId,
    /// The `drop`, the newest recorded write, which the publish remote's
    /// commit does not hold.
    drop: knives::ids::CommitId,
}

/// A fixed release branch cut of `feat/alpha` and pushed; `feat/beta`
/// included and pushed; then `feat/beta` dropped and not pushed, so the
/// work checkout, which made that edit, keeps it visible; then the
/// release's bookmark moved back to the pushed edit. The drop lists no
/// member that the pushed edit lacks. Then a second clone with its own
/// object store fetches the drop through knives, so it holds it only as a
/// hidden import.
fn imported_drop_lab() -> ImportedDrop {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    publish_integration(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let published = publish_integration(&lab);
    let dropped = knives_release(
        &lab,
        &home,
        &["drop", "feat/beta", "--why", "not this time"],
    );
    assert!(dropped.status.success(), "{}", both_streams(&dropped));
    let drop = commit_at(&lab, "integration");
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        published.as_str(),
        "--allow-backwards",
    ]);
    assert!(
        lab::is_visible(&lab, &drop),
        "fixture: the work checkout keeps the drop visible"
    );
    let clone = lab::own_store_clone(&lab, "import-reader");
    let fetched = lab::knives_sync(&lab, &home, &clone);
    assert_ne!(fetched.status.code(), Some(3), "{}", both_streams(&fetched));
    let opened = Repo::open(&clone).expect("open the second clone");
    assert_eq!(
        opened
            .resolve_commit(drop.as_str())
            .expect("knives indexed the published drop"),
        drop
    );
    assert!(
        !opened.is_visible(&drop).expect("read visibility"),
        "fixture: the imported drop stays hidden"
    );
    ImportedDrop {
        lab,
        home,
        clone,
        published,
        drop,
    }
}

/// `knives --text release <args>` run in the second clone of `state`.
fn release_in_clone(state: &ImportedDrop, args: &[&str]) -> std::process::Output {
    release_command(&state.lab, &state.home, ReleaseOutput::Text, args)
        .current_dir(&state.clone)
        .output()
        .expect("run knives release in the second clone")
}

#[test]
fn a_fixed_cut_holding_another_clones_unpushed_write_only_as_an_import_reads_it_as_not_held() {
    // Given: [`imported_drop_lab`].
    let state = imported_drop_lab();
    let (published, drop) = (&state.published, &state.drop);
    let before = ledger_len(&state.home);

    // When: a plain cut runs in the clone that holds the drop only as an
    // import.
    let refused = release_in_clone(&state, &["cut"]);

    // Then: the gate refuses it as held against a newest write this clone
    // does not hold, as in a clone without the drop, naming how to keep the
    // drop in the words of `cut --corrects`, the move of `integration` to
    // it, pushed, which `integration@origin` permits, and its
    // `--allow-drop`; never `knives sync`, which changes nothing in a clone
    // that holds the drop already; nothing is written.
    let out = both_streams(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    for expected in [
        format!(
            "demo: refusing to cut: this cut of {} cannot be held against integration's newest \
             recorded write (an edit) {}: this repository does not hold that commit, so it \
             cannot tell what that write carries",
            published.short(),
            drop.short()
        ),
        format!(
            "  nothing was recorded; to keep {d}, move integration to it (`jj bookmark set \
             integration -r {d} --allow-backwards`) and push it, or re-run with --allow-drop to \
             state the drop is intended\n",
            d = drop.short()
        ),
        format!("  name each drop: --allow-drop {}\n", drop.short()),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }
    assert!(!out.contains("knives sync"), "{out}");
    assert!(!out.contains("cannot be withdrawn"), "{out}");
    assert_eq!(ledger_len(&state.home), before, "{out}");

    // When: it runs again with the drop's `--allow-drop`.
    let recorded = release_in_clone(&state, &["cut", "--allow-drop", drop.short()]);

    // Then: it records the publish remote's commit, not held against the
    // drop, in the words a clone without the drop records.
    let out = both_streams(&recorded);
    assert_ne!(recorded.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: recorded published composition integration@origin ({}) as the cut",
            published.short()
        )),
        "{out}"
    );
    let entries = ledger_entries(&state.home);
    assert_eq!(entries.len(), before + 1, "{out}");
    let cut = &entries[entries.len() - 1];
    assert_eq!(
        cut.evidence.first(),
        Some(&published.as_str().to_owned()),
        "{cut:?}"
    );
    assert!(
        cut.text.contains(&format!(
            "; not held against integration's newest recorded write (an edit) {}, which this \
             repository does not hold",
            drop.short()
        )),
        "{}",
        cut.text
    );
}

#[test]
fn a_fixed_cut_with_corrects_of_another_clones_import_names_keeping_it_and_cutting_without_it() {
    // Given: [`imported_drop_lab`].
    let state = imported_drop_lab();
    let (published, drop) = (&state.published, &state.drop);
    let before = ledger_len(&state.home);

    // When: the clone that holds the drop only as an import runs the
    // correction of it.
    let refused = release_in_clone(&state, &["cut", "--corrects", drop.as_str()]);

    // Then: it is refused, as only the clone that made the drop withdraws
    // it, and names the two other ways, each a command of this clone: keep
    // the drop, or record the published commit without it.
    let out = both_streams(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut integration --corrects {}: the recorded edit {d} is another \
             clone's write: this clone holds it only as an import that it never kept visible, \
             and a correction withdraws only a write that this clone made and then abandoned. To \
             keep it, move integration to it (`jj bookmark set integration -r {d} \
             --allow-backwards`) and push it; to record {p} without it, run `knives release cut \
             --allow-drop {d}`, which records {p} not held against it; nothing was written",
            drop.as_str(),
            d = drop.short(),
            p = published.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_len(&state.home), before, "{out}");
}

#[test]
fn a_fixed_cut_with_corrects_withdraws_this_clones_abandoned_write_past_a_merge_operation() {
    // Given: [`unpushed_cut_lab`], whose work checkout made the cut never
    // pushed and abandoned it; then an operation that merges two others in
    // that checkout's op log, after the abandon.
    let state = unpushed_cut_lab();
    let (lab, home, before) = (&state.lab, &state.home, state.events());
    lab::merge_two_operations(lab.work_path());

    // When: the cut runs with --corrects naming the abandoned cut.
    let corrected = knives_release(lab, home, &["cut", "--corrects", state.wrong.as_str()]);

    // Then: the walk past the merge finds the view that kept the cut
    // visible, so the cut is withdrawn and the published commit recorded.
    let out = both_streams(&corrected);
    assert_ne!(corrected.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: withdrew integration's recorded write (a cut) {}: integration@origin never \
             held it",
            state.wrong.short()
        )),
        "{out}"
    );
    assert_eq!(state.events(), before + 2, "{out}");
}

#[test]
fn local_abandonment_reads_every_parent_of_a_merge_operation() {
    // Given: [`unpushed_cut_lab`], whose work checkout abandoned the cut
    // never pushed, and [`imported_drop_lab`], whose second clone holds the
    // drop only as an import; then, in each op log, an operation that
    // merges two others.
    let state = unpushed_cut_lab();
    lab::merge_two_operations(state.lab.work_path());
    let imported = imported_drop_lab();
    lab::merge_two_operations(&imported.clone);

    // When: each reads its write's abandonment.
    let abandoned = Repo::open(state.lab.work_path())
        .expect("open the work checkout")
        .local_abandonment(&state.wrong)
        .expect("read the abandonment");
    let never = Repo::open(&imported.clone)
        .expect("open the second clone")
        .local_abandonment(&imported.drop)
        .expect("read the abandonment");

    // Then: the walk past each merge reads the view that kept the cut
    // visible, and every view of the clone's history down to the root, none
    // of which kept the drop visible.
    assert_eq!(abandoned, knives::jj::LocalAbandonment::Abandoned);
    assert_eq!(never, knives::jj::LocalAbandonment::NeverVisible);
}

#[test]
fn a_fixed_cut_with_corrects_refuses_a_newest_write_still_visible_and_writes_nothing() {
    // Given: [`visible_unpushed_edit_lab`].
    let (lab, home, published, unpushed, gamma) = visible_unpushed_edit_lab();
    let before = ledger_len(&home);

    // When: the cut runs with --corrects naming the visible edit.
    let corrected = knives_release(&lab, &home, &["cut", "--corrects", unpushed.as_str()]);

    // Then: it is refused, as the edit is not abandoned, with how to keep it
    // and how to withdraw it, and nothing is written.
    let out = both_streams(&corrected);
    assert_eq!(corrected.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut integration --corrects {}: the recorded edit {} is visible, so \
             it is not abandoned, and a correction withdraws only a write nothing keeps: to keep \
             it, move integration to it (`jj bookmark set integration -r {} --allow-backwards`) \
             and push it; to withdraw it, abandon it first (`jj abandon {}`); nothing was written",
            unpushed.as_str(),
            unpushed.short(),
            unpushed.short(),
            unpushed.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_len(&home), before, "{out}");

    // When: it is abandoned, as the refusal says, and the cut runs again.
    lab.jj_work(["abandon", unpushed.as_str()]);
    let corrected = knives_release(&lab, &home, &["cut", "--corrects", unpushed.as_str()]);

    // Then: the withdrawal and the cut are written, and the withdrawal's
    // line names `feat/gamma`, which only the withdrawn edit held and the
    // published commit does not carry.
    let out = both_streams(&corrected);
    assert_ne!(corrected.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: withdrew integration's recorded write (an edit) {}: integration@origin never \
             held it, and the cut of {} records the published commit in its place; {} does not \
             carry 1 member(s) of it: feat/gamma@{}\n",
            unpushed.short(),
            published.short(),
            published.short(),
            gamma.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_len(&home), before + 2, "{out}");
}

/// The fix-forward a refusal gives past `published`, the publish remote's
/// commit of `integration`, for `what` the subject lacks: a merge of
/// `published` and a branch that carries it, pushed, then the cut again.
fn fix_forward_text(published: &knives::ids::CommitId, what: &str) -> String {
    format!(
        "to carry {what}, make integration a merge of {p} and a branch that carries it (`jj new \
         {p} <branch> -m 'integration, fixed forward on {p}'`, `jj bookmark set integration -r \
         @`, then `jj new 'trunk()'`), push integration, then cut again, which records that \
         merge with {p} as its carrier",
        p = published.short()
    )
}

/// The clause a refusal gives after `nothing was recorded; ` where
/// `published`, the publish remote's commit of `integration`, holds commits
/// that `write`, its newest recorded write, lacks: record `published` as it
/// is, each drop named, then the fix-forward past it; never the move back
/// to the write.
fn record_then_fix_forward(
    published: &knives::ids::CommitId,
    write: &knives::ids::CommitId,
) -> String {
    format!(
        "integration@origin ({p}) holds commits that {w}, its newest recorded write, lacks, and \
         knives never moves integration behind its publish remote: re-run with --allow-drop \
         naming each drop below, which records {p} as it is and names each drop; then, {}",
        fix_forward_text(published, "what this cut lacks"),
        p = published.short(),
        w = write.short()
    )
}

/// Each value the `  name each drop: --allow-drop …` line of `out` gives,
/// as `--allow-drop VALUE` arguments for the run that states them.
fn named_drops(out: &str) -> Vec<String> {
    let line = out
        .lines()
        .find_map(|line| line.strip_prefix("  name each drop: "))
        .unwrap_or_else(|| panic!("no `name each drop:` line: {out}"));
    line.split("--allow-drop ")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .flat_map(|value| ["--allow-drop".to_owned(), value.to_owned()])
        .collect()
}

/// A cut of `integration` with `drops` ([`named_drops`]) stated.
fn cut_dropping(lab: &Lab, home: &tempfile::TempDir, drops: &[String]) -> std::process::Output {
    let mut args = vec!["cut"];
    args.extend(drops.iter().map(String::as_str));
    knives_release(lab, home, &args)
}

#[test]
fn a_fixed_cut_lacking_a_fix_past_its_newest_write_records_it_then_names_a_fix_forward() {
    // Given: a fixed release branch cut of `feat/alpha` and `feat/beta`,
    // fixed by hand in place and adopted, the newest recorded write, and
    // pushed; then the branch published outside knives on that adopt: a
    // merge of the adopt and `feat/gamma`
    // whose own tree changes the fixed file, pushed.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    lab::edit_by_hand(&lab, "integration", &[("fix.txt", "fixed by hand\n")]);
    lab::adopt(&lab, &home, "integration", "a fix by hand");
    let adopt = publish_integration(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    lab.jj_work([
        "new",
        "-r",
        "integration",
        "-r",
        "feat/gamma",
        "-m",
        "integration, published by hand",
    ]);
    std::fs::write(lab.work_path().join("fix.txt"), "changed by hand\n").expect("write fix.txt");
    lab.jj_work(["bookmark", "set", "integration", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let published = publish_integration(&lab);
    let before = ledger_len(&home);

    // When: a plain cut runs.
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: it is refused, naming the adopt's fix. Its remedy records the
    // published commit as it is, the drop named, then carries the fix past
    // it: never the move of `integration` back to the adopt, behind what
    // the publish remote holds, nor an edit by hand, which would rewrite the
    // published commit. Nothing is written, and no bookmark moves.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut: this cut of {} does not carry the fix by hand of \
             integration's adopt {}, in 1 file(s): fix.txt\n  nothing was recorded; {}\n  name \
             each drop: --allow-drop fix.txt\n",
            published.short(),
            adopt.short(),
            record_then_fix_forward(&published, &adopt)
        )),
        "{out}"
    );
    assert!(!out.contains("--allow-backwards"), "{out}");
    assert!(!out.contains("by hand to hold it"), "{out}");
    assert_eq!(ledger_len(&home), before, "{out}");
    assert_eq!(commit_at(&lab, "integration"), published);
    assert_eq!(commit_at(&lab, "integration@origin"), published);

    // When: the cut runs again with the drop it names.
    let recorded = cut_dropping(&lab, &home, &named_drops(&out));

    // Then: it records the published commit as it is: the adopt its carrier
    // and `feat/gamma` a member.
    let gamma = commit_at(&lab, "feat/gamma");
    assert_recorded_with((&recorded, &home), &published, &adopt, &[&gamma]);

    // When: the fix-forward is made as the refusal says, with a branch on
    // the published commit that puts the fix back, and pushed; then the cut
    // runs again.
    lab.jj_work(["new", "-r", published.as_str(), "-m", "fix/forward"]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["bookmark", "create", "fix/forward", "-r", "@"]);
    let message = format!("integration, fixed forward on {}", published.short());
    lab.jj_work([
        "new",
        "-r",
        published.as_str(),
        "-r",
        "fix/forward",
        "-m",
        message.as_str(),
    ]);
    lab.jj_work(["bookmark", "set", "integration", "-r", "@"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let forward = publish_integration(&lab);
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: it records the merge with the published commit, now the newest
    // recorded write, as its carrier and the branch as a member, and drops
    // nothing.
    let branch = commit_at(&lab, "fix/forward");
    assert_recorded_with((&output, &home), &forward, &published, &[&branch]);
    let out = both_streams(&output);
    assert!(!out.contains("--allow-drop"), "{out}");
}

/// [`visible_unpushed_edit_lab`], then `integration` published outside
/// knives on the pushed edit: a merge of it and `feat/delta`, pushed. The
/// edit not pushed, the newest recorded write, is beside that merge, not
/// under it. Returns the lab, its home, the published merge and the edit
/// not pushed.
fn published_beside_the_newest_write_lab() -> (
    Lab,
    tempfile::TempDir,
    knives::ids::CommitId,
    knives::ids::CommitId,
) {
    let (lab, home, pushed, unpushed, _gamma) = visible_unpushed_edit_lab();
    lab.branch("feat/delta", "delta.txt", "delta\n");
    compose_integration(&lab, &[pushed.as_str(), "feat/delta"]);
    let published = publish_integration(&lab);
    (lab, home, published, unpushed)
}

#[test]
fn a_fixed_cut_and_its_correction_never_move_the_branch_to_a_write_beside_its_published_commit() {
    // Given: [`published_beside_the_newest_write_lab`].
    let (lab, home, published, unpushed) = published_beside_the_newest_write_lab();
    let before = ledger_len(&home);

    // When: a plain cut runs, then the cut with --corrects naming the edit.
    let plain = knives_release(&lab, &home, &["cut"]);
    let corrected = knives_release(&lab, &home, &["cut", "--corrects", unpushed.as_str()]);

    // Then: both are refused, write nothing and move no bookmark. The plain
    // cut lacks `feat/gamma`, which only the edit holds, and names the
    // record of the published merge, then the fix-forward on it; the
    // correction names the edit's abandon and the correction again, which
    // records the published merge, then the fix-forward for what the edit
    // held. Neither names the move of `integration` to the edit, which would
    // leave the published merge behind.
    let plain_out = both_streams(&plain);
    assert_eq!(plain.status.code(), Some(3), "{plain_out}");
    assert!(
        plain_out.contains(&format!(
            "  nothing was recorded; {}\n  name each drop: --allow-drop {}\n",
            record_then_fix_forward(&published, &unpushed),
            commit_at(&lab, "feat/gamma").short()
        )),
        "{plain_out}"
    );
    let corrected_out = both_streams(&corrected);
    assert_eq!(corrected.status.code(), Some(3), "{corrected_out}");
    assert!(
        corrected_out.contains(&format!(
            "demo: refusing to cut integration --corrects {}: the recorded edit {u} is visible, \
             so it is not abandoned, and a correction withdraws only a write nothing keeps; \
             integration@origin ({p}) holds commits that it lacks, and knives never moves \
             integration behind its publish remote: abandon it (`jj abandon {u}`) and run this \
             again, which records {p} and names each member of it that {p} lacks; then, {}; \
             nothing was written",
            unpushed.as_str(),
            fix_forward_text(&published, "what it held"),
            u = unpushed.short(),
            p = published.short()
        )),
        "{corrected_out}"
    );
    for out in [&plain_out, &corrected_out] {
        assert!(!out.contains("--allow-backwards"), "{out}");
    }
    assert_eq!(ledger_len(&home), before);
    assert_eq!(commit_at(&lab, "integration"), published);
    assert_eq!(commit_at(&lab, "integration@origin"), published);
}

#[test]
fn a_fixed_cut_in_a_clone_without_the_newest_write_says_to_fetch_and_cut_again_never_to_move() {
    // Given: [`published_beside_the_newest_write_lab`] with `feat/gamma`
    // pushed, and the second clone fetched: it holds the published merge
    // and `feat/gamma`, and not the edit, so nothing there can tell whether
    // the edit holds the published merge.
    let (lab, home, published, unpushed) = published_beside_the_newest_write_lab();
    lab.push_branch("feat/gamma");
    let upstream = lab.upstream.display().to_string();
    lab.jj_at(
        &lab.second,
        ["git", "remote", "add", "upstream", upstream.as_str()],
    );
    lab.jj_at(&lab.second, ["git", "fetch", "--all-remotes"]);
    let before = ledger_len(&home);

    // When: a plain cut runs in the second clone.
    let output = lab::knives_command(
        &lab.second,
        home.path(),
        lab.temp_path(),
        &["--text", "release", "--repo", "demo", "cut"],
    )
    .output()
    .expect("run knives in the second clone");

    // Then: it is refused, naming the edit it cannot hold, with `knives
    // sync` and the cut again, never the move of `integration` to the edit;
    // and nothing is written.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "  nothing was recorded; run `knives sync`, then cut again: this repository does not \
             hold {u}, integration's newest recorded write, so it cannot tell whether that write \
             holds integration@origin ({p}), and knives never moves integration behind its \
             publish remote; if `knives sync` does not bring {u}, `knives release adopt \
             integration` records the commit this repository holds as integration's newest \
             write, or re-run with --allow-drop to state the drop is intended\n",
            u = unpushed.short(),
            p = published.short()
        )),
        "{out}"
    );
    assert!(!out.contains("--allow-backwards"), "{out}");
    assert_eq!(ledger_len(&home), before, "{out}");
}

#[test]
fn a_fixed_cut_past_the_published_commit_of_an_imported_write_names_its_record_and_fix_forward() {
    // Given: [`published_beside_the_newest_write_lab`], and a clone with its
    // own object store that fetches the edit not pushed through knives, so
    // it holds that newest write only as a hidden import; the published
    // merge holds commits that the edit lacks.
    let (lab, home, published, unpushed) = published_beside_the_newest_write_lab();
    let clone = lab::own_store_clone(&lab, "import-past-reader");
    let fetched = lab::knives_sync(&lab, &home, &clone);
    assert_ne!(fetched.status.code(), Some(3), "{}", both_streams(&fetched));
    let opened = Repo::open(&clone).expect("open the clone");
    assert_eq!(
        opened
            .resolve_commit(unpushed.as_str())
            .expect("knives indexed the published edit"),
        unpushed
    );
    assert!(
        !opened.is_visible(&unpushed).expect("read visibility"),
        "fixture: the imported edit stays hidden"
    );
    let before = ledger_len(&home);

    // When: a plain cut runs in that clone.
    let refused = release_command(&lab, &home, ReleaseOutput::Text, &["cut"])
        .current_dir(&clone)
        .output()
        .expect("cut in the clone");

    // Then: it is refused, and names keeping the edit in the words of `cut
    // --corrects`: the record of the published merge not held against it,
    // then the fix-forward for what it held; never `knives sync`, which
    // changes nothing in a clone that holds the edit already, and never the
    // move of `integration` behind its publish remote. Nothing is written.
    let out = both_streams(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "  nothing was recorded; integration@origin ({p}) holds commits that it lacks, and \
             knives never moves integration behind its publish remote: run `knives release cut \
             --allow-drop {u}`, which records {p} not held against it; then, {}",
            fix_forward_text(&published, "what it held"),
            p = published.short(),
            u = unpushed.short()
        )),
        "{out}"
    );
    assert!(!out.contains("knives sync"), "{out}");
    assert!(!out.contains("--allow-backwards"), "{out}");
    assert_eq!(ledger_len(&home), before, "{out}");
}

#[test]
fn a_fixed_cut_whose_release_is_edited_during_its_push_writes_nothing_and_names_the_new_path() {
    // Given: a fixed release branch cut of `feat/alpha` and pushed, then
    // `feat/beta` included and pushed: the publish remote's commit is the
    // include, which a plain cut records, with no commit of its own; then
    // `feat/gamma`, and that cut's push of its record held at the network.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    publish_integration(&lab);
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let published = publish_integration(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let holding = lab::Holding::git("*\" push \"*refs/knives/cuts/*");
    let mut cut = release_command(&lab, &home, ReleaseOutput::Text, &["cut"]);
    let held = holding
        .hold(&mut cut)
        .unwrap_or_else(|output| panic!("the cut never pushed: {}", both_streams(&output)));

    // When: while that push is held, another writer includes `feat/gamma`,
    // a write the publish remote does not hold, so the release in hand is
    // that write; then the push is taken.
    let other = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(other.status.success(), "{}", both_streams(&other));
    let edit = commit_at(&lab, "integration");
    let events = ledger_len(&home);
    let output = holding.release(held);

    // Then: the cut checked again reaches a cut of its own, where it
    // recorded the publish remote's commit before the push: it refuses that
    // change of path as a changed fork, names it, and writes nothing, so
    // `integration` stays at the other writer's edit and no event is
    // appended; it says the same command can run again, and calls nothing a
    // bug.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert_eq!(commit_at(&lab, "integration"), edit, "{out}");
    assert_eq!(ledger_len(&home), events, "{out}");
    for expected in [
        format!(
            "the cut of integration builds a commit of its own now, where it recorded the \
             publish remote's commit {} before the push",
            published.short()
        ),
        "moved no bookmark and appended no event".to_owned(),
        "the same command can run again".to_owned(),
    ] {
        assert!(out.contains(&expected), "{expected}\n{out}");
    }
    assert!(!out.contains("this is a bug"), "{out}");
}

#[test]
fn a_fixed_cut_beside_its_newest_write_records_the_published_merge_then_the_fix_forward_on_it() {
    // Given: [`published_beside_the_newest_write_lab`]: the published merge
    // is on an earlier write, beside the newest one, and lacks
    // `feat/gamma`, which only the newest write holds. The plain cut is
    // refused: record the published merge as it is, then the fix-forward.
    let (lab, home, published, unpushed) = published_beside_the_newest_write_lab();
    let refused = knives_release(&lab, &home, &["cut"]);
    let out = both_streams(&refused);
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&record_then_fix_forward(&published, &unpushed)),
        "{out}"
    );

    // When: the cut runs again with the drop it names.
    let recorded = cut_dropping(&lab, &home, &named_drops(&out));

    // Then: it records the published merge as it is, the pushed edit its
    // carrier and `feat/delta` a member.
    let (pushed, delta) = (
        lab::release_parents(&lab, "integration")[0].clone(),
        commit_at(&lab, "feat/delta"),
    );
    assert_recorded_with((&recorded, &home), &published, &pushed, &[&delta]);

    // When: the fix-forward is made as the refusal prints it, with
    // `feat/gamma` as the branch, and pushed; then the cut runs again.
    let message = format!("integration, fixed forward on {}", published.short());
    lab.jj_work([
        "new",
        published.short(),
        "feat/gamma",
        "-m",
        message.as_str(),
    ]);
    lab.jj_work(["bookmark", "set", "integration", "-r", "@"]);
    lab.jj_work(["new", "trunk()"]);
    let forward = publish_integration(&lab);
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: the push kept the published merge in the branch's history, and
    // the cut records the fix-forward with the published merge, its first
    // parent and now the newest recorded write, as its carrier and
    // `feat/gamma` as its member, dropping nothing.
    let opened = Repo::open(&lab.work).expect("open work checkout");
    assert!(
        opened
            .is_ancestor(&published, &forward)
            .expect("read ancestry"),
        "the push left the published merge behind"
    );
    let gamma = commit_at(&lab, "feat/gamma");
    assert_recorded_with((&output, &home), &forward, &published, &[&gamma]);
    let out = both_streams(&output);
    assert!(!out.contains("--allow-drop"), "{out}");
    assert!(
        !records_member(&newest_integration_event(&home), &published),
        "{out}"
    );
}

#[test]
fn a_recorded_write_with_an_empty_commit_never_brings_back_the_move_behind_the_published_commit() {
    // Given: [`published_beside_the_newest_write_lab`], and a peer's cut
    // event of `integration`, older than every write here, whose commit is
    // empty, as a peer's ledger can carry.
    let (lab, home, published, unpushed) = published_beside_the_newest_write_lab();
    let alpha = commit_at(&lab, "feat/alpha");
    std::fs::write(
        home.path()
            .join("ledger")
            .join("demo")
            .join("20260101T000000.000000000Z-0000.md"),
        format!(
            "+++\n\
             ts = \"2026-01-01T00:00:00Z\"\n\
             owner = \"a-peer\"\n\
             subject = \"integration\"\n\
             kind = \"event\"\n\
             evidence = [\"\", \"{}\"]\n\
             +++\n\
             cut integration as  with 1 parent(s): feat/alpha@{}\n",
            alpha.as_str(),
            alpha.short()
        ),
    )
    .expect("write a peer's cut event by hand");
    let before = ledger_len(&home);

    // When: a plain cut runs.
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: the empty commit names no write, so the refusal still names the
    // record of the published merge and the fix-forward on it, never the
    // move of `integration` to the newest write; nothing is written.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "  nothing was recorded; {}\n",
            record_then_fix_forward(&published, &unpushed)
        )),
        "{out}"
    );
    assert!(!out.contains("--allow-backwards"), "{out}");
    assert_eq!(ledger_len(&home), before, "{out}");
}

#[test]
fn a_fixed_cut_with_corrects_refuses_a_write_the_publish_remote_holds_or_descends_from() {
    // Given: [`first_fixed_cut`]: the publish remote holds the newest
    // recorded write.
    let (lab, home, cut) = first_fixed_cut();
    let before = ledger_len(&home);
    let refusal = |published: &knives::ids::CommitId| {
        format!(
            "demo: refusing to cut integration --corrects {}: integration@origin ({}) holds that \
             write or a rewrite of it, so it was published; nothing was written",
            cut.as_str(),
            published.short()
        )
    };

    // When: the cut runs with --corrects naming that write.
    let held = knives_release(&lab, &home, &["cut", "--corrects", cut.as_str()]);

    // Then: it is refused as published, and nothing is written.
    let out = both_streams(&held);
    assert_eq!(held.status.code(), Some(3), "{out}");
    assert!(out.contains(&refusal(&cut)), "{out}");
    assert_eq!(ledger_len(&home), before, "{out}");

    // When: the branch is composed by hand on that write with `feat/gamma`
    // and pushed, so the publish remote descends from it, and the cut runs
    // with --corrects naming it again.
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose_integration(&lab, &["integration", "feat/gamma"]);
    let published = publish_integration(&lab);
    let descended = knives_release(&lab, &home, &["cut", "--corrects", cut.as_str()]);

    // Then: it is refused as published, and nothing is written.
    let out = both_streams(&descended);
    assert_eq!(descended.status.code(), Some(3), "{out}");
    assert!(out.contains(&refusal(&published)), "{out}");
    assert_eq!(ledger_len(&home), before, "{out}");
}

#[test]
fn a_fixed_cut_with_corrects_refuses_a_write_whose_rewrite_the_publish_remote_holds() {
    // Given: a fixed release branch cut by knives and not pushed, then
    // reworded (`jj describe`, the same change under a new commit) and the
    // rewrite pushed: the cut is hidden, and the publish remote holds its
    // rewrite.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    let cut = commit_at(&lab, "integration");
    lab.jj_work([
        "describe",
        "-r",
        "integration",
        "-m",
        "integration, reworded",
    ]);
    let published = publish_integration(&lab);
    assert_ne!(published, cut, "fixture: the rewrite is a new commit");
    assert!(!lab::is_visible(&lab, &cut), "fixture: the cut is hidden");
    let before = ledger_len(&home);

    // When: the cut runs with --corrects naming the cut.
    let corrected = knives_release(&lab, &home, &["cut", "--corrects", cut.as_str()]);

    // Then: it is refused as published, and nothing is written.
    let out = both_streams(&corrected);
    assert_eq!(corrected.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut integration --corrects {}: integration@origin ({}) holds that \
             write or a rewrite of it, so it was published; nothing was written",
            cut.as_str(),
            published.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_len(&home), before, "{out}");
}

#[test]
fn a_fixed_cut_with_corrects_refuses_a_write_whose_rewrite_a_later_published_commit_holds() {
    // Given: a fixed release cut by knives and not pushed, reworded and
    // pushed, then a later published commit made on that rewrite. The
    // original cut is hidden, but the publish remote holds its rewrite in
    // history.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_release_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    let cut = commit_at(&lab, "integration");
    lab.jj_work([
        "describe",
        "-r",
        "integration",
        "-m",
        "integration, reworded",
    ]);
    let rewrite = publish_integration(&lab);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    compose_integration(&lab, &[rewrite.as_str(), "feat/gamma"]);
    let published = publish_integration(&lab);
    assert!(!lab::is_visible(&lab, &cut), "fixture: the cut is hidden");
    let before = ledger_len(&home);

    // When: the cut runs with --corrects naming the hidden original cut.
    let corrected = knives_release(&lab, &home, &["cut", "--corrects", cut.as_str()]);

    // Then: it is refused as published, and nothing is written.
    let out = both_streams(&corrected);
    assert_eq!(corrected.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut integration --corrects {}: integration@origin ({}) holds that \
             write or a rewrite of it, so it was published; nothing was written",
            cut.as_str(),
            published.short()
        )),
        "{out}"
    );
    assert_eq!(ledger_len(&home), before, "{out}");
}

#[test]
fn a_fixed_cut_with_corrects_refuses_a_composition_in_hand_that_is_not_the_published_commit() {
    // Given: [`unpushed_cut_lab`], then `feat/delta` and the branch composed
    // by hand on the published commit, not pushed.
    let state = unpushed_cut_lab();
    let (lab, home, before) = (&state.lab, &state.home, state.events());
    lab.branch("feat/delta", "delta.txt", "delta\n");
    let local = compose_integration(lab, &["integration", "feat/delta"]);

    // When: the cut runs with --corrects naming the abandoned cut.
    let corrected = knives_release(lab, home, &["cut", "--corrects", state.wrong.as_str()]);

    // Then: it is refused, naming the move to the published commit; nothing
    // is written, and the bookmark stays.
    let out = both_streams(&corrected);
    assert_eq!(corrected.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut integration --corrects {}: the composition in hand is not \
             integration@origin ({}), the commit a correction records: `jj bookmark set \
             integration -r {} --allow-backwards` moves it there; nothing was written",
            state.wrong.as_str(),
            state.published.short(),
            state.published.short()
        )),
        "{out}"
    );
    assert_eq!(state.events(), before, "{out}");
    assert_eq!(commit_at(lab, "integration"), local);
}

#[test]
fn a_dated_cut_refuses_a_sideways_bookmark_move() {
    // Given: two unrelated flat dated cuts.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "one\n");
    lab.branch("feat/beta", "beta.txt", "two\n");
    lab.octopus("release/2026-08-01", "feat/alpha", "feat/beta");
    lab.branch("feat/gamma", "gamma.txt", "three\n");
    lab.octopus("release/2026-08-02", "feat/alpha", "feat/gamma");
    let replacement = Repo::open(lab.work_path())
        .expect("open")
        .parents_of("release/2026-08-02")
        .expect("replacement dated cut parents")
        .into_iter()
        .map(|parent| parent.commit)
        .collect();

    // When: cut rebuilds the second merge under the first dated name.
    let moved = knives::commands::release::cut(
        lab.work_path(),
        &knives::commands::release::Cut {
            name: "release/2026-08-01".to_owned(),
            parents: replacement,
            provenance: vec![],
        },
        &ReleaseScheme::Dated,
    );

    // Then: Dated routing retains jj's sideways-move protection.
    assert!(moved.is_err(), "dated cuts must not move sideways");
}

#[test]
fn plan_for_a_fixed_release_ignores_a_non_publish_remote() {
    // Given: the same fixed release exists on both the publish remote and upstream.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "one\n");
    let entry = lab.repo_entry_with_release_branch("integration");
    let scheme = entry.release_scheme();
    let opened = Repo::open(lab.work_path()).expect("open");
    let carried = knives::release_model::carried_branches(&opened, entry.trunk(), &scheme)
        .expect("carried branches");
    let trunk = opened
        .resolve_commit(&entry.trunk_ref())
        .expect("upstream trunk");
    let mut parents = vec![trunk];
    parents.extend(carried.into_iter().map(|(_, commit)| commit));
    knives::commands::release::cut(
        lab.work_path(),
        &knives::commands::release::Cut {
            name: "integration".to_owned(),
            parents,
            provenance: vec![],
        },
        &scheme,
    )
    .expect("cut");
    lab.push_branch("integration");
    lab.jj_work(["bookmark", "track", "integration", "--remote", "upstream"]);
    lab.jj_work([
        "git",
        "push",
        "--remote",
        "upstream",
        "--bookmark",
        "integration",
    ]);
    lab.fetch_work();
    let upstream = Repo::open(lab.work_path())
        .expect("reopen after fetch")
        .resolve_commit("integration@upstream");
    assert!(upstream.is_ok(), "upstream fixed release must be present");
    lab.jj_work(["bookmark", "delete", "integration"]);

    // When: planning selects the newest fixed release without a local bookmark.
    let forge = knives::forge::fake::FakeForge::default();
    let heads = knives::consumer_pins::ConsumerHeadMemo::default();
    let consumers = knives::commands::release::ConsumerInputs {
        slugs: &[],
        locals: &[],
        forge: &forge,
        cache_root: None,
        heads: &heads,
    };
    let plan =
        knives::commands::release::plan(&lab::lab_fork(&lab, "a-repo", &entry), &consumers, &[])
            .expect("plan");

    // Then: upstream cannot be mistaken for the publish remote's release.
    assert_eq!(plan.release.as_deref(), Some("integration@origin"));
}

#[test]
fn a_fresh_cut_carries_every_branch_and_nothing_else() {
    // What a dated release is: a flat merge of the current tip of everything we
    // carry. Not the trunk, not other releases.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-07-29", "feat/alpha", "feat/beta");

    let repo = knives::jj::Repo::open(&lab.work).expect("open");
    let carried = knives::release_model::carried_branches(&repo, "main", &ReleaseScheme::Dated)
        .expect("carried");
    let names: Vec<&str> = carried.iter().map(|(branch, _)| branch.as_str()).collect();

    assert!(names.contains(&"feat/alpha"));
    assert!(names.contains(&"feat/beta"));
    assert!(
        !names.iter().any(|n| n.starts_with("release/")),
        "a release is not a branch we carry"
    );
    assert!(
        !names.contains(&"main"),
        "the trunk is not a branch we carry"
    );
}

#[test]
fn cutting_a_release_reaps_the_superseded_one() {
    // Given: an existing cut and a consumer following it by branch, with the
    // work checkout's working copy moved off the cut (a working copy on it
    // keeps it: tests/release_reap.rs).
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    lab.jj_work(["new", "main"]);
    let (home, _consumer) = release_test_home(&lab);

    // When: a newer release is cut through the binary.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: the superseded cut is reaped while the newer one remains.
    assert!(
        output.status.success(),
        "cut failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("reaped release/2026-08-04"), "{stdout}");
    let tips = Repo::open(&lab.work)
        .expect("reopen release repository")
        .bookmark_tips()
        .expect("read bookmark tips");
    assert!(
        !tips
            .keys()
            .any(|reference| reference.branch().as_str() == "release/2026-08-04")
    );
    assert!(
        tips.keys()
            .any(|reference| reference.branch().as_str() == "release/2026-08-05")
    );
}

#[test]
fn a_cut_identical_to_the_published_previous_cut_is_refused() {
    // Given: a cut that origin already holds at exactly this tree.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.jj_work([
        "git",
        "push",
        "--remote",
        "origin",
        "--bookmark",
        "release/2026-08-04",
    ]);
    lab.fetch_work();

    // When: nothing joined, advanced or moved, and a new name is asked for.
    let second = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: the name is refused with the facts — the published cut and its
    // commit — and nothing else; nothing is created.
    let stdout = String::from_utf8_lossy(&second.stdout);
    let published = commit_at(&lab, "release/2026-08-04@origin");
    assert!(
        stdout.contains(&format!(
            "demo: refusing to cut release/2026-08-05: identical to release/2026-08-04@origin ({}); nothing to cut\n",
            published.short()
        )),
        "{stdout}"
    );
    assert_eq!(
        second.status.code(),
        Some(i32::from(knives::cli::Exit::Incomplete.code())),
        "{stdout}"
    );
    let tips = Repo::open(&lab.work)
        .expect("reopen")
        .bookmark_tips()
        .expect("tips");
    assert!(
        !tips
            .keys()
            .any(|reference| reference.branch().as_str() == "release/2026-08-05")
    );
}

/// A two-member `release/2026-08-04`, cut by hand, pushed to origin and fetched
/// back, with a consumer whose current pin is `origin_pin`. The consumer's
/// checkout content is never scanned (pins are read at its origin trunk), so
/// only `origin_pin` decides how the release is pinned.
fn published_release_pinned(origin_pin: &str) -> (Lab, tempfile::TempDir) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    lab.octopus("release/2026-08-04", "feat/alpha", "feat/beta");
    lab.push_branch("release/2026-08-04");
    lab.fetch_work();
    let (home, _consumer) =
        release_test_home_pinned(&lab, "branch = \"release/2026-08-03\"", origin_pin);
    (lab, home)
}

fn has_release(lab: &Lab, name: &str) -> bool {
    Repo::open(&lab.work)
        .expect("reopen")
        .bookmark_tips()
        .expect("tips")
        .keys()
        .any(|reference| reference.branch().as_str() == name)
}

#[test]
fn an_identical_cut_is_allowed_when_every_pin_of_the_previous_cut_is_frozen() {
    // Given: a published cut that a consumer pins by revision. The edit verbs
    // refuse to touch it (editing in place reaches nobody) and point at a new
    // dated cut; a verbatim cut under the new name is therefore the only way
    // to obtain an editable composition, and must not be refused as identical.
    let (lab, home) = published_release_pinned("rev = \"release/2026-08-04\"");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let refused = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    let published = commit_at(&lab, "release/2026-08-04@origin");
    let mut carried = release_parents(&lab, "release/2026-08-04");
    carried.sort();

    // When: the new dated name the refusal asked for is cut, verbatim.
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it is named with the previous composition, says why an identical
    // composition was allowed, supersedes the pinned cut, and takes the edit
    // the old name refused.
    let stdout = String::from_utf8_lossy(&cut.stdout);
    assert_eq!(
        cut.status.code(),
        Some(i32::from(knives::cli::Exit::Ok.code())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "demo: release/2026-08-05 starts identical to release/2026-08-04@origin ({}); every pin of release/2026-08-04 is frozen, so this new name is the composition to edit — `include`, `advance`, `drop` or `rebase` it before pushing\n",
            published.short()
        )),
        "{stdout}"
    );
    let mut parents = release_parents(&lab, "release/2026-08-05");
    parents.sort();
    assert_eq!(parents, carried, "{stdout}");
    assert!(stdout.contains("reaped release/2026-08-04"), "{stdout}");
    assert!(!has_release(&lab, "release/2026-08-04"), "{stdout}");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    let included_stdout = String::from_utf8_lossy(&included.stdout);
    assert!(included.status.success(), "{included_stdout}");
    let mut parents = release_parents(&lab, "release/2026-08-05");
    parents.sort();
    carried.push(commit_at(&lab, "feat/gamma"));
    carried.sort();
    assert_eq!(parents, carried, "{included_stdout}");
}

#[test]
fn an_identical_cut_is_still_refused_when_a_consumer_follows_the_previous_cut() {
    // Given: the same published cut, but its consumer follows the branch
    // (`branch =`), so a repair reaches it in place and a verbatim cut under a
    // new name would ship nothing.
    let (lab, home) = published_release_pinned("branch = \"release/2026-08-04\"");
    let published = commit_at(&lab, "release/2026-08-04@origin");

    // When: a new name is asked for with nothing changed.
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: refused as identical, exactly as with no consumer at all.
    let stdout = String::from_utf8_lossy(&cut.stdout);
    assert_eq!(
        cut.status.code(),
        Some(i32::from(knives::cli::Exit::Incomplete.code())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "demo: refusing to cut release/2026-08-05: identical to release/2026-08-04@origin ({}); nothing to cut\n",
            published.short()
        )),
        "{stdout}"
    );
    assert!(!has_release(&lab, "release/2026-08-05"));
}

fn assert_refused_as_not_newest(output: &std::process::Output, name: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(i32::from(knives::cli::Exit::Incomplete.code())),
        "{name}: {stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "demo: refusing to cut {name}: release/2026-08-04 is the newest release, so a dated cut takes a name that sorts after it (the reap after a cut keeps only the newest name)\n"
        )),
        "{name}: {stdout}"
    );
}

#[test]
fn a_dated_cut_refuses_a_name_that_does_not_sort_after_the_newest_release() {
    // Given: a published cut a consumer follows, then a third branch included
    // locally, so the composition in hand differs from anything published.
    let (lab, home) = published_release_pinned("branch = \"release/2026-08-04\"");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(included.status.success(), "{included:?}");
    let edited = commit_at(&lab, "release/2026-08-04");

    for name in ["release/2026-08-04", "release/2026-08-03"] {
        // When: a name that does not sort after the newest release is asked for.
        let cut = knives_release(&lab, &home, &["cut", name]);

        // Then: refused before anything is built; the reap that follows a cut
        // would have taken the new name straight back.
        assert_refused_as_not_newest(&cut, name);
    }
    assert!(!has_release(&lab, "release/2026-08-03"));
    assert_eq!(commit_at(&lab, "release/2026-08-04"), edited);
}

#[test]
fn an_identical_cut_under_the_frozen_previous_cuts_own_or_an_older_name_is_refused() {
    // Given: the published cut every pin freezes — the state whose identical
    // cut is admitted under a newer name.
    let (lab, home) = published_release_pinned("rev = \"release/2026-08-04\"");
    let published = commit_at(&lab, "release/2026-08-04@origin");

    for name in ["release/2026-08-04", "release/2026-08-03"] {
        // When: the cut's own name or an older one is asked for, nothing changed.
        let cut = knives_release(&lab, &home, &["cut", name]);

        // Then: the name is refused before the frozen-pin exception can admit it.
        assert_refused_as_not_newest(&cut, name);
    }
    assert!(!has_release(&lab, "release/2026-08-03"));
    assert_eq!(commit_at(&lab, "release/2026-08-04"), published);
}

#[test]
fn a_cut_whose_composition_changed_since_publishing_is_named() {
    // Given: a published cut, then a third branch included locally.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    assert!(
        knives_release(&lab, &home, &["cut", "release/2026-08-04"])
            .status
            .success()
    );
    lab.jj_work([
        "git",
        "push",
        "--remote",
        "origin",
        "--bookmark",
        "release/2026-08-04",
    ]);
    lab.fetch_work();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let include = knives_release(&lab, &home, &["include", "feat/gamma", "--why", "test"]);
    assert!(include.status.success(), "{include:?}");

    // When: a new name is asked for.
    let second = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: the new name lands. The include moved local release/2026-08-04 past
    // its published copy, so the plan reports the two positions' trees differing
    // and the exit is Findings, not Ok; this test asserts only that the new name
    // landed and the identical-cut refusal did not fire.
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        stdout.contains("cut release/2026-08-05 as"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(!stdout.contains("nothing to cut"), "{stdout}");
    assert_ne!(
        second.status.code(),
        Some(i32::from(knives::cli::Exit::Incomplete.code())),
        "{stdout}"
    );
}

#[test]
fn a_cut_whose_member_was_rewritten_with_the_same_content_is_a_new_composition() {
    // Given: a published cut whose member is then re-described — same tree,
    // new commit — and advanced onto the release. The candidate's tree equals
    // the published cut's; its parents do not.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    assert!(
        knives_release(&lab, &home, &["cut", "release/2026-08-04"])
            .status
            .success()
    );
    lab.jj_work([
        "git",
        "push",
        "--remote",
        "origin",
        "--bookmark",
        "release/2026-08-04",
    ]);
    lab.fetch_work();
    let old_alpha = commit_at(&lab, "feat/alpha");
    lab.jj_work(["describe", "feat/alpha", "-m", "feat/alpha, reworded"]);
    let new_alpha = commit_at(&lab, "feat/alpha");
    assert_ne!(old_alpha, new_alpha, "describe must rewrite the member");
    let advance = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    assert!(advance.status.success(), "{advance:?}");
    let parents = release_parents(&lab, "release/2026-08-04");
    assert!(
        parents.contains(&new_alpha) && !parents.contains(&old_alpha),
        "the release must hold the rewritten member: {parents:?}"
    );
    assert_eq!(
        knives::jj::changed_files_between(
            &lab.work,
            "release/2026-08-04@origin",
            "release/2026-08-04"
        )
        .expect("compare trees"),
        Vec::<String>::new(),
        "the rewrite must leave the tree unchanged, or this test proves nothing"
    );

    // When: a new name is asked for.
    let second = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: same tree, different parents: the cut lands rather than being refused.
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        stdout.contains("cut release/2026-08-05 as"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(!stdout.contains("nothing to cut"), "{stdout}");
    assert!(
        release_parents(&lab, "release/2026-08-05").contains(&new_alpha),
        "the new cut must carry the rewritten member"
    );
}

#[test]
fn a_cut_identical_to_a_published_cut_known_only_remotely_is_refused() {
    // Given: the newest release is known only as `release/X@origin` (the local
    // bookmark forgotten after a push — tests/release_edit.rs does this), so
    // previous_release_for_cut names the remote ref.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    assert!(
        knives_release(&lab, &home, &["cut", "release/2026-08-04"])
            .status
            .success()
    );
    lab.jj_work([
        "git",
        "push",
        "--remote",
        "origin",
        "--bookmark",
        "release/2026-08-04",
    ]);
    lab.jj_work(["bookmark", "forget", "release/2026-08-04"]);
    lab.fetch_work();

    // When: a new name is asked for.
    let second = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: the comparison still finds the published copy, named once.
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        stdout.contains("identical to release/2026-08-04@origin ("),
        "{stdout}"
    );
    assert!(!stdout.contains("@origin@origin"), "{stdout}");
    assert_eq!(second.status.code(), Some(3), "{stdout}");
}

#[test]
fn a_fixed_scheme_cut_identical_to_its_published_position_is_refused() {
    // Given: a fixed release branch, cut and pushed, with nothing changed since.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = fixed_scheme_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        Repo::open(&lab.work)
            .expect("open first fixed cut")
            .resolve_commit("integration")
            .is_ok(),
        "first fixed cut was not named: {first:?}"
    );
    lab.push_branch("integration");
    lab.fetch_work();
    let published = commit_at(&lab, "integration@origin");

    // When: the fixed branch is cut again.
    let second = knives_release(&lab, &home, &["cut"]);

    // Then: refused as identical to the published position; the bookmark stays.
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        stdout.contains(&format!(
            "demo: refusing to cut integration: identical to integration@origin ({}); nothing to cut\n",
            published.short()
        )),
        "{stdout}"
    );
    assert_eq!(
        second.status.code(),
        Some(i32::from(knives::cli::Exit::Incomplete.code())),
        "{stdout}"
    );
    assert_eq!(commit_at(&lab, "integration"), published);
}

#[test]
fn a_fixed_scheme_cut_identical_to_its_published_position_is_refused_when_every_pin_is_frozen() {
    // Given: a fixed release branch, cut and pushed, that its only consumer
    // freezes by revision. A dated release in that state escapes through a new
    // dated name; a fixed branch has no other name to take, so the identical
    // cut stays refused and the remedy stays the edit verbs' fixed-scheme one.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let home = fixed_scheme_home_pinned(&lab, "rev = \"integration\"");
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{first:?}");
    lab.push_branch("integration");
    lab.fetch_work();
    let published = commit_at(&lab, "integration@origin");

    // When: the fixed branch is cut again with nothing changed.
    let second = knives_release(&lab, &home, &["cut"]);

    // Then: refused as identical; the bookmark stays where it was published.
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert_eq!(
        second.status.code(),
        Some(i32::from(knives::cli::Exit::Incomplete.code())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "demo: refusing to cut integration: identical to integration@origin ({}); nothing to cut\n",
            published.short()
        )),
        "{stdout}"
    );
    assert_eq!(commit_at(&lab, "integration"), published);
}

#[test]
fn a_named_cut_with_an_inconclusive_content_audit_returns_findings() {
    // Given: two members entangled in one file, so the cut is conflicted from birth
    // and neither member, read by its own lines, can be read in that file.
    let lab = Lab::new();
    lab.branch("feat/alpha", "shared.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);

    // When: the cut is named despite its deliberately non-fatal audit result.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: the name is retained, but automation receives the unresolved finding.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("content check inconclusive"), "{stdout}");
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        Repo::open(&lab.work)
            .expect("open named cut")
            .resolve_commit("release/2026-08-05")
            .is_ok(),
        "the inconclusive cut was not named"
    );
}

#[test]
fn a_named_cut_that_drops_the_test_count_returns_findings() {
    // Given: one member reports ten tests while another makes the merged tree
    // report five. The check compares the cut against a single contributing
    // branch — the first parent — so the low-count member must not be first.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "branch-count", "5\n");
    let (home, _consumer) = release_test_home(&lab);
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\ntest_count_command = \"if test -f branch-count; then cat branch-count; else printf 10; fi\"\n",
            lab.upstream.display(),
        ),
    )
    .expect("configure test counter");

    // When: the real cut command observes the lower count in its new tree.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: the cut remains named but reports the dropped-suite finding to automation.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("dropped that branch's tests"), "{stdout}");
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_cut_is_one_operation_described_for_the_op_log() {
    // Given: branches ready for a first cut. A cut used to be two operations
    // (build the merge, then name it after the audit) with a crash window
    // between them that stranded an anonymous merge; the audit now reads a
    // candidate that was never committed, so pass = one operation and
    // fail = none (#18).
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let operations_before = operation_ids(&lab.work);

    // When: the release is cut.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(
        output.status.success(),
        "cut failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Then: creating AND naming the audited release is ONE operation.
    let operations_after = operation_ids(&lab.work);
    assert_eq!(
        operations_after.len(),
        operations_before.len() + 1,
        "a cut must be one operation"
    );
    assert_eq!(
        newest_operation_description(&lab.work),
        "knives: cut release/2026-08-04"
    );
}

#[test]
fn a_discarded_candidate_leaves_no_trace() {
    // Given: a candidate cut that a failing audit would discard. The old flow
    // committed the merge before auditing, so a failure had to compensate with
    // an abandon — and a crash in between stranded an anonymous merge.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let repo = Repo::open(&lab.work).expect("open");
    let alpha = repo.resolve_commit("feat/alpha").expect("resolve alpha");
    let beta = repo.resolve_commit("feat/beta").expect("resolve beta");
    let trunk = repo.resolve_commit("main@origin").expect("resolve trunk");
    let operations_before = operation_ids(&lab.work);
    let visible_before = knives::jj::commits_matching(&lab.work, "all()").expect("list all");

    // When: the candidate is built, audit-shaped reads run against it, and it
    // is dropped without publishing.
    let candidate = knives::jj::candidate_release(
        &lab.work,
        knives::jj::CutSpec {
            source: None,
            parents: vec![alpha.clone(), beta],
            carriers: Vec::new(),
            message: "release: doomed candidate".to_owned(),
        },
    )
    .expect("build candidate");
    let conflicted = candidate.conflicted_files().expect("list conflicts");
    assert!(conflicted.is_empty(), "{conflicted:?}");
    let read = candidate
        .member_lines("feat/alpha", (&trunk, &alpha))
        .expect("read alpha's lines in the candidate");
    assert_eq!(
        read.reading,
        knives::own_lines::Reading::Carried,
        "alpha must be carried: {read:?}"
    );
    drop(candidate);

    // Then: no operation was written and no commit became visible.
    assert_eq!(operation_ids(&lab.work), operations_before);
    assert_eq!(
        knives::jj::commits_matching(&lab.work, "all()").expect("list all"),
        visible_before,
        "a discarded candidate leaked a commit"
    );
}

/// Registry home with `demo` on the fixed `integration` release branch.
fn fixed_scheme_registry(lab: &Lab) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("create config home");
    std::fs::write(
        home.path().join("repos.toml"),
        format!(
            "[repos.demo]\nupstream = \"{}\"\norigin = \"https://forge.invalid/acme/work.git\"\nrelease_branch = \"integration\"\n",
            lab.upstream.display(),
        ),
    )
    .expect("write fixed-scheme registry");
    home
}

/// [`fixed_scheme_registry`] plus an empty local consumer the release command
/// reads: nothing pins the fixed branch.
fn fixed_scheme_home(lab: &Lab) -> (tempfile::TempDir, tempfile::TempDir) {
    let home = fixed_scheme_registry(lab);
    let consumer = tempfile::tempdir().expect("create local consumer");
    std::fs::write(
        home.path().join("local-consumer"),
        consumer.path().display().to_string(),
    )
    .expect("write local consumer fixture path");
    (home, consumer)
}

/// [`fixed_scheme_registry`] plus a local consumer whose current pin is `pin`
/// (`branch = "…"` follows the fixed branch, `rev = "…"` freezes on it).
fn fixed_scheme_home_pinned(lab: &Lab, pin: &str) -> tempfile::TempDir {
    let home = fixed_scheme_registry(lab);
    let consumer = lab.consumer_with_pin_history(
        "pyproject.toml",
        &format!(
            "# checkout pin\nwork = {{ git = \"https://forge.invalid/acme/work.git\", {pin} }}\n"
        ),
        &format!(
            "# origin pin\nwork = {{ git = \"https://forge.invalid/acme/work.git\", {pin} }}\n"
        ),
    );
    std::fs::write(
        home.path().join("local-consumer"),
        consumer.display().to_string(),
    )
    .expect("write local consumer fixture path");
    home
}

#[test]
fn a_fixed_scheme_cut_carries_the_local_release_in_hand() {
    // Given: a fixed release branch, published, then edited locally. The cut
    // must name what is here — duplicating the stale published position would
    // silently revert the unpushed include.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = fixed_scheme_home(&lab);
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(
        Repo::open(&lab.work)
            .expect("open first fixed cut")
            .resolve_commit("integration")
            .is_ok(),
        "first fixed cut was not named: {first:?}"
    );
    lab.push_branch("integration");
    lab.fetch_work();
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(
        String::from_utf8_lossy(&included.stdout).contains("included feat/beta"),
        "{included:?}"
    );
    let repo = Repo::open(&lab.work).expect("open after the include");
    let alpha = repo.resolve_commit("feat/alpha").expect("alpha tip");
    let beta = repo.resolve_commit("feat/beta").expect("beta tip");
    let edited = repo
        .resolve_commit("integration")
        .expect("locally edited release tip");

    // When: the fixed branch is cut again.
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: the cut ran, and the composition in hand survived it: a fresh
    // commit whose parents are still both members. Its live predecessor differs
    // under the same fixed name, so reconciliation makes the completed cut a finding.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(i32::from(knives::cli::Exit::Findings.code())),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("cut integration as"), "{stdout}");
    let recut = commit_at(&lab, "integration");
    assert_ne!(recut, edited, "the fixed cut named nothing new: {stdout}");
    let parents = release_parents(&lab, "integration");
    assert!(
        parents.contains(&beta),
        "the cut reverted an unpushed include: {parents:?}\n{stdout}"
    );
    assert!(
        parents.contains(&alpha),
        "the cut lost a member it started with: {parents:?}\n{stdout}"
    );
}

/// The cut's line naming workspaces to forget, or `None` when it names none.
fn workspaces_to_forget(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .find(|line| line.contains("belong to branches that no longer exist"))
        .map(str::to_owned)
}

#[test]
fn a_cut_never_names_a_workspace_a_live_claim_holds_or_knives_never_made() {
    // Given: a cut, an agent holding it through `knives start` (a claim and a
    // workspace named after the release), and a workspace knives never made.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    let started = lab::knives_start(&lab, &home, "release/2026-08-04");
    assert!(started.status.success(), "{started:?}");
    let scratch = lab.temp_path().join("scratch-ws");
    lab.jj_work([
        "workspace",
        "add",
        "--name",
        "scratch",
        "--revision",
        "main@origin",
        scratch.to_str().expect("utf-8 path"),
    ]);

    // When: the next cut runs (its reap keeps the held release).
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it tells nobody to forget either workspace.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("cut release/2026-08-05 as "), "{stdout}");
    assert!(
        stdout.contains("  no workspace belongs to a branch that no longer exists\n"),
        "{stdout}"
    );
    assert_eq!(workspaces_to_forget(&stdout), None, "{stdout}");
    assert_eq!(output.status.code(), Some(1), "{stdout}");
}

#[test]
fn a_cut_never_names_a_workspace_only_a_live_claim_holds() {
    // Given: a branch an agent holds through `knives start` (a claim, a ledger
    // entry and workspace `feat-gamma`), whose bookmark is then deleted, so only
    // the claim says the workspace is in use.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let started = lab::knives_start(&lab, &home, "feat/gamma");
    assert!(started.status.success(), "{started:?}");
    lab.jj_work(["bookmark", "delete", "feat/gamma"]);

    // When: the next cut runs.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: the held workspace is not named.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("  no workspace belongs to a branch that no longer exists\n"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(workspaces_to_forget(&stdout), None, "{stdout}");
}

#[test]
fn a_cut_names_the_workspace_of_a_recorded_branch_that_is_gone() {
    // Given: a branch knives recorded in the ledger, its workspace, then the
    // branch deleted, with no claim on it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{first:?}");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let gamma = commit_at(&lab, "feat/gamma");
    let noted = lab::knives(
        &lab,
        &home,
        &[
            "notch",
            "feat/gamma",
            "-m",
            "abandoned experiment",
            "--evidence",
            gamma.as_str(),
            "--repo",
            "demo",
        ],
    );
    assert!(noted.status.success(), "{noted:?}");
    let leftover = lab.temp_path().join("feat-gamma-ws");
    lab.jj_work([
        "workspace",
        "add",
        "--name",
        "feat-gamma",
        "--revision",
        "feat/gamma",
        leftover.to_str().expect("utf-8 path"),
    ]);
    lab.jj_work(["bookmark", "delete", "feat/gamma"]);

    // When: the next cut runs.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: that workspace, and only it, is named.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        workspaces_to_forget(&stdout).as_deref(),
        Some("  1 workspace(s) belong to branches that no longer exist: feat-gamma"),
        "{stdout}"
    );
}

#[test]
fn a_cut_refuses_to_drop_a_member_an_edit_added_after_the_previous_cut() {
    // Given: a cut of `feat/alpha`, then `feat/beta` added to it by
    // `include`, which the ledger records as an edit; then the release's
    // bookmark moved back to the cut's commit, as a machine that never
    // fetched the edit still has it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stdout)
    );
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let beta = commit_at(&lab, "feat/beta");
    let included = knives_release(
        &lab,
        &home,
        &["include", "feat/beta", "--why", "added after the cut"],
    );
    assert!(
        included.status.success(),
        "{}",
        String::from_utf8_lossy(&included.stdout)
    );
    lab.jj_work([
        "bookmark",
        "set",
        "release/2026-08-04",
        "-r",
        cut.as_str(),
        "--allow-backwards",
    ]);

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it is refused, naming the member the newest recorded write of
    // the release in hand holds and the cut does not carry, and nothing is
    // cut: the edit's member is held as a cut's members are.
    let out = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains(beta.short()), "{out}");
    assert!(
        Repo::open(&lab.work)
            .expect("open work checkout")
            .resolve_commit("release/2026-08-05")
            .is_err(),
        "{out}"
    );
}

/// Both streams of a knives run, for an assertion's message.
fn both_streams(output: &std::process::Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn a_cut_without_a_member_only_the_newest_write_holds_says_to_move_the_release_to_that_write() {
    // Given: a cut of `feat/alpha`, then `feat/beta` added to it by
    // `include`, an edit; then the release's bookmark moved back to the
    // cut's commit, as a machine that never fetched the edit still has it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let edit = commit_at(&lab, "release/2026-08-04");
    lab.jj_work([
        "bookmark",
        "set",
        "release/2026-08-04",
        "-r",
        cut.as_str(),
        "--allow-backwards",
    ]);

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it is refused, and the refusal says to fetch and move the
    // release to the edit, naming its commit. It offers no `include`, which
    // on the older commit would write a second write of the release beside
    // the edit.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "  the candidate was discarded; run `knives sync`, then move release/2026-08-04 to \
             {}, its newest recorded write: `jj bookmark set release/2026-08-04 -r {} \
             --allow-backwards`, or re-run with --allow-drop to state the drop is intended\n",
            edit.short(),
            edit.short()
        )),
        "{out}"
    );
    assert!(!out.contains("restores a member"), "{out}");

    // When: the release is moved to the edit, as the refusal says, and the
    // next release is cut again.
    lab.jj_work([
        "bookmark",
        "set",
        "release/2026-08-04",
        "-r",
        edit.short(),
        "--allow-backwards",
    ]);
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it is cut, carrying both members.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(0), "{out}");
    assert_eq!(
        release_parents(&lab, "release/2026-08-05"),
        vec![commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta")],
        "{out}"
    );
}

#[test]
fn a_fixed_record_without_a_member_only_an_unpushed_edit_holds_says_to_move_the_release_to_it() {
    // Given: a fixed release cut of `feat/alpha` and pushed; `feat/beta`
    // included and pushed; `feat/gamma` included and not pushed; then the
    // release's bookmark moved back to the pushed edit, as a machine that
    // never fetched the newest edit still has it. The published composition
    // is no recorded cut, so a cut records it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    let (home, _consumer) = release_test_home(&lab);
    std::fs::remove_file(home.path().join("local-consumer")).expect("remove local consumer");
    let registry = home.path().join("repos.toml");
    let config = std::fs::read_to_string(&registry).expect("read registry");
    std::fs::write(
        &registry,
        format!("{config}release_branch = \"integration\"\n"),
    )
    .expect("configure fixed release branch");
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    lab.push_branch("integration");
    lab.fetch_work();
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let published = commit_at(&lab, "integration");
    lab.push_branch("integration");
    lab.fetch_work();
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let included = knives_release(&lab, &home, &["include", "feat/gamma"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let newest = commit_at(&lab, "integration");
    lab.jj_work([
        "bookmark",
        "set",
        "integration",
        "-r",
        published.as_str(),
        "--allow-backwards",
    ]);

    // When: the release is cut, which records the published composition.
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: it is refused, naming `feat/gamma`, which only the newest edit
    // holds, and saying to fetch and move the release to that edit, naming
    // its commit; nothing is recorded.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut: this cut of {} does not carry 1 member(s) which \
             integration's newest recorded write (an edit) holds:\n    feat/gamma@{}\n",
            published.short(),
            commit_at(&lab, "feat/gamma").short()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "  nothing was recorded; run `knives sync`, then move integration to {}, its newest \
             recorded write: `jj bookmark set integration -r {} --allow-backwards`, or re-run \
             with --allow-drop to state the drop is intended\n",
            newest.short(),
            newest.short()
        )),
        "{out}"
    );
}

#[test]
fn a_cut_names_include_for_a_previous_cut_member_and_the_newest_write_for_one_only_it_holds() {
    // Given: a cut of `feat/alpha` and `feat/gamma`; `feat/gamma` dropped,
    // then `feat/beta` included, two edits; then the release's bookmark
    // moved back to the drop, as a machine that fetched the drop and not the
    // include still has it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    let dropped = knives_release(
        &lab,
        &home,
        &["drop", "feat/gamma", "--why", "not this time"],
    );
    assert!(dropped.status.success(), "{}", both_streams(&dropped));
    let after_drop = commit_at(&lab, "release/2026-08-04");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let included = knives_release(&lab, &home, &["include", "feat/beta"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let newest = commit_at(&lab, "release/2026-08-04");
    lab.jj_work([
        "bookmark",
        "set",
        "release/2026-08-04",
        "-r",
        after_drop.as_str(),
        "--allow-backwards",
    ]);

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it is refused, naming `feat/gamma` with the previous cut and
    // `feat/beta` with the newest write, and each one's remedy: the move to
    // the newest write, named, for the member only that write holds, then
    // `include` for the previous cut's member.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut: the previous cut release/2026-08-04 recorded 1 member(s) this \
             cut does not carry:\n    feat/gamma@{}\n",
            commit_at(&lab, "feat/gamma").short()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "demo: refusing to cut: this cut does not carry 1 member(s) which \
             release/2026-08-04's newest recorded write (an edit) holds:\n    feat/beta@{}\n",
            commit_at(&lab, "feat/beta").short()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "  the candidate was discarded; run `knives sync`, then move release/2026-08-04 to \
             {}, its newest recorded write: `jj bookmark set release/2026-08-04 -r {} \
             --allow-backwards`; `knives release include <branch>` restores a member the \
             previous cut recorded, or re-run with --allow-drop to state the drop is intended\n",
            newest.short(),
            newest.short()
        )),
        "{out}"
    );

    // When: the remedy is followed in the order it is printed: the release
    // moved to its newest write, then `feat/gamma` included.
    lab.jj_work([
        "bookmark",
        "set",
        "release/2026-08-04",
        "-r",
        newest.as_str(),
        "--allow-backwards",
    ]);
    let restored = knives_release(&lab, &home, &["include", "feat/gamma"]);

    // Then: the include is written on the newest write, not beside it, so
    // the release holds all three members.
    assert!(restored.status.success(), "{}", both_streams(&restored));
    let members = ["feat/alpha", "feat/beta", "feat/gamma"].map(|branch| commit_at(&lab, branch));
    let parents = release_parents(&lab, "release/2026-08-04");
    assert_eq!(parents.len(), 3, "{parents:?}");
    assert!(
        members.iter().all(|member| parents.contains(member)),
        "{parents:?}"
    );

    // When: the next release is cut again.
    let again = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it goes ahead, with the three members.
    assert!(again.status.success(), "{}", both_streams(&again));
    let cut = release_parents(&lab, "release/2026-08-05");
    assert!(members.iter().all(|member| cut.contains(member)), "{cut:?}");
}

#[test]
fn a_fixed_record_without_a_member_a_pushed_drop_removed_names_include_for_it() {
    // Given: a fixed release cut of `feat/alpha` and `feat/gamma` and
    // pushed; then `feat/gamma` dropped, an edit, and the drop pushed. The
    // published composition is no recorded cut, so a cut records it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let (home, _consumer) = release_test_home(&lab);
    std::fs::remove_file(home.path().join("local-consumer")).expect("remove local consumer");
    let registry = home.path().join("repos.toml");
    let config = std::fs::read_to_string(&registry).expect("read registry");
    std::fs::write(
        &registry,
        format!("{config}release_branch = \"integration\"\n"),
    )
    .expect("configure fixed release branch");
    let first = knives_release(&lab, &home, &["cut"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    lab.push_branch("integration");
    lab.fetch_work();
    let dropped = knives_release(
        &lab,
        &home,
        &["drop", "feat/gamma", "--why", "not this time"],
    );
    assert!(dropped.status.success(), "{}", both_streams(&dropped));
    lab.push_branch("integration");
    lab.fetch_work();

    // When: the release is cut, which records the published composition.
    let output = knives_release(&lab, &home, &["cut"]);

    // Then: it is refused, naming `feat/gamma` with the previous cut and
    // `include` as its remedy; nothing is recorded.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut: the previous cut integration recorded 1 member(s) this cut \
             of {} does not carry:\n    feat/gamma@{}\n  nothing was recorded; `knives release \
             include <branch>` restores a member the previous cut recorded, or re-run with \
             --allow-drop to state the drop is intended\n",
            commit_at(&lab, "integration").short(),
            commit_at(&lab, "feat/gamma").short()
        )),
        "{out}"
    );
}

#[test]
fn a_cut_refuses_to_drop_a_fix_an_adopt_recorded_after_the_previous_cut() {
    // Given: a cut of `feat/alpha` and `feat/beta`, fixed by hand in place
    // (`jj squash` into it, which keeps its change id) and adopted, which the
    // ledger records as its newest write; then the release's bookmark back
    // at the cut's commit, as a machine that never fetched the adopt has it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stdout)
    );
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.jj_work(["new", "-r", "release/2026-08-04"]);
    std::fs::write(lab.work_path().join("fix.txt"), "fixed by hand\n").expect("write fix.txt");
    lab.jj_work(["squash", "--into", "release/2026-08-04"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "release/2026-08-04", "--why", "a fix by hand"],
    );
    assert!(
        adopted.status.success(),
        "{}",
        String::from_utf8_lossy(&adopted.stdout)
    );
    let adopt = commit_at(&lab, "release/2026-08-04");
    assert_ne!(adopt, cut, "the squash rewrote the release");
    lab.jj_work([
        "bookmark",
        "set",
        "release/2026-08-04",
        "-r",
        cut.as_str(),
        "--allow-backwards",
    ]);

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it is refused, naming the adopt's commit, and nothing is cut:
    // the cut would duplicate the commit the adopt replaced and drop the fix.
    let out = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(out.contains(adopt.short()), "{out}");
    assert!(
        Repo::open(&lab.work)
            .expect("open work checkout")
            .resolve_commit("release/2026-08-05")
            .is_err(),
        "{out}"
    );
}

/// A cut of `feat/alpha` and `feat/beta`, then `files` added by hand in
/// place (`jj squash` into the release, which keeps its change id) and
/// adopted, which the ledger records as the release's newest write; then
/// the release's bookmark back at the cut's commit, as a machine that never
/// fetched the adopt has it. Returns the adopt's commit.
fn release_behind_its_adopted_fix(
    files: &[&str],
) -> (Lab, tempfile::TempDir, knives::ids::CommitId) {
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.jj_work(["new", "-r", "release/2026-08-04"]);
    for file in files {
        std::fs::write(lab.work_path().join(file), "fixed by hand\n").expect("write the fix");
    }
    lab.jj_work(["squash", "--into", "release/2026-08-04"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "release/2026-08-04", "--why", "a fix by hand"],
    );
    assert!(adopted.status.success(), "{}", both_streams(&adopted));
    let adopt = commit_at(&lab, "release/2026-08-04");
    assert_ne!(adopt, cut, "the squash rewrote the release");
    lab.jj_work([
        "bookmark",
        "set",
        "release/2026-08-04",
        "-r",
        cut.as_str(),
        "--allow-backwards",
    ]);
    (lab, home, adopt)
}

#[test]
fn a_cut_without_a_fix_an_adopt_recorded_goes_ahead_only_where_allow_drop_names_each_file() {
    // Given: the release's bookmark back at the cut, behind the adopt of its
    // fix by hand at `also.txt` and `fix.txt`.
    let (lab, home, adopt) = release_behind_its_adopted_fix(&["also.txt", "fix.txt"]);
    let not_cut = || {
        Repo::open(&lab.work)
            .expect("open work checkout")
            .resolve_commit("release/2026-08-05")
            .is_err()
    };

    // When: the next release is cut with the drop of one file stated.
    let one = knives_release(
        &lab,
        &home,
        &["cut", "release/2026-08-05", "--allow-drop", "fix.txt"],
    );

    // Then: it is refused, naming the adopt and both files, and giving the
    // `--allow-drop` of each; nothing is cut.
    let out = both_streams(&one);
    assert_eq!(one.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut: this cut does not carry the fix by hand of \
             release/2026-08-04's adopt {}, in 2 file(s): also.txt, fix.txt\n",
            adopt.short()
        )),
        "{out}"
    );
    assert!(
        out.contains("  name each drop: --allow-drop also.txt --allow-drop fix.txt\n"),
        "{out}"
    );
    assert!(not_cut(), "{out}");

    // When: both drops are stated, and one more value that names no drop.
    let stray = knives_release(
        &lab,
        &home,
        &[
            "cut",
            "release/2026-08-05",
            "--allow-drop",
            "also.txt",
            "--allow-drop",
            "fix.txt",
            "--allow-drop",
            "nothing.txt",
        ],
    );

    // Then: it is refused for that value, no line says the cut goes without
    // a file, and nothing is cut.
    let stray_out = both_streams(&stray);
    assert_eq!(stray.status.code(), Some(3), "{stray_out}");
    assert!(
        stray_out.contains(
            "demo: refusing: --allow-drop nothing.txt names no drop of this write; nothing was \
             written\n"
        ),
        "{stray_out}"
    );
    assert!(
        !stray_out.contains("--allow-drop: cutting without"),
        "{stray_out}"
    );
    assert!(not_cut(), "{stray_out}");

    // When: each drop is stated, one file by the adopt and its path.
    let adopt_file = format!("{}:fix.txt", adopt.short());
    let both = knives_release(
        &lab,
        &home,
        &[
            "cut",
            "release/2026-08-05",
            "--allow-drop",
            "also.txt",
            "--allow-drop",
            &adopt_file,
        ],
    );

    // Then: it is cut without the fix, and both its line and its event name
    // the adopt, its release, its commit and both files.
    let both_out = both_streams(&both);
    assert_eq!(both.status.code(), Some(0), "{both_out}");
    assert!(
        both_out.contains(&format!(
            "demo: --allow-drop: cutting without the fix by hand of release/2026-08-04's adopt \
             {}, in 2 file(s): also.txt, fix.txt\n",
            adopt.short()
        )),
        "{both_out}"
    );
    let entries = knives::ledger::Ledger::at(home.path().join("ledger").join("demo"))
        .read()
        .expect("read ledger")
        .entries;
    let event = entries
        .iter()
        .rev()
        .find(|entry| entry.subject.as_deref() == Some("release/2026-08-05"))
        .unwrap_or_else(|| panic!("no cut event: {entries:?}"));
    assert!(
        event.text.contains(&format!(
            "; previous cut release/2026-08-04 recorded 2 member(s); all carried; without the fix \
             by hand of release/2026-08-04's adopt {}, in 2 file(s): also.txt, fix.txt",
            adopt.short()
        )),
        "{}",
        event.text
    );
}

#[test]
fn a_cut_without_a_conflict_an_adopt_resolved_says_to_move_the_release_to_it_and_goes_ahead_there()
{
    // Given: a cut of `feat/alpha` and `feat/beta`, which both write
    // `shared.txt`, so the cut leaves it conflicted; the conflict resolved by
    // hand in place (`jj edit`, which keeps the change id) and adopted; then
    // the release's bookmark back at the conflicted cut, as a machine that
    // never fetched the adopt has it.
    let lab = Lab::new();
    lab.branch("feat/alpha", "shared.txt", "alpha\n");
    lab.branch("feat/beta", "shared.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(
        String::from_utf8_lossy(&first.stdout).contains("cut release/2026-08-04 as"),
        "{}",
        both_streams(&first)
    );
    let cut = commit_at(&lab, "release/2026-08-04");
    lab.jj_work(["edit", "release/2026-08-04"]);
    std::fs::write(lab.work_path().join("shared.txt"), "alpha\nbeta\n").expect("resolve");
    lab.jj_work(["new", "-r", "main@origin"]);
    let adopted = knives_release(&lab, &home, &["adopt", "release/2026-08-04"]);
    assert!(adopted.status.success(), "{}", both_streams(&adopted));
    let adopt = commit_at(&lab, "release/2026-08-04");
    assert_ne!(adopt, cut, "the resolution rewrote the release");
    lab.jj_work([
        "bookmark",
        "set",
        "release/2026-08-04",
        "-r",
        cut.as_str(),
        "--allow-backwards",
    ]);

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it is refused, naming the adopt and the file it resolved by hand,
    // and the refusal says to fetch and move the release to the adopt, or
    // to keep the new content by an adopt of it.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!(
            "demo: refusing to cut: this cut does not carry the fix by hand of \
             release/2026-08-04's adopt {}, in 1 file(s): shared.txt\n",
            adopt.short()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "  the candidate was discarded; run `knives sync`, then move release/2026-08-04 to \
             {}, its newest recorded write: `jj bookmark set release/2026-08-04 -r {} \
             --allow-backwards`; to keep the new content of those files, edit \
             release/2026-08-04 by hand to hold it and run `knives release adopt \
             release/2026-08-04`, or re-run with --allow-drop to state the drop is intended\n",
            adopt.short(),
            adopt.short()
        )),
        "{out}"
    );

    // When: the release is moved to the adopt, as the refusal says, and the
    // next release is cut again.
    lab.jj_work([
        "bookmark",
        "set",
        "release/2026-08-04",
        "-r",
        adopt.as_str(),
        "--allow-backwards",
    ]);
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it is cut, and it carries the resolution.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(0), "{out}");
    assert_eq!(
        Repo::open(&lab.work)
            .expect("open work checkout")
            .file_bytes(&commit_at(&lab, "release/2026-08-05"), "shared.txt")
            .expect("read shared.txt"),
        Some(b"alpha\nbeta\n".to_vec()),
        "{out}"
    );
}

#[test]
fn a_cut_refuses_to_drop_a_member_whose_older_version_it_carries() {
    // Given: a cut of `feat/alpha` and `feat/beta`; `feat/beta` then changed
    // in place (`jj squash` into it, which keeps its change id), so jj
    // rebases the cut onto it; the next release cut, which records the newer
    // `feat/beta`; then that release's bookmark at the first cut's commit,
    // whose parent is the older `feat/beta`.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    let cut = commit_at(&lab, "release/2026-08-04");
    let older = commit_at(&lab, "feat/beta");
    lab.jj_work(["new", "-r", "feat/beta"]);
    std::fs::write(lab.work_path().join("more.txt"), "more of beta\n").expect("write more.txt");
    lab.jj_work(["squash", "--into", "feat/beta"]);
    lab.jj_work(["new", "-r", "main@origin"]);
    let newer = commit_at(&lab, "feat/beta");
    assert_ne!(newer, older, "the squash rewrote feat/beta");
    let second = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    assert!(second.status.success(), "{}", both_streams(&second));
    assert!(
        release_parents(&lab, "release/2026-08-05").contains(&newer),
        "{}",
        both_streams(&second)
    );
    lab.jj_work([
        "bookmark",
        "set",
        "release/2026-08-05",
        "-r",
        cut.as_str(),
        "--allow-backwards",
    ]);

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-06"]);

    // Then: it is refused, naming the newer `feat/beta`, and nothing is cut:
    // the older version shares its change id, but it is what the newer one
    // replaced, and it lacks `more.txt`.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(3), "{out}");
    assert!(
        out.contains(&format!("    feat/beta@{}\n", newer.short())),
        "{out}"
    );
    assert!(
        Repo::open(&lab.work)
            .expect("open work checkout")
            .resolve_commit("release/2026-08-06")
            .is_err(),
        "{out}"
    );
}

#[test]
fn a_cut_after_an_advance_to_a_member_rebased_in_another_clone_goes_ahead() {
    // Given: a cut of `feat/alpha` and `feat/beta`; `feat/alpha` pushed, then
    // rebased in a second clone onto an upstream trunk that writes its file
    // too, the conflict resolved there on alpha's lines, and pushed; fetched
    // here, where no operation records that rewrite; then `advance`, which
    // records the rebased `feat/alpha` as the member.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    let older = commit_at(&lab, "feat/alpha");
    lab.push_branch("feat/alpha");
    lab.upstream_trunk_file("alpha.txt", "trunk\n");
    let second = lab.second.clone();
    let upstream = lab.upstream.display().to_string();
    lab.jj_at(
        &second,
        ["git", "remote", "add", "upstream", upstream.as_str()],
    );
    lab.jj_at(&second, ["git", "fetch", "--all-remotes"]);
    lab.jj_at(
        &second,
        ["bookmark", "track", "feat/alpha", "--remote", "origin"],
    );
    lab.jj_at(
        &second,
        ["rebase", "-r", "feat/alpha", "-d", "main@upstream"],
    );
    lab.jj_at(&second, ["edit", "feat/alpha"]);
    std::fs::write(second.join("alpha.txt"), "trunk\nalpha\n").expect("resolve alpha.txt");
    lab.jj_at(&second, ["new"]);
    lab.jj_at(
        &second,
        [
            "git",
            "push",
            "--remote",
            "origin",
            "--bookmark",
            "feat/alpha",
        ],
    );
    lab.fetch_work();
    let rebased = commit_at(&lab, "feat/alpha");
    assert_ne!(rebased, older, "the second clone rebased feat/alpha");
    let advanced = knives_release(&lab, &home, &["advance", "feat/alpha"]);
    assert!(advanced.status.success(), "{}", both_streams(&advanced));

    // When: the next release is cut.
    let output = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: it goes ahead with the rebased `feat/alpha`: the newest recorded
    // write names it, with the change id of the member the previous cut
    // recorded, so that older member is superseded and not held.
    let out = both_streams(&output);
    assert_eq!(output.status.code(), Some(0), "{out}");
    assert!(
        release_parents(&lab, "release/2026-08-05").contains(&rebased),
        "{out}"
    );
}

/// Whether `event`'s text names `commit` among the members it records as
/// dropped (`dropped: …` or `dropped from …: …`).
fn records_dropped(event: &knives::ledger::Entry, commit: &knives::ids::CommitId) -> bool {
    event
        .text
        .split("; ")
        .any(|part| part.starts_with("dropped") && part.contains(commit.short()))
}

#[test]
fn a_member_dropped_before_a_fast_forward_is_a_drop_on_the_candidate_path() {
    // Given: [`first_fixed_cut`] W0 (`feat/alpha`, `feat/beta`), pushed;
    // `drop feat/beta`, an edit; then the fork recipe's fast-forward, which
    // gives the release the parents `feat/alpha` and W0, the carrier, whose
    // history holds `feat/beta`, adopted and not pushed: the cut composes a
    // candidate of the request's parents, `feat/alpha` alone, W0 left out.
    let (lab, home, w0) = first_fixed_cut();
    let (alpha, beta) = (commit_at(&lab, "feat/alpha"), commit_at(&lab, "feat/beta"));
    let dropped = knives_release(&lab, &home, &["drop", "feat/beta", "--why", "withdrawn"]);
    assert!(
        dropped.status.success(),
        "fixture: {}",
        both_streams(&dropped)
    );
    lab::fast_forward(&lab, "integration");
    let adopted = knives_release(
        &lab,
        &home,
        &["adopt", "integration", "--why", "fast-forward onto W0"],
    );
    assert!(
        adopted.status.success(),
        "fixture: {}",
        both_streams(&adopted)
    );
    let parents = release_parents(&lab, "integration");
    assert!(
        parents.len() == 2 && parents.contains(&alpha) && parents.contains(&w0),
        "fixture: the adopt's parents are `feat/alpha` and W0: {parents:?}"
    );
    assert_eq!(
        commit_at(&lab, "integration@origin"),
        w0,
        "fixture: the adopt is not pushed"
    );
    let before = ledger_len(&home);

    // When: a plain cut runs.
    let refused = knives_release(&lab, &home, &["cut"]);
    let out = both_streams(&refused);

    // Then: refused, naming `feat/beta` a drop that `--allow-drop` states,
    // never a member whose lines the candidate lost: its own parents do not
    // hold it. Nothing is written.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(!out.contains("--allow-loss"), "{out}");
    assert!(
        out.contains(&format!("--allow-drop {}", beta.short())),
        "{out}"
    );
    assert_eq!(ledger_len(&home), before, "{out}");

    // When: the cut with `--allow-drop <feat/beta>`.
    let cut = knives_release(&lab, &home, &["cut", "--allow-drop", beta.short()]);
    let out = both_streams(&cut);

    // Then: the candidate of `feat/alpha` is cut, and its event names
    // `feat/beta` dropped and no line of it lost.
    assert_ne!(cut.status.code(), Some(3), "{out}");
    assert_eq!(release_parents(&lab, "integration"), [alpha], "{out}");
    let event = newest_integration_event(&home);
    assert_eq!(
        event.evidence.first(),
        Some(&commit_at(&lab, "integration").as_str().to_owned()),
        "{out}"
    );
    assert!(records_dropped(&event, &beta), "{event:?}");
    assert!(!event.text.contains("; lost: "), "{event:?}");
}

/// Whether `release/2026-08-05` is not cut: no ref of it resolves here.
fn not_cut(lab: &Lab) -> bool {
    Repo::open(&lab.work)
        .expect("open work checkout")
        .resolve_commit("release/2026-08-05")
        .is_err()
}

#[test]
fn a_dated_cut_records_lost_lines_of_a_member_another_member_holds_as_a_loss_reference() {
    // Given: release/2026-08-04, a cut of `feat/alpha` (`alpha one`, `alpha
    // two`) and `feat/beta`; `drop feat/alpha`; then `feat/alpha` moved to a
    // commit on its old tip that rewrites `alpha two`, and `include
    // feat/alpha`. The previous cut lists the old tip, and the newest write
    // the new one, which holds the old one in its history.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha one\nalpha two\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);
    let first = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    assert!(first.status.success(), "{}", both_streams(&first));
    let old = commit_at(&lab, "feat/alpha");
    let dropped = knives_release(&lab, &home, &["drop", "feat/alpha", "--why", "reworked"]);
    assert!(dropped.status.success(), "{}", both_streams(&dropped));
    lab::extend_branch(&lab, "feat/alpha", "alpha.txt", "alpha one\nalpha TWO\n");
    let new = commit_at(&lab, "feat/alpha");
    let included = knives_release(&lab, &home, &["include", "feat/alpha"]);
    assert!(included.status.success(), "{}", both_streams(&included));
    let before = ledger_len(&home);

    // When: the next release is cut with no flag.
    let refused = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    let out = both_streams(&refused);

    // Then: refused, naming `alpha two` and the old tip, offering
    // `--allow-loss`, never `--allow-drop` or `dropped`; nothing is cut or
    // recorded.
    assert_eq!(refused.status.code(), Some(3), "{out}");
    assert!(out.contains("alpha two"), "{out}");
    assert!(out.contains(old.short()), "{out}");
    assert!(out.contains("--allow-loss"), "{out}");
    assert!(!out.contains("--allow-drop"), "{out}");
    assert!(!out.contains("dropped"), "{out}");
    assert!(not_cut(&lab), "{out}");
    assert_eq!(ledger_len(&home), before, "{out}");

    // When: the cut with `--allow-drop` naming the old tip.
    let stated = knives_release(
        &lab,
        &home,
        &["cut", "release/2026-08-05", "--allow-drop", old.short()],
    );
    let out = both_streams(&stated);

    // Then: still refused, as the old tip is no drop, naming `--allow-loss`;
    // nothing is cut or recorded.
    assert_eq!(stated.status.code(), Some(3), "{out}");
    assert!(out.contains("--allow-loss"), "{out}");
    assert!(not_cut(&lab), "{out}");
    assert_eq!(ledger_len(&home), before, "{out}");

    // When: the cut with `--allow-loss <reason>`.
    let reason = "review: feat/alpha rewrote alpha two";
    let cut = knives_release(
        &lab,
        &home,
        &["cut", "release/2026-08-05", "--allow-loss", reason],
    );
    let out = both_streams(&cut);

    // Then: cut, merging the new tip; its event records `alpha.txt:2` lost
    // for the old tip, with the reason, names nothing dropped, and keeps the
    // old tip as a loss reference, not in its evidence.
    assert!(cut.status.success(), "{out}");
    assert!(
        release_parents(&lab, "release/2026-08-05").contains(&new),
        "{out}"
    );
    let event = ledger_entries(&home).pop().expect("the cut's event");
    let lost = format!("; lost: alpha.txt:2 ({}: 1 line(s), lost in ", old.short());
    let why = format!("; why lost: {reason}");
    assert!(
        event.text.starts_with("cut release/2026-08-05 as "),
        "{event:?}"
    );
    assert!(event.text.contains(&lost), "{event:?}");
    assert!(event.text.contains(&why), "{event:?}");
    assert!(!event.text.contains("dropped"), "{event:?}");
    assert_eq!(event.loss_references, [old.as_str()], "{event:?}");
    assert!(!records_member(&event, &old), "{event:?}");
}

#[test]
fn a_cut_whose_commit_store_takes_no_write_fails_before_it_reads_a_member() {
    // Given (INFRA-10245): release/2026-08-04, a cut of alpha and beta, and
    // an empty `packed-refs.lock` that no process holds in the colocated
    // checkout's Git directory, as one stood in oh-my-pi's checkout when its
    // cut failed after eight minutes of reading members. jj's Git backend
    // writes a `refs/jj/keep/` ref for each commit it writes, and Git's ref
    // store takes `packed-refs.lock` for that write while the file exists, so
    // the commit store takes no write.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = lab::home_after_first_cut(&lab);
    let lock = lab.work.join(".git/packed-refs.lock");
    std::fs::write(&lock, b"").expect("plant a stale packed-refs lock");

    // When: the next release is cut, held at the orphan gate's revset query,
    // the cut's first jj query, which it makes after its plan read every
    // member.
    let holding = lab::Holding::new(&lab::on_path("jj"), "*knives_internal_query*");
    let mut cut = release_command(
        &lab,
        &home,
        ReleaseOutput::Text,
        &["cut", "release/2026-08-05"],
    );
    let started = std::time::Instant::now();
    let failed = match holding.hold(&mut cut) {
        Ok(child) => panic!(
            "the cut read its members and reached the orphan gate's revset query before it \
             found that the commit store takes no write: {}",
            lab::text(&holding.release(child))
        ),
        Err(output) => output,
    };
    let took = started.elapsed();

    // Then: it fails within seconds, naming neither member, with the error
    // its first commit write gives: the lock, and that the command can be run
    // again once it is gone. The lock is left as it was, and nothing is cut.
    let out = both_streams(&failed);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    let stdout = String::from_utf8_lossy(&failed.stdout);
    assert!(!failed.status.success(), "{out}");
    assert!(
        stderr.contains("could not open jj repository at commit store: Could not lock packed refs"),
        "{out}"
    );
    let shown = format!("Git ref lock: {lock:?}");
    assert!(
        stderr
            .lines()
            .any(|line| line.contains(&shown) && line.contains("Retry the command.")),
        "{out}"
    );
    assert!(
        !stdout.contains("feat/alpha") && !stdout.contains("feat/beta"),
        "the cut read a member before it failed: {out}"
    );
    assert!(
        took < std::time::Duration::from_secs(30),
        "the cut took {took:?} to fail: {out}"
    );
    assert_eq!(
        std::fs::read(&lock).expect("the lock is left in place"),
        b"",
        "{out}"
    );
    assert!(not_cut(&lab), "{out}");

    // When: the lock is gone, and the cut runs again.
    std::fs::remove_file(&lock).expect("remove the test's lock");
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);

    // Then: the commit store takes its writes, and the release is cut.
    let out = both_streams(&cut);
    assert!(cut.status.success(), "{out}");
    assert!(!not_cut(&lab), "{out}");
}

#[test]
fn a_cut_and_an_edit_leave_no_keep_ref_of_a_candidate_they_dropped() {
    // A cut audits a candidate built in a transaction it drops, and an edit
    // does the same; each then writes the release again in a transaction it
    // commits. jj's Git backend keeps a `refs/jj/keep/` ref for every commit
    // written through it, so each dropped candidate stayed in the repository
    // under a ref no operation names (INFRA-10245).
    // Given: two branches.
    let lab = Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.branch("feat/beta", "beta.txt", "beta\n");
    let (home, _consumer) = release_test_home(&lab);

    // When: the first release is cut, then a third branch is included.
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-04"]);
    let after_cut = lab::keep_refs_of_dropped_commits(&lab.work);
    lab.branch("feat/gamma", "gamma.txt", "gamma\n");
    let include = knives_release(&lab, &home, &["include", "feat/gamma"]);
    let after_include = lab::keep_refs_of_dropped_commits(&lab.work);

    // Then: both wrote, and every keep ref names a commit jj holds, or the
    // commit-store probe.
    assert!(cut.status.success(), "{}", both_streams(&cut));
    assert!(include.status.success(), "{}", both_streams(&include));
    assert!(
        after_cut.is_empty() && after_include.is_empty(),
        "keep refs of dropped commits: after the cut {after_cut:?}, after the include \
         {after_include:?}"
    );
}

#[test]
fn checks_of_a_fix_by_hand_leave_no_keep_ref_of_a_commit_they_dropped() {
    // An adopt measures a fix by hand against a fresh merge of the release's
    // parents, and each later edit and cut checks that what it writes still
    // holds the fix: each builds that merge, and replays the fix onto what it
    // checks, in a transaction it drops (INFRA-10245).
    // Given: a release whose conflict in `f` was resolved by hand and adopted.
    let (lab, home) = lab::adopted_release(lab::Resolution::DVersion);
    let after_adopt = lab::keep_refs_of_dropped_commits(&lab.work);

    // When: another branch is included, and the next release is cut.
    lab.branch("feat/z", "z.txt", "z\n");
    let include = knives_release(&lab, &home, &["include", "feat/z"]);
    let after_include = lab::keep_refs_of_dropped_commits(&lab.work);
    let cut = knives_release(&lab, &home, &["cut", "release/2026-08-05"]);
    let after_cut = lab::keep_refs_of_dropped_commits(&lab.work);

    // Then: both wrote, and every keep ref names a commit jj holds, or the
    // commit-store probe.
    assert!(include.status.success(), "{}", both_streams(&include));
    assert!(cut.status.success(), "{}", both_streams(&cut));
    assert!(
        after_adopt.is_empty() && after_include.is_empty() && after_cut.is_empty(),
        "keep refs of dropped commits: after the adopt {after_adopt:?}, after the include \
         {after_include:?}, after the cut {after_cut:?}"
    );
}
