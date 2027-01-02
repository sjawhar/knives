#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

#[path = "common/lab.rs"]
mod lab;
// allow: SIZE_OK: 2473 lines - real-binary gh passthrough scenarios share one fixture and process harness.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fake_gh() -> (tempfile::TempDir, PathBuf) {
    fake_gh_exiting(0)
}

fn fake_gh_exiting(code: i32) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("fake gh dir");
    let log = dir.path().join("gh.log");
    let gh = dir.path().join("gh");
    fs::write(
        &gh,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_GH_LOG\"\n\
             printf 'GH_TOKEN=%s\\n' \"${{GH_TOKEN:-unset}}\" >> \"$FAKE_GH_LOG\"\n\
             printf 'BRANCH=%s\\n' \"$(git symbolic-ref --short HEAD 2>&1)\" >> \"$FAKE_GH_LOG\"\n\
             printf 'GH_ENTERPRISE_TOKEN=%s\\n' \"${{GH_ENTERPRISE_TOKEN:-unset}}\" >> \"$FAKE_GH_LOG\"\n\
             exit {code}\n"
        ),
    )
    .expect("write fake gh");
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).expect("chmod fake gh");
    (dir, log)
}

fn fake_app_token() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("fake helper dir");
    let helper = dir.path().join("gh-app-token");
    fs::write(
        &helper,
        "#!/bin/sh\nowner=$(sed -n 's|^path=\\([^/]*\\)/.*|\\1|p')\n[ -n \"$owner\" ] || owner=noowner\nprintf 'username=x-access-token\\npassword=tok-%s\\n' \"$owner\"\n",
    )
    .expect("write fake gh-app-token");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod helper");
    dir
}

fn token_config(helper_dir: &Path, owner: &str) -> PathBuf {
    let host = concat!("github", ".com");
    let gitconfig = helper_dir.join("gitconfig");
    fs::write(
        &gitconfig,
        format!("[credential \"https://{host}/\"]\n\thelper = !gh-app-token {owner}\n"),
    )
    .expect("write gitconfig");
    gitconfig
}

fn helper_path(helper_dir: &Path) -> String {
    format!(
        "{}:{}",
        helper_dir.display(),
        std::env::var("PATH").expect("PATH")
    )
}

/// knives as the shim's inner pass: PATH is inherited and may well begin with the
/// real shim, so the depth marker the shim sets on every re-entry keeps these
/// scenarios on the pass that mints and runs gh. A direct-invocation scenario
/// removes it.
fn knives_cmd(scratch: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_knives"));
    knives_env(&mut command, scratch);
    command
}

/// The `knives_cmd` environment on a command that reaches knives some other way.
fn knives_env(command: &mut Command, scratch: &Path) {
    command
        .env("GIT_CONFIG_GLOBAL", scratch.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("KNIVES_CONFIG_HOME", scratch)
        .env("HOME", scratch)
        .env("KNIVES_GH_SHIM_DEPTH", "1")
        .env_remove("GH_TOKEN");
}

fn git_config(work: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["config"])
        .args(args)
        .current_dir(work)
        .status()
        .expect("run git config");
    assert!(status.success(), "git config {args:?}");
}

#[test]
fn pr_view_injects_current_bookmark_and_wrapper_branch() {
    // Given: a jj repo whose working copy is the bookmarked feature change.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["edit", "feat/alpha"]);
    let (dir, log) = fake_gh();

    // When: gh pr view has no positional target.
    let output = knives_cmd(dir.path())
        .args(["gh", "--", "pr", "view", "--json", "title"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: knives injects the bookmark and compensates for jj's detached HEAD.
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(
        &lines[..5],
        &["pr", "view", "feat/alpha", "--json", "title"]
    );
    assert!(recorded.contains("BRANCH=feat/alpha"), "{recorded}");
}

#[test]
fn pr_view_injects_a_bookmark_that_is_ahead_of_its_remote() {
    // Given: the working copy is a bookmarked change amended since its push, which jj's
    // own rendering marks `feat/alpha*`.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.push_branch("feat/alpha");
    lab.jj_work(["edit", "feat/alpha"]);
    fs::write(lab.work.join("alpha.txt"), "alpha, amended\n").expect("amend the branch");
    assert_eq!(
        lab.jj_work_output(["log", "-r", "@", "--no-graph", "-T", "bookmarks"]),
        "feat/alpha*"
    );
    let (dir, log) = fake_gh();

    // When: gh pr view has no positional target.
    let output = knives_cmd(dir.path())
        .args(["gh", "--", "pr", "view", "--json", "title"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: the bookmark's name is injected, without the mark.
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(
        &lines[..5],
        &["pr", "view", "feat/alpha", "--json", "title"]
    );
}

#[test]
fn pr_view_injects_a_bookmark_whose_name_jj_quotes() {
    // Given: the working copy is a bookmarked change whose name, a branch git
    // takes, jj prints quoted, as a revset must spell it: `"feat/wip-"`.
    let lab = lab::Lab::new();
    lab.branch("\"feat/wip-\"", "wip.txt", "wip\n");
    lab.jj_work(["edit", "\"feat/wip-\""]);
    assert_eq!(
        lab.jj_work_output([
            "log",
            "-r",
            "@",
            "--no-graph",
            "-T",
            "local_bookmarks.map(|bookmark| bookmark.name())",
        ]),
        "\"feat/wip-\""
    );
    let (dir, log) = fake_gh();

    // When: gh pr view has no positional target.
    let output = knives_cmd(dir.path())
        .args(["gh", "--", "pr", "view", "--json", "title"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: the bookmark's name itself is injected, without jj's quotes.
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(&lines[..5], &["pr", "view", "feat/wip-", "--json", "title"]);
}

#[test]
fn spawn_failure_cleans_up_the_git_wrapper_tempdir() {
    // Given: a bookmarked jj repo and a TMPDIR-local nonexistent real gh.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["edit", "feat/alpha"]);
    let scratch = tempfile::tempdir().expect("scratch");
    let missing = scratch.path().join("missing-gh");

    // When: a PR subcommand creates the wrapper but cannot spawn real gh.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "pr", "view"])
        .current_dir(&lab.work)
        .env("TMPDIR", scratch.path())
        .env("KNIVES_REAL_GH", missing)
        .output()
        .expect("run knives gh");

    // Then: the shell-compatible failure is returned without leaving the wrapper behind.
    assert_eq!(output.status.code(), Some(127));
    assert!(
        !fs::read_dir(scratch.path())
            .expect("read TMPDIR")
            .any(|entry| {
                entry
                    .expect("TMPDIR entry")
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".tmp")
            }),
        "git wrapper tempfile remained in {}",
        scratch.path().display()
    );
}

#[test]
fn outside_jj_repo_arguments_pass_through_untouched() {
    // Given: a directory outside any jj repository and a fake gh.
    let scratch = tempfile::tempdir().expect("scratch");
    let (dir, log) = fake_gh();

    // When: knives invokes gh.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "pr", "list", "--json", "state"])
        .current_dir(scratch.path())
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: every gh argument is preserved.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert!(
        recorded.starts_with("pr\nlist\n--json\nstate\n"),
        "{recorded}"
    );
}

#[test]
fn no_target_repository_says_so_before_gh_runs() {
    // Given: a directory with no remote, no -R flag, and a fake gh that fails.
    let scratch = tempfile::tempdir().expect("scratch");
    let (dir, log) = fake_gh_exiting(3);

    // When: knives invokes gh on a call that names no repository.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "issue", "list", "--limit", "1"])
        .current_dir(scratch.path())
        .env_remove("GH_TOKEN")
        .env_remove("GH_REPO")
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: one stderr line names the cause and remedy, and gh's status is kept.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("knives gh: no target repository"),
        "{stderr}"
    );
    assert!(stderr.contains("pass -R <owner>/<repo>"), "{stderr}");
    assert_eq!(output.status.code(), Some(3));
}

#[test]
fn no_target_advice_names_r_only_for_commands_that_take_it() {
    // Given: a directory with no remote, and commands with and without -R.
    let scratch = tempfile::tempdir().expect("scratch");
    let (dir, log) = fake_gh();
    let takes = "pass -R <owner>/<repo>";
    let account = "an App token cannot run it, and agent sessions have no ambient login";
    let named = "name the repository as <owner>/<repo>";
    let cases: [(&[&str], &str, bool); 25] = [
        (&["api", "user"], "gh api repos/<owner>/<repo>", false),
        (&["repo", "view"], named, false),
        (&["repo", "view", "--json", "name"], named, false),
        (&["repo", "clone", "x"], named, false),
        (&["repo", "fork"], named, false),
        (&["repo", "edit"], named, false),
        (&["repo", "delete"], named, false),
        (&["repo", "archive"], named, false),
        (&["repo", "unarchive"], named, false),
        (&["repo", "sync"], named, false),
        (&["repo", "set-default"], named, false),
        (
            &["repo", "list"],
            "GH_REPO=<owner>/<repo> gh repo list <owner>",
            false,
        ),
        (
            &["repo", "list"],
            "orgs/<org>/repos?per_page=100' --paginate",
            false,
        ),
        (
            &["extension", "install", "acme/gh-x"],
            "set GH_REPO=<owner>/<repo>",
            false,
        ),
        (&["gist", "list"], account, false),
        (&["ssh-key", "list"], account, false),
        (&["discussion", "list"], takes, true),
        (&["search", "issues", "x"], takes, true),
        (&["codespace", "list"], takes, true),
        (&["repo", "read-file", "x"], takes, true),
        (&["repo", "rename", "y"], takes, true),
        (&["repo", "rename", "acme/y"], takes, true),
        (&["repo", "autolink", "list"], takes, true),
        (&["repo", "deploy-key", "list"], takes, true),
        (&["workflow", "list"], takes, true),
    ];
    for (arguments, advice, takes_r) in cases {
        // When: knives invokes gh on a call that names no repository.
        let output = knives_cmd(scratch.path())
            .arg("gh")
            .arg("--")
            .args(arguments)
            .current_dir(scratch.path())
            .env_remove("GH_TOKEN")
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .output()
            .expect("run knives gh");

        // Then: the advice names a spelling that command accepts.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(advice), "{arguments:?}: {stderr}");
        assert_eq!(
            stderr.contains("pass -R"),
            takes_r,
            "{arguments:?}: {stderr}"
        );
        if advice == account || advice == named {
            assert!(!stderr.contains("GH_REPO"), "{arguments:?}: {stderr}");
        }
    }
}

#[test]
fn local_commands_print_no_target_line() {
    // Given: a directory with no remote, and commands that never call the API.
    let scratch = tempfile::tempdir().expect("scratch");
    let (dir, log) = fake_gh();
    let cases: [&[&str]; 4] = [
        &["alias", "list"],
        &["--version"],
        &["skill", "list"],
        &["attestation", "trusted-root"],
    ];
    for arguments in cases {
        // When: knives invokes gh on one.
        let output = knives_cmd(scratch.path())
            .arg("gh")
            .arg("--")
            .args(arguments)
            .current_dir(scratch.path())
            .env_remove("GH_TOKEN")
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .output()
            .expect("run knives gh");

        // Then: no no-target line is printed.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("no target repository"),
            "{arguments:?}: {stderr}"
        );
    }
}

#[test]
fn a_resolved_owner_prints_no_target_hint() {
    // Given: a call naming its repository with -R.
    let scratch = tempfile::tempdir().expect("scratch");
    let (dir, log) = fake_gh();

    // When: knives invokes gh.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "pr", "view", "1", "-R", "acme/widgets"])
        .current_dir(scratch.path())
        .env_remove("GH_TOKEN")
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: no no-target line is printed.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("no target repository"), "{stderr}");
}

#[test]
fn a_git_failure_inside_a_checkout_is_reported_not_fallen_through() {
    // Given: a worktree whose admin registration was pruned away — the cwd is a
    // checkout, and every git read in it fails fatally.
    let scratch = tempfile::tempdir().expect("scratch");
    let main = scratch.path().join("main");
    fs::create_dir(&main).expect("mkdir main");
    let git = |dir: &Path, args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&main, &["init", "-q"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(&main, &["worktree", "add", "-q", "../wt", "-b", "b1"]);
    fs::remove_dir_all(main.join(".git/worktrees/wt")).expect("prune the registration");
    let worktree = scratch.path().join("wt");
    let (dir, log) = fake_gh();

    // When: knives gh runs a routed command from that worktree.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "pr", "list"])
        .current_dir(&worktree)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: git's own error reaches stderr, knives exits non-zero, and gh never
    // runs on its own auth (a fall-through here read as a gh login problem).
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("knives gh: reading remotes of"),
        "{stderr}"
    );
    // git words this failure two ways: git 2.43 says "not a git repository",
    // and the GitHub runners' git (2026-10-27) says "gitfile does not point to
    // a valid repository".
    assert!(
        stderr.contains("not a git repository")
            || stderr.contains("gitfile does not point to a valid repository"),
        "{stderr}"
    );
    assert!(
        !log.exists(),
        "gh must not run on its own auth when git fails in a checkout"
    );
}

/// The variable, set and not empty, that makes a knives process an agent
/// session's (`call_log::AGENT_MARKERS`), with a session id as its value.
const AGENT_SESSION: (&str, &str) = ("OMP_SESSION_ID", "01234567-89ab-cdef-0123-456789abcdef");

/// What an agent session reads when knives refuses a call no App token routes.
const NO_BROKER_KEY: &str = "do not request a broker key";

/// `knives gh -- <arguments>` as an agent session's call from `cwd`, with the
/// routing helper that mints `tok-<owner>` and `env` added: its output, and the
/// fake gh's log when gh ran.
fn agent_gh(
    cwd: &Path,
    arguments: &[&str],
    env: &[(&str, &str)],
) -> (std::process::Output, Option<String>) {
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let (dir, log) = fake_gh();
    let mut command = knives_cmd(helper_dir.path());
    command
        .args(["gh", "--"])
        .args(arguments)
        .current_dir(cwd)
        .env_remove("GH_REPO")
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .env("KNIVES_GH_CALL_LOG_DIR", helper_dir.path().join("calls"))
        .env(AGENT_SESSION.0, AGENT_SESSION.1);
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().expect("run knives gh");
    (output, fs::read_to_string(&log).ok())
}

#[test]
fn an_agent_call_no_app_token_routes_is_refused_before_gh_runs() {
    // Given: an agent session in a directory with no remote, where gh's own
    // login is the agent config's placeholder, which GitHub answers with
    // HTTP 401 Bad credentials.
    let scratch = tempfile::tempdir().expect("scratch");
    let cases: [(&[&str], &str); 6] = [
        (&["pr", "view", "27205"], "pass -R <owner>/<repo>"),
        (&["run", "view", "53011317738"], "pass -R <owner>/<repo>"),
        (
            &["api", "graphql", "-f", "query={viewer{login}}"],
            "gh api takes no -R",
        ),
        (
            &["api", "search/issues", "-f", "q=is:pr"],
            "gh api takes no -R",
        ),
        (&["repo", "list", "acme"], "gh repo takes no -R here"),
        (&["api", "repos/a:b/x"], "no GitHub login"),
    ];
    for (arguments, advice) in cases {
        // When: the agent runs a call that names no owner an App token can route.
        let (output, ran) = agent_gh(scratch.path(), arguments, &[]);

        // Then: gh never runs, knives exits 1, and stderr says how to name the
        // target and that no other credential is the fix.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(ran, None, "{arguments:?}: gh ran; stderr: {stderr}");
        assert_eq!(output.status.code(), Some(1), "{arguments:?}: {stderr}");
        assert!(stderr.contains(advice), "{arguments:?}: {stderr}");
        assert!(stderr.contains(NO_BROKER_KEY), "{arguments:?}: {stderr}");
        assert!(
            !stderr.contains("Setting GH_TOKEN"),
            "{arguments:?}: {stderr}"
        );
    }
}

#[test]
fn an_agent_call_that_never_reaches_github_still_runs_gh() {
    // Given: an agent session in a directory with no remote.
    let scratch = tempfile::tempdir().expect("scratch");
    let cases: &[&[&str]] = &[
        &["alias", "list"],
        &["config", "get", "git_protocol"],
        &["--version"],
        &["version"],
        &["pr", "view", "--help"],
        &["api", "-h"],
        &["help", "environment"],
        &["environment"],
        &["reference"],
        &["formatting"],
        &["exit-codes"],
        &["actions"],
        &["accessibility"],
        &["mintty"],
        &["telemetry"],
        &["extension", "list"],
        &["pr"],
        &["skills", "list"],
        &["skill", "list"],
        &["__complete", "pr", "v"],
        &["repo", "set-default", "--view"],
        &["repo", "set-default", "--unset"],
    ];
    // With or without the variable the agent gh shim exports: a call that
    // reaches no API needs no token.
    for env in [&[][..], &[("KNIVES_GH_REQUIRE_TOKEN", "1")][..]] {
        for arguments in cases {
            // When: it runs a gh command that sends nothing to GitHub.
            let (output, ran) = agent_gh(scratch.path(), arguments, env);

            // Then: gh runs, with no token, and knives refuses nothing.
            let stderr = String::from_utf8_lossy(&output.stderr);
            let ran =
                ran.unwrap_or_else(|| panic!("{arguments:?} {env:?}: gh did not run; {stderr}"));
            assert!(
                ran.contains("GH_TOKEN=unset"),
                "{arguments:?} {env:?}: {ran}"
            );
            assert!(
                !stderr.contains(NO_BROKER_KEY),
                "{arguments:?} {env:?}: {stderr}"
            );
        }
    }
}

#[test]
fn an_agent_call_with_a_credential_of_its_own_runs_gh_on_it() {
    // Given: an agent session in a directory with no remote, whose caller set
    // GITHUB_TOKEN, which gh reads before its config.
    let scratch = tempfile::tempdir().expect("scratch");

    // When: it runs a call no App token routes.
    let (output, ran) = agent_gh(
        scratch.path(),
        &["api", "user"],
        &[("GITHUB_TOKEN", "caller-token")],
    );

    // Then: gh runs on the caller's credential, and knives refuses nothing.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(ran.is_some(), "gh did not run: {stderr}");
    assert!(!stderr.contains(NO_BROKER_KEY), "{stderr}");
}

#[test]
fn a_clone_whose_origin_is_a_local_path_routes_by_its_github_remote() {
    // Given: an agent's clone of a local repository (`git clone /work/repo`),
    // whose other remote is acme/widgets on GitHub: gh skips the local path
    // and acts on acme/widgets.
    let scratch = tempfile::tempdir().expect("scratch");
    let host = concat!("github", ".com");
    let source = scratch.path().join("source");
    let clone = scratch.path().join("clone");
    let forge = format!("https://{host}/acme/widgets.git");
    lab::git_repository(
        &clone,
        &[
            ("origin", source.to_str().expect("utf-8 path")),
            ("forge", &forge),
        ],
    );

    // When: the agent runs a call that names no repository.
    let (output, ran) = agent_gh(&clone, &["pr", "view", "1"], &[]);

    // Then: gh runs with acme's App token.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let ran = ran.unwrap_or_else(|| panic!("gh did not run: {stderr}"));
    assert!(ran.contains("GH_TOKEN=tok-acme"), "{ran}\n{stderr}");
}

#[test]
fn an_agent_call_in_a_clone_with_only_a_local_remote_is_refused() {
    // Given: an agent's clone of a local repository, with no GitHub remote.
    let scratch = tempfile::tempdir().expect("scratch");
    let source = scratch.path().join("source");
    let clone = scratch.path().join("clone");
    lab::git_repository(&clone, &[("origin", source.to_str().expect("utf-8 path"))]);

    // When: the agent runs a call that names no repository.
    let (output, ran) = agent_gh(&clone, &["run", "view", "9"], &[]);

    // Then: gh never runs, and stderr says no GitHub remote names the target.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(ran, None, "gh ran; stderr: {stderr}");
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("no GitHub remote in"), "{stderr}");
    assert!(stderr.contains(NO_BROKER_KEY), "{stderr}");
}

#[test]
fn an_agent_call_whose_target_no_helper_answers_is_refused() {
    // Given: an agent session whose git has no credential helper for GitHub,
    // so no App token can be minted for the repository it names.
    let scratch = tempfile::tempdir().expect("scratch");
    let no_helper = scratch.path().join("empty-gitconfig");
    fs::write(&no_helper, "").expect("write empty gitconfig");
    let gitconfig = no_helper.to_str().expect("utf-8 path");

    // When: it runs a call that names acme/widgets on GitHub.
    let (output, ran) = agent_gh(
        scratch.path(),
        &["pr", "view", "1", "-R", "acme/widgets"],
        &[("GIT_CONFIG_GLOBAL", gitconfig)],
    );

    // Then: gh never runs, and stderr names the target no token routes.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(ran, None, "gh ran; stderr: {stderr}");
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("no App token for"), "{stderr}");
    assert!(stderr.contains("acme/widgets"), "{stderr}");
    assert!(stderr.contains(NO_BROKER_KEY), "{stderr}");
}

#[test]
fn an_agent_call_to_an_enterprise_host_with_no_token_is_refused() {
    // Given: an agent session, whose gh config holds no login for an
    // enterprise host, and no helper that mints for one.
    let scratch = tempfile::tempdir().expect("scratch");
    let no_helper = scratch.path().join("empty-gitconfig");
    fs::write(&no_helper, "").expect("write empty gitconfig");
    let gitconfig = no_helper.to_str().expect("utf-8 path");

    // When: it runs a call that names a repository on an enterprise host.
    let (output, ran) = agent_gh(
        scratch.path(),
        &["pr", "view", "1", "-R", "ghe.example.test/acme/widgets"],
        &[("GIT_CONFIG_GLOBAL", gitconfig)],
    );

    // Then: gh never runs, since it could only fail.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(ran, None, "gh ran; stderr: {stderr}");
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(NO_BROKER_KEY), "{stderr}");
}

#[test]
fn the_unrouted_refusal_shows_no_secret_from_the_target_url() {
    // Given: an agent session with no credential helper, and -R URLs that
    // carry a user and password, a query, a query or fragment before the
    // first slash of the path, or a password with a raw slash after it.
    let scratch = tempfile::tempdir().expect("scratch");
    let no_helper = scratch.path().join("empty-gitconfig");
    fs::write(&no_helper, "").expect("write empty gitconfig");
    let gitconfig = no_helper.to_str().expect("utf-8 path");
    let host = concat!("github", ".com");
    let cases = [
        (
            format!("https://reviewer:fixture-secret@{host}/acme/widgets?q=fixture-secret"),
            true,
        ),
        (
            format!("https://{host}?q=fixture-secret/acme/widgets"),
            false,
        ),
        (format!("https://{host}#fixture-secret/acme/widgets"), false),
        (
            format!("https://reviewer:fixture-secret/acme/widgets?rest=@{host}/acme/widgets"),
            false,
        ),
    ];
    for (target, names_repository) in cases {
        // When: it runs a call for that target.
        let (output, ran) = agent_gh(
            scratch.path(),
            &["pr", "view", "1", "-R", &target],
            &[("GIT_CONFIG_GLOBAL", gitconfig)],
        );

        // Then: gh never runs, and the refusal shows no secret; a well-formed
        // URL's host and repository are shown.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(ran, None, "{target}: gh ran; stderr: {stderr}");
        assert!(!stderr.contains("fixture-secret"), "{target}: {stderr}");
        assert!(!stderr.contains("reviewer"), "{target}: {stderr}");
        if names_repository {
            assert!(stderr.contains("acme/widgets"), "{target}: {stderr}");
        }
    }
}

#[test]
fn an_agent_call_with_an_empty_gh_token_is_routed_as_if_it_had_none() {
    // Given: an agent session whose caller set GH_TOKEN to the empty string,
    // which gh reads as unset, so gh alone would send its config's placeholder.
    let scratch = tempfile::tempdir().expect("scratch");

    // When: it runs a call for acme/widgets, and a call that names no owner.
    let (named, named_ran) = agent_gh(
        scratch.path(),
        &["api", "repos/acme/widgets"],
        &[("GH_TOKEN", "")],
    );
    let (ownerless, ownerless_ran) =
        agent_gh(scratch.path(), &["pr", "view", "1"], &[("GH_TOKEN", "")]);

    // Then: the first runs on acme's App token; the second is refused with
    // its remedy before gh runs.
    let stderr = String::from_utf8_lossy(&named.stderr);
    let ran = named_ran.unwrap_or_else(|| panic!("gh did not run: {stderr}"));
    assert!(ran.contains("GH_TOKEN=tok-acme"), "{ran}\n{stderr}");
    let stderr = String::from_utf8_lossy(&ownerless.stderr);
    assert_eq!(ownerless_ran, None, "gh ran; stderr: {stderr}");
    assert_eq!(ownerless.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("pass -R <owner>/<repo>"), "{stderr}");
    assert!(stderr.contains(NO_BROKER_KEY), "{stderr}");
}

#[test]
fn an_empty_gh_token_beside_a_callers_credential_leaves_that_credential() {
    // Given: an agent session whose caller set GH_TOKEN empty and GITHUB_TOKEN,
    // which gh then reads.
    let scratch = tempfile::tempdir().expect("scratch");

    // When: it runs a call for acme/widgets.
    let (output, ran) = agent_gh(
        scratch.path(),
        &["api", "repos/acme/widgets"],
        &[("GH_TOKEN", ""), ("GITHUB_TOKEN", "caller-token")],
    );

    // Then: gh runs with no token knives minted, so GITHUB_TOKEN is used.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let ran = ran.unwrap_or_else(|| panic!("gh did not run: {stderr}"));
    assert!(!ran.contains("tok-acme"), "{ran}\n{stderr}");
}

#[test]
fn an_agent_call_with_a_credential_and_no_target_is_not_told_to_set_gh_token() {
    // Given: an agent session in a directory with no remote, whose caller set
    // GITHUB_TOKEN.
    let scratch = tempfile::tempdir().expect("scratch");

    // When: it runs a call that names no repository.
    let (output, ran) = agent_gh(
        scratch.path(),
        &["pr", "view", "1"],
        &[("GITHUB_TOKEN", "caller-token")],
    );

    // Then: gh runs, and the no-target line does not invite a GH_TOKEN.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(ran.is_some(), "gh did not run: {stderr}");
    assert!(stderr.contains("no target repository"), "{stderr}");
    assert!(!stderr.contains("Setting GH_TOKEN"), "{stderr}");
}

#[test]
fn bare_gh_separator_passes_zero_args_through() {
    // Given: a fake gh outside any jj repository.
    let scratch = tempfile::tempdir().expect("scratch");
    let (dir, log) = fake_gh();

    // When: knives receives the required separator with no following arguments.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--"])
        .current_dir(scratch.path())
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run bare knives gh");

    // Then: gh receives an empty argument list.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert_eq!(recorded.lines().next(), Some(""), "{recorded}");
}

#[test]
fn gh_help_after_separator_passes_through_to_gh() {
    // Given: a fake gh outside any jj repository.
    let scratch = tempfile::tempdir().expect("scratch");
    let (dir, log) = fake_gh();

    // When: --help follows the gh argument separator.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "--help"])
        .current_dir(scratch.path())
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh help");

    // Then: clap does not consume gh's own help flag.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert!(recorded.starts_with("--help\n"), "{recorded}");
}

#[test]
fn valueless_resolved_marker_stops_remote_token_routing() {
    // Given: a hand-edited empty marker and a fallback remote with a routed token.
    let lab = lab::Lab::new();
    let host = concat!("github", ".com");
    git_config(
        &lab.work,
        &[
            "remote.upstream.url",
            &format!("https://{host}/fallback/repository.git"),
        ],
    );
    let config = lab.work.join(".git").join("config");
    let existing = fs::read_to_string(&config).expect("read git config");
    fs::write(
        &config,
        format!("{existing}\n[remote \"marker\"]\n\tgh-resolved\n"),
    )
    .expect("write valueless marker");
    let (dir, log) = fake_gh();
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");

    // When: gh resolves its target without an explicit API or repository signal.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "api", "rate_limit"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run knives gh");

    // Then: the marker is terminal and an empty target does not mint a fallback token.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert!(recorded.contains("GH_TOKEN=unset"), "{recorded}");
}

#[test]
fn gh_search_owner_and_repo_flags_route_the_token_and_print_no_hint() {
    // Given: a scratch directory with no remote and a helper that mints per owner.
    let scratch = tempfile::tempdir().expect("scratch");
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    for (flags, token) in [
        (["--owner", "acme"], "GH_TOKEN=tok-acme"),
        (["--owner=acme", "--limit=1"], "GH_TOKEN=tok-acme"),
        (["--repo", "acme/widgets"], "GH_TOKEN=tok-acme"),
    ] {
        let (dir, log) = fake_gh();

        // When: knives invokes gh search naming its target by flag.
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--", "search", "issues"])
            .args(flags)
            .arg("grader")
            .current_dir(scratch.path())
            .env_remove("GH_TOKEN")
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: the owner's token is used and no no-target line is printed.
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(recorded.contains(token), "{flags:?}: {recorded}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("no target repository"), "{stderr}");
    }
}

/// `gh repo` calls whose repository positional is acme/widgets, in each spelling
/// gh 2.98 reads as that repository.
fn acme_widgets_positional_calls() -> Vec<Vec<String>> {
    let host = concat!("github", ".com");
    let url = format!("https://{host}/acme/widgets");
    let scp = format!("git@{host}:acme/widgets.git");
    let host_spec = format!("{host}/acme/widgets");
    let bare_scp = format!("{host}:acme/widgets");
    let user_scp = format!("alice@{host}:acme/widgets");
    let calls: [&[&str]; 23] = [
        &["repo", "view", "acme/widgets", "--json", "name"],
        &["repo", "view", "--json", "name", "acme/widgets"],
        &["repo", "view", "-b", "main", &url],
        &["repo", "view", "-wb", "main", "acme/widgets"],
        &["repo", "view", "-bmain", "acme/widgets"],
        &["repo", "view", "--", "acme/widgets"],
        &["repo", "clone", "acme/widgets"],
        &["repo", "clone", &scp],
        &["repo", "clone", &bare_scp],
        &["repo", "clone", &user_scp],
        &[
            "repo",
            "clone",
            "-u",
            "up",
            &host_spec,
            "dir",
            "--",
            "--depth=1",
        ],
        &["repo", "clone", "--", "acme/widgets", "dir"],
        &["repo", "fork", "--fork-name", "gadgets", "acme/widgets"],
        &["repo", "edit", "-h", "https://x.example", "acme/widgets"],
        // gh rejects -R here, so these are -d's value, not a target.
        &["repo", "edit", "acme/widgets", "-d", "--repo=rival/y"],
        &[
            "repo",
            "edit",
            "--description",
            "-R=rival/y",
            "acme/widgets",
        ],
        &["repo", "delete", "--yes", "acme/widgets"],
        &["repo", "archive", "-y", "acme/widgets"],
        &["repo", "unarchive", "-y", "acme/widgets"],
        &["repo", "sync", "-s", "other/source", "acme/widgets"],
        &["repo", "set-default", "acme/widgets"],
        &["repo", "garden", "acme/widgets"],
        &["repo", "credits", "-s", "acme/widgets"],
    ];
    calls
        .iter()
        .map(|call| call.iter().map(|word| (*word).to_owned()).collect())
        .collect()
}

#[test]
fn a_repository_positional_routes_gh_repo_outside_a_checkout() {
    // Given: a scratch directory with no remote and a helper that mints per owner.
    let scratch = tempfile::tempdir().expect("scratch");
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    for arguments in acme_widgets_positional_calls() {
        let (dir, log) = fake_gh();

        // When: knives invokes a gh repo subcommand that names its repository.
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(&arguments)
            .current_dir(scratch.path())
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: the named owner's token is used, gh sees the arguments unchanged,
        // and no no-target line is printed.
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            recorded.contains("GH_TOKEN=tok-acme"),
            "{arguments:?}: {recorded}"
        );
        assert!(
            recorded.starts_with(&format!("{}\n", arguments.join("\n"))),
            "{arguments:?}: {recorded}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("no target repository"),
            "{arguments:?}: {stderr}"
        );
    }
}

#[test]
fn a_repository_positional_beats_gh_repo_and_the_checkout_remote() {
    // Given: a checkout whose origin is another owner's, GH_REPO naming a third, and
    // a helper that mints per owner.
    let lab = lab::Lab::new();
    let host = concat!("github", ".com");
    git_config(
        &lab.work,
        &["remote.origin.url", &format!("https://{host}/other/thing")],
    );
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    for arguments in acme_widgets_positional_calls() {
        let (dir, log) = fake_gh();

        // When: the call names acme/widgets, the repository gh itself acts on.
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(&arguments)
            .current_dir(&lab.work)
            .env("GH_REPO", "elsewhere/thing")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: the token is acme's.
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            recorded.contains("GH_TOKEN=tok-acme"),
            "{arguments:?}: {recorded}"
        );
    }
}

#[test]
fn a_target_whose_owner_is_no_login_runs_gh_on_its_own_auth() {
    // Given: a checkout whose origin is acme's, GH_REPO naming acme too, and a
    // helper that mints per owner.
    let lab = lab::Lab::new();
    let host = concat!("github", ".com");
    git_config(
        &lab.work,
        &["remote.origin.url", &format!("https://{host}/acme/widgets")],
    );
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    let bare_scp = format!("{host}:acme/widgets");
    let selector = format!("https://{host}/a:b/x/pull/1");
    let calls: [&[&str]; 4] = [
        &["api", "repos/a:b/x"],
        &["pr", "list", "-R", "a:b/x"],
        &["pr", "list", "-R", &bare_scp],
        &["pr", "view", &selector],
    ];
    for arguments in calls {
        let (dir, log) = fake_gh();

        // When: the call names a target gh reads with an owner that is no login
        // (`a:b`, `<host>:acme`).
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(arguments)
            .current_dir(&lab.work)
            .env_remove("GH_TOKEN")
            .env("GH_REPO", "acme/widgets")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: gh runs with no token, neither `b`'s nor GH_REPO's nor the
        // checkout's, and stderr says why.
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            recorded.contains("GH_TOKEN=unset"),
            "{arguments:?}: {recorded}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("no GitHub login"),
            "{arguments:?}: {stderr}"
        );
    }
}

/// `gh pr`, `gh issue` and `gh agent-task view` calls whose selector is a URL
/// of acme/widgets, which gh 2.98 acts on whatever `-R` or the checkout say.
fn acme_widgets_selector_url_calls() -> Vec<Vec<String>> {
    let host = concat!("github", ".com");
    let pull = format!("https://{host}/acme/widgets/pull/2112");
    let files = format!("https://www.{host}/acme/widgets/pull/2112/files");
    let issue = format!("https://{host}/acme/widgets/issues/9");
    let calls: [&[&str]; 12] = [
        &["pr", "view", &pull, "--json", "state"],
        &["-R", "rival/y", "pr", "view", &pull],
        &["pr", "view", "--json", "state", &pull],
        &["pr", "checks", &pull, "--watch"],
        &["pr", "diff", &files],
        &["pr", "comment", &pull, "--body", "hi"],
        &["pr", "merge", "--squash", &pull],
        &["pr", "view", "--", &pull],
        &["issue", "view", &issue],
        &["issue", "comment", &pull, "-b", "hi"],
        &["issue", "close", &issue],
        &["agent-task", "view", &pull],
    ];
    calls
        .iter()
        .map(|call| call.iter().map(|word| (*word).to_owned()).collect())
        .collect()
}

#[test]
fn a_selector_url_routes_gh_pr_and_issue_outside_a_checkout() {
    // Given: a scratch directory with no remote and a helper that mints per owner.
    let scratch = tempfile::tempdir().expect("scratch");
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    for arguments in acme_widgets_selector_url_calls() {
        let (dir, log) = fake_gh();

        // When: knives invokes a gh call whose selector is a URL.
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(&arguments)
            .current_dir(scratch.path())
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: the URL owner's token is used, gh sees the arguments unchanged,
        // and no no-target line is printed.
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            recorded.contains("GH_TOKEN=tok-acme"),
            "{arguments:?}: {recorded}"
        );
        assert!(
            recorded.starts_with(&format!("{}\n", arguments.join("\n"))),
            "{arguments:?}: {recorded}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("no target repository"),
            "{arguments:?}: {stderr}"
        );
    }
}

#[test]
fn a_selector_url_beats_the_repo_flag_gh_repo_and_the_checkout_remote() {
    // Given: a checkout whose origin is another owner's, GH_REPO naming a third,
    // and a helper that mints per owner.
    let lab = lab::Lab::new();
    let host = concat!("github", ".com");
    git_config(
        &lab.work,
        &["remote.origin.url", &format!("https://{host}/other/thing")],
    );
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    for mut arguments in acme_widgets_selector_url_calls() {
        arguments.extend(["-R".to_owned(), "rival/y".to_owned()]);
        let (dir, log) = fake_gh();

        // When: the call also passes -R for a rival, as gh ignores for a URL.
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(&arguments)
            .current_dir(&lab.work)
            .env("GH_REPO", "elsewhere/thing")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: the token is acme's, the repository gh acts on.
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            recorded.contains("GH_TOKEN=tok-acme"),
            "{arguments:?}: {recorded}"
        );
    }
}

#[test]
fn gh_s_built_in_co_alias_is_read_as_pr_checkout() {
    // Given: gh 2.98 writes the alias `co: pr checkout` into a fresh config
    // (`internal/config/config.go`), a git checkout whose origin is
    // another owner's, and a helper that mints per owner.
    let scratch = tempfile::tempdir().expect("scratch");
    let work = scratch.path().join("work");
    let host = concat!("github", ".com");
    lab::git_repository(
        &work,
        &[("origin", &format!("https://{host}/checkout/repo.git"))],
    );
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    let run = |url: &str| {
        let (dir, log) = fake_gh();
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--", "co", url])
            .current_dir(&work)
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");
        (output, fs::read_to_string(&log).ok())
    };

    // When: `gh co` names a pull request of another owner by its URL.
    let url = format!("https://{host}/other/widgets/pull/1");
    let (output, recorded) = run(&url);

    // Then: the token is that owner's, as for `gh pr checkout <url>`, and
    // gh gets the caller's own words.
    assert!(output.status.success(), "{output:?}");
    let recorded = recorded.expect("fake gh ran");
    assert!(
        recorded.contains("GH_TOKEN=tok-other"),
        "{recorded}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(recorded.starts_with(&format!("co\n{url}\n")), "{recorded}");

    // When/Then: a pull request URL of github.localhost, which gh reaches
    // over plain http, is refused, as for `gh pr checkout <url>`.
    let (output, recorded) = run("https://github.localhost/acme/widgets/pull/1");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(recorded, None, "gh ran");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("plain http"), "{stderr}");
}

#[test]
fn a_url_that_is_not_a_selector_does_not_route() {
    // Given: a scratch directory with no remote and a helper that mints per owner.
    let scratch = tempfile::tempdir().expect("scratch");
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    let host = concat!("github", ".com");
    let pull = format!("https://{host}/acme/widgets/pull/2112");
    let run = format!("https://{host}/acme/widgets/actions/runs/9");
    let other_host = "https://forge.example/acme/widgets/pull/2112".to_owned();
    for arguments in [
        &["pr", "comment", "5", "--body", &pull][..],
        &["pr", "view", &other_host],
        &["issue", "list", "--search", &pull],
        &["run", "view", &run],
        &["search", "prs", &pull],
    ] {
        let (dir, log) = fake_gh();

        // When: the URL is a flag value, another host's, or where gh reads no URL.
        knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(arguments)
            .current_dir(scratch.path())
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: no token is minted for the URL's owner.
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            !recorded.contains("GH_TOKEN=tok-acme"),
            "{arguments:?}: {recorded}"
        );
    }
}

/// `gh api` calls that give acme's endpoint as a full https URL of GitHub's
/// API host as gh 2.98 sends it `GH_TOKEN`: as written, in any case, with no
/// port or trailing dot.
fn acme_full_api_url_calls() -> Vec<Vec<String>> {
    let host = concat!("github", ".com");
    let pulls = format!("https://api.{host}/repos/acme/widgets/pulls?state=open");
    let plain = format!("https://API.{}/orgs/acme/repos", host.to_ascii_uppercase());
    let upload = format!("https://uploads.{host}/repos/acme/widgets/releases/1/assets?name=a.txt");
    let user = format!("https://api.{host}/users/acme");
    let calls: [&[&str]; 5] = [
        &["api", &pulls],
        &["api", "-X", "GET", &pulls, "--jq", ".[].number"],
        &["api", &plain, "--paginate"],
        &["api", "--method", "POST", &upload, "--input", "a.txt"],
        &["api", "--", &user],
    ];
    calls
        .iter()
        .map(|call| call.iter().map(|word| (*word).to_owned()).collect())
        .collect()
}

#[test]
fn a_full_api_url_routes_gh_api_outside_a_checkout() {
    // Given: a scratch directory with no remote and a helper that mints per owner.
    let scratch = tempfile::tempdir().expect("scratch");
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    for arguments in acme_full_api_url_calls() {
        let (dir, log) = fake_gh();

        // When: knives invokes a gh api call whose endpoint is a full URL.
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(&arguments)
            .current_dir(scratch.path())
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: the token is that of the owner the URL's path names, gh gets
        // the URL as it was given, and no no-target line is printed.
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            recorded.contains("GH_TOKEN=tok-acme"),
            "{arguments:?}: {recorded}"
        );
        let url = arguments
            .iter()
            .find(|word| word.contains("://"))
            .expect("a full URL");
        assert!(
            recorded.lines().any(|line| line == url),
            "{arguments:?}: {recorded}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("no target repository"),
            "{arguments:?}: {stderr}"
        );
    }
}

#[test]
fn a_full_api_url_beats_gh_repo_and_the_checkout_remote() {
    // Given: a checkout that gh resolves to another owner's repository,
    // GH_REPO naming a third, and a helper that mints per owner.
    let lab = lab::Lab::new();
    git_config(&lab.work, &["remote.token-spec.gh-resolved", "other/thing"]);
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    for arguments in acme_full_api_url_calls() {
        for gh_repo in [None, Some("elsewhere/thing")] {
            let (dir, log) = fake_gh();

            // When: the call's URL names acme, the owner gh acts on.
            let mut command = knives_cmd(helper_dir.path());
            command
                .args(["gh", "--"])
                .args(&arguments)
                .current_dir(&lab.work)
                .env("KNIVES_REAL_GH", dir.path().join("gh"))
                .env("FAKE_GH_LOG", &log)
                .env("PATH", helper_path(helper_dir.path()))
                .env("GIT_CONFIG_GLOBAL", &gitconfig);
            match gh_repo {
                Some(spec) => command.env("GH_REPO", spec),
                None => command.env_remove("GH_REPO"),
            };
            let output = command.output().expect("run knives gh");

            // Then: the token is acme's, not the checkout's or GH_REPO's.
            assert!(output.status.success(), "{arguments:?}: {output:?}");
            let recorded = fs::read_to_string(&log).expect("fake gh ran");
            assert!(
                recorded.contains("GH_TOKEN=tok-acme"),
                "{arguments:?} GH_REPO={gh_repo:?}: {recorded}"
            );
        }
    }
}

#[test]
fn a_full_url_of_another_host_does_not_route_by_its_path() {
    // Given: a checkout that gh resolves to another owner's repository, and a
    // helper that mints per owner.
    let lab = lab::Lab::new();
    let host = concat!("github", ".com");
    git_config(&lab.work, &["remote.token-spec.gh-resolved", "other/thing"]);
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    // gh sends GH_TOKEN to the web host, its subdomains and `*.ghe.com`,
    // and reads it for another scheme's URL too, but knives mints an App
    // token for a full URL of GitHub's API hosts alone. Another host and a
    // URL with a user get no GH_TOKEN at all.
    let caller_reads_gh_token = [
        format!("https://{host}/repos/acme/widgets"),
        format!("ftp://api.{host}/repos/acme/widgets"),
        format!("https://sub.{host}/repos/acme/widgets"),
        format!("HTTPS://GIST.{}/repos/acme/widgets", host.to_uppercase()),
        "https://api.acme.ghe.com/repos/acme/widgets".to_owned(),
    ];
    let others = [
        format!("https://api.{host}.example/repos/acme/widgets"),
        "https://forge.example/api/v3/repos/acme/widgets".to_owned(),
    ];
    // A URL user is a credential of the caller's, which gh sends there.
    let with_user = format!("https://someone@api.{host}/repos/acme/widgets");
    let run = |url: &str, env: Vars<'_>| {
        let (dir, log) = fake_gh();
        let mut command = knives_cmd(helper_dir.path());
        command
            .args(["gh", "--", "api", url])
            .current_dir(&lab.work)
            .env_remove("GH_REPO")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("KNIVES_GH_REQUIRE_TOKEN")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig);
        for (name, value) in env {
            command.env(name, value);
        }
        let output = command.output().expect("run knives gh");
        (output, fs::read_to_string(&log).ok())
    };
    let required = ("KNIVES_GH_REQUIRE_TOKEN", "1");
    for url in caller_reads_gh_token.iter().chain(&others) {
        // When: `gh api` is given a full URL that is not one of GitHub's API host.
        let (output, recorded) = run(url, &[]);

        // Then: no token is minted, for the owner its path names or the
        // checkout's.
        assert!(output.status.success(), "{url}: {output:?}");
        let recorded = recorded.expect("fake gh ran");
        assert!(recorded.contains("GH_TOKEN=unset"), "{url}: {recorded}");

        // And: when the session requires a token, gh does not run.
        let (output, recorded) = run(url, &[required]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{url}: {stderr}");
        assert_eq!(recorded, None, "{url}: gh ran");
        assert!(
            stderr.contains("KNIVES_GH_REQUIRE_TOKEN"),
            "{url}: {stderr}"
        );
        // A host gh sends GH_TOKEN to is refused for the rule that holds.
        assert_eq!(
            stderr.contains("only when it is an https URL of api."),
            caller_reads_gh_token.contains(url),
            "{url}: {stderr}"
        );
    }
    let (output, recorded) = run(&with_user, &[]);
    assert!(output.status.success(), "{with_user}: {output:?}");
    let recorded = recorded.expect("fake gh ran");
    assert!(
        recorded.contains("GH_TOKEN=unset"),
        "{with_user}: {recorded}"
    );
    let (output, recorded) = run(&with_user, &[required]);
    assert!(output.status.success(), "{with_user}: {output:?}");
    let recorded = recorded.expect("fake gh ran");
    assert!(
        recorded.contains("GH_TOKEN=unset"),
        "{with_user}: {recorded}"
    );
    for url in &caller_reads_gh_token {
        // When: the caller passes a token of its own that gh sends there.
        let (output, recorded) = run(url, &[required, ("GH_TOKEN", "caller-token")]);

        // Then: gh runs with it.
        assert!(output.status.success(), "{url}: {output:?}");
        let recorded = recorded.expect("fake gh ran");
        assert!(
            recorded.contains("GH_TOKEN=caller-token"),
            "{url}: {recorded}"
        );
    }
}

#[test]
fn a_watching_call_asks_the_helper_for_a_fresh_tokens_hour() {
    // Given: a helper that answers with the lifetime knives asked it for.
    let scratch = tempfile::tempdir().expect("scratch");
    let helper_dir = tempfile::tempdir().expect("fake helper dir");
    let helper = helper_dir.path().join("gh-app-token");
    fs::write(
        &helper,
        "#!/bin/sh\ncat > /dev/null\nlifetime=\"$GH_APP_TOKEN_MIN_LIFETIME\"\n[ -n \"$lifetime\" ] || lifetime=unset\nprintf 'username=x-access-token\\npassword=life-%s\\n' \"$lifetime\"\n",
    )
    .expect("write lifetime-echoing gh-app-token");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod helper");
    let gitconfig = token_config(helper_dir.path(), "agent");
    for (arguments, lifetime) in [
        (
            &["run", "watch", "39834746929", "--exit-status"][..],
            "3600",
        ),
        (&["pr", "checks", "7", "--watch"], "3600"),
        (&["run", "view", "39834746929"], "1800"),
        (&["pr", "checks", "7"], "1800"),
    ] {
        let (dir, log) = fake_gh();

        // When: knives runs the call for a named repository.
        knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(arguments)
            .args(["-R", "acme/widgets"])
            .current_dir(scratch.path())
            .env_remove("GH_APP_TOKEN_MIN_LIFETIME")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: a watch asks for the hour a fresh token lives; any other call for
        // half an hour, more than the five minutes a cached token may have left.
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            recorded.contains(&format!("GH_TOKEN=life-{lifetime}\n")),
            "{arguments:?}: {recorded}"
        );
    }
}

#[test]
fn gh_repo_fork_with_an_org_routes_by_that_org() {
    // Given: a scratch directory with no remote, a checkout whose origin is another
    // owner's, and a helper that mints per owner.
    let scratch = tempfile::tempdir().expect("scratch");
    let lab = lab::Lab::new();
    let host = concat!("github", ".com");
    git_config(
        &lab.work,
        &["remote.origin.url", &format!("https://{host}/other/thing")],
    );
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    let calls: [&[&str]; 4] = [
        &["repo", "fork", "acme/widgets", "--org", "partner"],
        &["repo", "fork", "--org=partner", "acme/widgets", "--clone"],
        &[
            "repo",
            "fork",
            "--org",
            "first",
            "--org",
            "partner",
            "acme/widgets",
        ],
        &["repo", "fork", "--org", "partner"],
    ];
    for (cwd, gh_repo) in [
        (scratch.path(), None),
        (lab.work.as_path(), Some("elsewhere/x")),
    ] {
        for arguments in calls {
            let (dir, log) = fake_gh();

            // When: the fork is created in the partner organization.
            let mut command = knives_cmd(helper_dir.path());
            command
                .args(["gh", "--"])
                .args(arguments)
                .current_dir(cwd)
                .env_remove("GH_REPO")
                .env("KNIVES_REAL_GH", dir.path().join("gh"))
                .env("FAKE_GH_LOG", &log)
                .env("PATH", helper_path(helper_dir.path()))
                .env("GIT_CONFIG_GLOBAL", &gitconfig);
            if let Some(spec) = gh_repo {
                command.env("GH_REPO", spec);
            }
            let output = command.output().expect("run knives gh");

            // Then: the token is the organization's, which owns what gh creates.
            assert!(output.status.success(), "{arguments:?}: {output:?}");
            let recorded = fs::read_to_string(&log).expect("fake gh ran");
            assert!(
                recorded.contains("GH_TOKEN=tok-partner"),
                "{arguments:?} in {cwd:?}: {recorded}"
            );
        }
    }
}

#[test]
fn a_bare_or_renamed_repository_positional_does_not_route() {
    // Given: a scratch directory with no remote and a helper that mints per owner.
    let scratch = tempfile::tempdir().expect("scratch");
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    // A bare name is a repository of the caller's own account, which knives cannot
    // name; `rename`'s positional is the new name; `--json` and the `b` ending a
    // short-flag cluster take the next word as their value; `list` names an owner,
    // not a repository.
    for arguments in [
        &["repo", "clone", "widgets"][..],
        &["repo", "view", "--", "widgets"],
        &["repo", "rename", "acme/widgets"],
        &["repo", "view", "--json", "acme/widgets"],
        &["repo", "view", "-wb", "acme/widgets"],
        &["repo", "list", "acme/widgets"],
    ] {
        let (dir, log) = fake_gh();

        // When: knives invokes it.
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(arguments)
            .current_dir(scratch.path())
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: nothing routes, so no token is minted and the no-target line prints.
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            recorded.contains("GH_TOKEN=unset"),
            "{arguments:?}: {recorded}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("no target repository"),
            "{arguments:?}: {stderr}"
        );
    }
}

#[test]
fn owner_flags_after_the_double_dash_terminator_are_search_terms_not_routing() {
    // Given: a scratch directory with no remote and a helper that mints per owner.
    let scratch = tempfile::tempdir().expect("scratch");
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    let spellings: [&[&str]; 6] = [
        &["--owner", "acme"],
        &["--owner=acme"],
        &["-R", "acme/widgets"],
        &["-R=acme/widgets"],
        &["--repo", "acme/widgets"],
        &["--repo=acme/widgets"],
    ];
    let run = |args: Vec<&str>| {
        let (dir, log) = fake_gh();
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(args)
            .current_dir(scratch.path())
            .env_remove("GH_TOKEN")
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        (
            recorded,
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    for spelling in spellings {
        // When: the flag spelling follows `--`, where gh reads it as a search term.
        let mut after = vec!["search", "issues", "--"];
        after.extend(spelling);
        let (recorded, stderr) = run(after);

        // Then: nothing routes, and the no-target line says so.
        assert!(
            recorded.contains("GH_TOKEN=unset"),
            "{spelling:?}: {recorded}"
        );
        assert!(
            stderr.contains("no target repository"),
            "{spelling:?}: {stderr}"
        );

        // When: the same spelling precedes `--`.
        let mut before = vec!["search", "issues"];
        before.extend(spelling);
        before.extend(["--", "grader"]);
        let (recorded, stderr) = run(before);

        // Then: it still routes to acme.
        assert!(
            recorded.contains("GH_TOKEN=tok-acme"),
            "{spelling:?}: {recorded}"
        );
        assert!(!stderr.contains("no target repository"), "{stderr}");
    }
}

#[test]
fn a_double_dash_taken_as_a_flag_value_does_not_end_the_owner_scan() {
    // Given: a scratch directory with no remote and a helper that mints per owner.
    let scratch = tempfile::tempdir().expect("scratch");
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    for flag in [
        "--body",
        "-b",
        "--title",
        "-T",
        "--label",
        "--reason",
        "--head",
        "--base",
        "--assignee",
        "--milestone",
        "--notes",
        "--limit",
        "-L",
        "--search",
        "--owner",
    ] {
        let (dir, log) = fake_gh();

        // When: `--` directly follows a value-taking flag (gh reads it as the value)
        // and a -R follows.
        let output = knives_cmd(helper_dir.path())
            .args([
                "gh",
                "--",
                "pr",
                "comment",
                "5",
                flag,
                "--",
                "-R",
                "acme/widgets",
            ])
            .current_dir(scratch.path())
            .env_remove("GH_TOKEN")
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: the -R after it still routes to acme.
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(recorded.contains("GH_TOKEN=tok-acme"), "{flag}: {recorded}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("no target repository"), "{flag}: {stderr}");
    }
}

#[test]
fn gh_exit_code_is_propagated() {
    // Given: a gh executable that exits with a nonzero code.
    let scratch = tempfile::tempdir().expect("scratch");
    let (dir, log) = fake_gh_exiting(4);

    // When: knives invokes it.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "api", "rate_limit"])
        .current_dir(scratch.path())
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: knives preserves gh's status.
    assert_eq!(output.status.code(), Some(4));
}

#[test]
fn gh_signal_exit_status_is_relayed_with_shell_convention() {
    // Given: a gh executable that terminates itself with SIGTERM.
    let scratch = tempfile::tempdir().expect("scratch");
    let gh = scratch.path().join("gh");
    fs::write(&gh, "#!/bin/sh\nkill -TERM $$\n").expect("write fake gh");
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).expect("chmod fake gh");

    // When: knives invokes gh outside a jj repository.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "api", "rate_limit"])
        .current_dir(scratch.path())
        .env("KNIVES_REAL_GH", &gh)
        .output()
        .expect("run knives gh");

    // Then: the conventional signal-derived status is relayed to the shell.
    assert_eq!(output.status.code(), Some(143));
}

#[test]
fn empty_real_gh_override_falls_back_to_path_discovery() {
    // Given: PATH contains an executable fake gh and the override is empty.
    let scratch = tempfile::tempdir().expect("scratch");
    let (dir, log) = fake_gh();

    // When: knives discovers gh.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "api", "rate_limit"])
        .current_dir(scratch.path())
        .env("KNIVES_REAL_GH", "")
        .env("PATH", helper_path(dir.path()))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: it ignores the empty override and invokes PATH's gh.
    assert!(output.status.success());
    assert!(log.exists(), "PATH fake gh should run");
}

#[test]
fn routed_invocation_mints_token_and_explicit_token_is_preserved() {
    // Given: a credential helper that routes the acme owner.
    let lab = lab::Lab::new();
    let (dir, log) = fake_gh();
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "acme");
    let path = helper_path(helper_dir.path());

    // When: a routed request has no explicit token.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "api", "repos/acme/work/pulls"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", &path)
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run routed knives gh");

    // Then: the child receives the minted token.
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert!(recorded.contains("GH_TOKEN=tok-acme"), "{recorded}");

    // When: the caller supplies a token.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "api", "repos/acme/work/pulls"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", &path)
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .env("GH_TOKEN", "user-token")
        .output()
        .expect("run knives gh with explicit token");

    // Then: the explicit token wins.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran again");
    assert!(recorded.contains("GH_TOKEN=user-token"), "{recorded}");
}

#[test]
fn auth_commands_pass_through_without_a_routed_token() {
    // Given: a credential helper that routes the acme owner, and a cwd it routes.
    let lab = lab::Lab::new();
    let (dir, log) = fake_gh();
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "acme");
    let path = helper_path(helper_dir.path());

    // When: git's fallback credential helper asks gh for the user's own credential.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "auth", "git-credential", "get"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", &path)
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run knives gh auth git-credential");

    // Then: gh runs with no App token, so an owner the App is not installed on gets no
    // credential instead of the cwd repo's.
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert!(recorded.contains("GH_TOKEN=unset"), "{recorded}");
    assert!(
        recorded.starts_with("auth\ngit-credential\nget\n"),
        "{recorded}"
    );

    // When: an auth invocation whose values spell a PR subcommand.
    let output = knives_cmd(helper_dir.path())
        .args([
            "gh",
            "--",
            "auth",
            "token",
            "--hostname",
            "pr",
            "--user",
            "view",
        ])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", &path)
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run knives gh auth token");

    // Then: it reaches gh verbatim rather than the `gh pr view` bookmark path.
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let recorded = fs::read_to_string(&log).expect("fake gh ran again");
    assert!(
        recorded.starts_with("auth\ntoken\n--hostname\npr\n--user\nview\n"),
        "{recorded}"
    );
    assert!(recorded.contains("GH_TOKEN=unset"), "{recorded}");
}

#[test]
fn repo_flag_routes_token_even_when_cwd_remotes_differ() {
    // Given: an acme credential route and a jj repo with unrelated remotes.
    let lab = lab::Lab::new();
    let (dir, log) = fake_gh();
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "acme");

    // When: -R names acme/work without a REST-path owner signal.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "api", "-R", "acme/work", "rate_limit"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run knives gh");

    // Then: -R selected the acme credential route.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert!(recorded.contains("GH_TOKEN=tok-acme"), "{recorded}");
}

#[test]
fn resolved_base_remote_routes_token_from_remote_url() {
    // Given: a remote tagged as the base with an acme URL owner, unlike the base spec.
    let lab = lab::Lab::new();
    let host = concat!("github", ".com");
    git_config(
        &lab.work,
        &[
            "remote.token-base.url",
            &format!("https://{host}/acme/work.git"),
        ],
    );
    git_config(&lab.work, &["remote.token-base.gh-resolved", "base"]);
    let (dir, log) = fake_gh();
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "acme");

    // When: gh has no explicit target.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "api", "rate_limit"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run knives gh");

    // Then: its base URL selects acme's credential route.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert!(recorded.contains("GH_TOKEN=tok-acme"), "{recorded}");
}

#[test]
fn resolved_remote_spec_routes_token_from_spec_url() {
    // Given: a remote that resolves to a different owner/repository spec.
    let lab = lab::Lab::new();
    git_config(&lab.work, &["remote.token-spec.gh-resolved", "other/repo"]);
    let (dir, log) = fake_gh();
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "other");

    // When: gh resolves the current repository.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "api", "rate_limit"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run knives gh");

    // Then: the spec owner selects the other credential route.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert!(recorded.contains("GH_TOKEN=tok-other"), "{recorded}");
}

#[test]
fn registered_fork_roles_beat_nonstandard_remote_names() {
    // Given: a registered repo whose upstream role names routed-a over routed-b and a wrong remote.
    let lab = lab::Lab::new();
    let host = concat!("github", ".com");
    git_config(
        &lab.work,
        &[
            "remote.upstream.url",
            &format!("https://{host}/wrong-owner/x.git"),
        ],
    );
    git_config(
        &lab.work,
        &[
            "remote.legacy-primary.url",
            &format!("https://{host}/wrong/one.git"),
        ],
    );
    git_config(
        &lab.work,
        &[
            "remote.scratch-clone.url",
            &format!("https://{host}/wrong/two.git"),
        ],
    );
    // The checkout is the registered fork because its `upstream` names the same
    // repository as the entry, in the https spelling of the registry's git@ URL.
    git_config(
        &lab.work,
        &[
            "remote.upstream.url",
            &format!("https://{host}/routed-a/upstream.git"),
        ],
    );
    let config_home = tempfile::tempdir().expect("config home");
    fs::write(
        config_home.path().join("repos.toml"),
        format!(
            "[repos.registered]\nupstream = \"git@{host}:routed-a/upstream.git\"\norigin = \"git@{host}:routed-b/origin.git\"\n"
        ),
    )
    .expect("write registry");
    let (dir, log) = fake_gh();
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "routed-a");

    // When: gh resolves the registered repository.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "api", "rate_limit"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("KNIVES_CONFIG_HOME", config_home.path())
        .env("HOME", lab.temp_path())
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run knives gh");

    // Then: the registry's upstream role routes the token to routed-a.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert!(recorded.contains("GH_TOKEN=tok-routed-a"), "{recorded}");
}

#[test]
fn pr_create_without_bookmark_fails_without_invoking_gh() {
    // Given: a jj working copy with no bookmark, whose origin is a forge URL as a
    // real fork's is, and a fake gh.
    let lab = lab::Lab::new();
    lab.origin_at_forge_url(&format!("https://{}/acme/work", concat!("github", ".com")));
    lab.jj_work(["new"]);
    let (dir, log) = fake_gh();

    // When: gh pr create needs a head bookmark.
    let output = knives_cmd(dir.path())
        .args(["gh", "--", "pr", "create"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: knives emits the exact diagnostic before spawning gh.
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        b"Error: No jj bookmark at current change (@)\n\nCreate one with:\n  jj bookmark create <name>\n\nOr push and create in one step:\n  jj git push --named=<name>=@\n"
    );
    assert!(!log.exists(), "fake gh should not run");
}

#[test]
fn pr_create_appends_bookmark_as_head() {
    // Given: a jj working copy on a bookmarked feature.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["edit", "feat/alpha"]);
    let (dir, log) = fake_gh();

    // When: gh pr create has no --head.
    let output = knives_cmd(dir.path())
        .args(["gh", "--", "pr", "create", "--title", "Alpha"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: knives appends the current bookmark as --head.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(&lines[..5], &["pr", "create", "--title", "Alpha", "--head"]);
    assert_eq!(lines[5], "feat/alpha");
}

/// Runs `knives gh -- <args>` from a jj working copy on bookmark `feat/alpha` and
/// returns the arguments the fake gh received (its log minus the trailing probes).
fn gh_args_seen_on_a_bookmark(args: &[&str]) -> Vec<String> {
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["edit", "feat/alpha"]);
    let (dir, log) = fake_gh();
    let output = knives_cmd(dir.path())
        .args(["gh", "--"])
        .args(args)
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");
    assert!(output.status.success(), "{:?}", output.stderr);
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    recorded
        .lines()
        .take_while(|line| !line.starts_with("GH_TOKEN="))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_pr_command_after_the_terminator_is_a_search_term_not_a_subcommand() {
    // Given/When: gh search whose terms after `--` read `pr view`.
    let seen = gh_args_seen_on_a_bookmark(&["search", "issues", "--", "pr", "view"]);

    // Then: no bookmark is injected.
    assert_eq!(seen, ["search", "issues", "--", "pr", "view"]);
}

#[test]
fn a_positional_after_the_terminator_is_the_pr_target() {
    // Given/When: `pr view` whose target follows `--`.
    let seen = gh_args_seen_on_a_bookmark(&["pr", "view", "--", "123"]);

    // Then: no bookmark is injected next to the explicit target.
    assert_eq!(seen, ["pr", "view", "--", "123"]);
}

#[test]
fn a_head_word_after_the_terminator_is_not_the_head_flag() {
    // Given/When: `pr create` with `--head` only after `--`.
    let seen = gh_args_seen_on_a_bookmark(&["pr", "create", "--title", "A", "--", "--head", "x"]);

    // Then: the bookmark's --head lands before the terminator.
    assert_eq!(
        seen,
        [
            "pr",
            "create",
            "--title",
            "A",
            "--head",
            "feat/alpha",
            "--",
            "--head",
            "x"
        ]
    );
}

#[test]
fn pr_create_injects_the_bookmark_when_the_body_spells_a_head_flag() {
    let seen = gh_args_seen_on_a_bookmark(&["pr", "create", "-t", "--", "--body", "--head"]);
    assert_eq!(
        seen,
        [
            "pr",
            "create",
            "-t",
            "--",
            "--body",
            "--head",
            "--head",
            "feat/alpha"
        ]
    );
}

#[test]
fn pr_create_does_not_duplicate_explicit_head() {
    // Given: a jj working copy and an explicit --head.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["edit", "feat/alpha"]);
    let (dir, log) = fake_gh();

    // When: gh pr create already has --head.
    let output = knives_cmd(dir.path())
        .args(["gh", "--", "pr", "create", "--head", "explicit"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .output()
        .expect("run knives gh");

    // Then: gh receives precisely one --head flag.
    assert!(output.status.success());
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    assert_eq!(recorded.lines().filter(|line| *line == "--head").count(), 1);
}

/// A marked shim `gh` that records its arguments and exits 99 without running anything.
fn marker_shim() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("marker shim dir");
    let log = dir.path().join("shim.log");
    let shim = dir.path().join("gh");
    fs::write(
        &shim,
        "#!/bin/sh\n# knives-gh-shim\nprintf '%s\\n' \"$@\" > \"$SHIM_LOG\"\nexit 99\n",
    )
    .expect("write marker shim");
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).expect("chmod marker shim");
    (dir, log)
}

#[test]
fn direct_invocation_re_enters_the_marker_shim_with_the_original_arguments() {
    // Given: PATH begins with the marked shim and then a real fake gh, and no depth
    // marker: knives was invoked directly, not by the shim.
    let scratch = tempfile::tempdir().expect("scratch");
    let (shim_dir, shim_log) = marker_shim();
    let (real_dir, gh_log) = fake_gh();
    let path = format!(
        "{}:{}:{}",
        shim_dir.path().display(),
        real_dir.path().display(),
        std::env::var("PATH").expect("PATH")
    );

    // When: knives gh runs.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "api", "rate_limit", "--jq", ".rate"])
        .current_dir(scratch.path())
        .env("PATH", path)
        .env("SHIM_LOG", &shim_log)
        .env("FAKE_GH_LOG", &gh_log)
        .env_remove("KNIVES_GH_SHIM_DEPTH")
        .env_remove("KNIVES_REAL_GH")
        .output()
        .expect("run knives gh");

    // Then: the shim got the call verbatim and its status is knives'; the real gh never ran.
    assert_eq!(output.status.code(), Some(99));
    assert_eq!(
        fs::read_to_string(&shim_log).expect("shim ran"),
        "api\nrate_limit\n--jq\n.rate\n"
    );
    assert!(
        !gh_log.exists(),
        "the real gh must not run on the direct pass"
    );
}

#[test]
fn a_hand_set_override_without_the_depth_marker_still_re_enters_the_shim() {
    // Given: the same shim-first PATH and KNIVES_REAL_GH set by hand, without the depth
    // marker only the shim sets.
    let scratch = tempfile::tempdir().expect("scratch");
    let (shim_dir, shim_log) = marker_shim();
    let (real_dir, gh_log) = fake_gh();
    let path = format!(
        "{}:{}",
        shim_dir.path().display(),
        std::env::var("PATH").expect("PATH")
    );

    // When: knives gh runs.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "api", "user"])
        .current_dir(scratch.path())
        .env("PATH", path)
        .env("SHIM_LOG", &shim_log)
        .env("FAKE_GH_LOG", &gh_log)
        .env_remove("KNIVES_GH_SHIM_DEPTH")
        .env("KNIVES_REAL_GH", real_dir.path().join("gh"))
        .output()
        .expect("run knives gh");

    // Then: the override is no way around the shim; it gets the call and gh never runs here.
    assert_eq!(output.status.code(), Some(99));
    assert_eq!(
        fs::read_to_string(&shim_log).expect("shim ran"),
        "api\nuser\n"
    );
    assert!(
        !gh_log.exists(),
        "the override must not run the real gh on the direct pass"
    );
}

#[test]
fn a_shim_re_entry_with_the_depth_marker_runs_the_real_gh() {
    // Given: the same shim-first PATH, but the depth marker and KNIVES_REAL_GH set as
    // the shim sets them.
    let scratch = tempfile::tempdir().expect("scratch");
    let (shim_dir, shim_log) = marker_shim();
    let (real_dir, gh_log) = fake_gh();
    let path = format!(
        "{}:{}",
        shim_dir.path().display(),
        std::env::var("PATH").expect("PATH")
    );

    // When: knives gh runs as the shim's re-entry.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "api", "rate_limit"])
        .current_dir(scratch.path())
        .env("PATH", path)
        .env("SHIM_LOG", &shim_log)
        .env("FAKE_GH_LOG", &gh_log)
        .env("KNIVES_GH_SHIM_DEPTH", "1")
        .env("KNIVES_REAL_GH", real_dir.path().join("gh"))
        .output()
        .expect("run knives gh");

    // Then: the override is used and the shim is not re-entered.
    assert!(output.status.success());
    assert!(gh_log.exists(), "the real gh should run");
    assert!(
        !shim_log.exists(),
        "the shim must not be re-entered a second time"
    );
}

#[test]
fn a_helper_refusal_is_relayed_and_stops_gh() {
    // Given: a routed helper that refuses the way gh-app-token does for an owner it
    // cannot serve: reason on stderr, quit=1 on stdout, exit 1.
    let lab = lab::Lab::new();
    let (dir, log) = fake_gh();
    let helper_dir = tempfile::tempdir().expect("fake helper dir");
    let helper = helper_dir.path().join("gh-app-token");
    fs::write(
        &helper,
        "#!/bin/sh\ncat > /dev/null\necho \"gh-app-token: no App installation for owner acme and no fallback-secret on profile $1\" >&2\nprintf 'quit=1\\n'\nexit 1\n",
    )
    .expect("write refusing gh-app-token");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod helper");
    let gitconfig = token_config(helper_dir.path(), "agent");

    // When: a routed request is refused.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "api", "repos/acme/work/pulls"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run refused knives gh");

    // Then: the helper's reason reaches the caller, its status is knives', and gh never runs.
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "gh-app-token: no App installation for owner acme and no fallback-secret on profile agent\n"
    );
    assert!(output.stdout.is_empty(), "{:?}", output.stdout);
    assert!(
        !log.exists(),
        "gh must not run on its own auth after a refusal"
    );
}

#[test]
fn an_inherited_github_token_keeps_the_app_helper_gate() {
    let scratch = tempfile::tempdir().expect("scratch");
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let (dir, log) = fake_gh();
    let run = || {
        knives_cmd(helper_dir.path())
            .args(["gh", "--", "api", "repos/acme/work"])
            .current_dir(scratch.path())
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("GITHUB_TOKEN", "FixtureAmbientGitHubToken")
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh")
    };

    let output = run();
    assert_eq!(output.status.code(), Some(0));
    let used_app = fs::read_to_string(&log)
        .expect("gh ran")
        .lines()
        .any(|line| line == "GH_TOKEN=tok-acme");
    fs::remove_file(&log).expect("reset gh invocation marker");

    fs::write(
        helper_dir.path().join("gh-app-token"),
        "#!/bin/sh\nprintf 'quit=1\\n'\nexit 1\n",
    )
    .expect("write refusing helper");
    let refused = run();
    assert_eq!(
        (used_app, refused.status.code(), log.exists()),
        (true, Some(1), false),
        "helper success must supply the App token; helper refusal must stop before gh"
    );
}

#[test]
fn a_non_utf8_helper_answer_is_refused_and_stops_gh() {
    // Given: a routed helper that exits 0 with an answer knives cannot read as UTF-8.
    let lab = lab::Lab::new();
    let (dir, log) = fake_gh();
    let helper_dir = tempfile::tempdir().expect("fake helper dir");
    let helper = helper_dir.path().join("gh-app-token");
    fs::write(
        &helper,
        "#!/bin/sh\ncat > /dev/null\nprintf 'password=\\377\\376\\n'\n",
    )
    .expect("write non-UTF-8 gh-app-token");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod helper");
    let gitconfig = token_config(helper_dir.path(), "agent");

    // When: a routed request gets that answer.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "api", "repos/acme/work/pulls"])
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run knives gh");

    // Then: knives says what it could not read, exits 1, and gh never runs on its own auth.
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "knives gh: gh-app-token agent answered non-UTF-8\n"
    );
    assert!(output.stdout.is_empty(), "{:?}", output.stdout);
    assert!(
        !log.exists(),
        "gh must not run on its own auth after an unreadable answer"
    );
}

#[test]
fn nonexistent_real_gh_path_reports_not_found() {
    // Given: KNIVES_REAL_GH points at no executable.
    let scratch = tempfile::tempdir().expect("scratch");
    let missing = scratch.path().join("missing-gh");

    // When: knives invokes gh.
    let output = knives_cmd(scratch.path())
        .args(["gh", "--", "api", "rate_limit"])
        .current_dir(scratch.path())
        .env("KNIVES_REAL_GH", missing)
        .output()
        .expect("run knives gh");

    // Then: its discovery diagnostic and shell-compatible exit status are preserved.
    assert_eq!(output.status.code(), Some(127));
    assert!(String::from_utf8_lossy(&output.stderr).contains("knives gh: real gh not found"));
}

/// A terminal `git` under `scripts/terminal` that records each `git remote` call as one
/// line of `scripts/terminal-git.log` and answers everything else with silent success.
/// Returns its directory and that log.
fn terminal_git(scripts: &Path) -> (PathBuf, PathBuf) {
    let terminal = scripts.join("terminal");
    fs::create_dir(&terminal).expect("terminal directory");
    let log = scripts.join("terminal-git.log");
    let git = terminal.join("git");
    fs::write(
        &git,
        format!(
            "#!/bin/sh\nif [ \"$1\" = remote ]; then\n    printf 'terminal git\\n' >> '{}'\nfi\n",
            log.display()
        ),
    )
    .expect("write terminal git");
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).expect("chmod terminal git");
    (terminal, log)
}

/// `knives gh -- pr view` in `lab` with `real_gh` on `path`, under a 10 s `timeout`: the
/// regression these scenarios guard is two git wrappers exec'ing each other forever.
fn bounded_pr_view(lab: &lab::Lab, scripts: &Path, real_gh: &Path, path: &str) -> Command {
    let mut command = Command::new("timeout");
    command.args(["10", env!("CARGO_BIN_EXE_knives"), "gh", "--", "pr", "view"]);
    knives_env(&mut command, scripts);
    command
        .current_dir(&lab.work)
        .env("KNIVES_REAL_GH", real_gh)
        .env("PATH", path);
    command
}

#[test]
fn stacked_git_wrappers_reach_terminal_git_once() {
    // Given: a bookmarked repo, a foreign wrapper left by an older gh shim, and terminal git.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["edit", "feat/alpha"]);
    let scripts = tempfile::tempdir().expect("script directory");
    let (terminal, terminal_log) = terminal_git(scripts.path());
    let foreign_wrapper = scripts.path().join("foreign-wrapper");
    fs::create_dir(&foreign_wrapper).expect("foreign wrapper directory");
    let real_gh = scripts.path().join("gh");
    fs::write(
        &real_gh,
        "#!/bin/sh\nexport _JJ_WRAPPER_DIR=\"$FOREIGN_WRAPPER_DIR\"\n\
         export PATH=\"$FOREIGN_WRAPPER_DIR:$PATH\"\ngit remote -v\n",
    )
    .expect("write real gh");
    fs::set_permissions(&real_gh, fs::Permissions::from_mode(0o755)).expect("chmod real gh");
    let foreign_git = foreign_wrapper.join("git");
    fs::write(
        &foreign_git,
        r#"#!/bin/bash
IFS=':' read -ra _path_dirs <<< "$PATH"
for _d in "${_path_dirs[@]}"; do
    [[ "$_d" == "$_JJ_WRAPPER_DIR" ]] && continue
    [[ -x "$_d/git" ]] && exec "$_d/git" "$@"
done
echo "error: git not found" >&2
exit 127
"#,
    )
    .expect("write foreign git wrapper");
    fs::set_permissions(&foreign_git, fs::Permissions::from_mode(0o755))
        .expect("chmod foreign git wrapper");
    let path = format!(
        "{}:{}",
        terminal.display(),
        std::env::var("PATH").expect("PATH")
    );

    // When: knives prepends its wrapper before invoking a real gh that passes through to git.
    let output = bounded_pr_view(&lab, scripts.path(), &real_gh, &path)
        .env("FOREIGN_WRAPPER_DIR", &foreign_wrapper)
        .output()
        .expect("run timeout-bounded knives gh");

    // Then: each wrapper skips itself and the terminal git receives the passthrough once.
    assert!(
        output.status.success(),
        "knives gh failed ({:?}, 124 is the timeout): {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(&terminal_log)
            .expect("terminal git ran")
            .lines()
            .count(),
        1
    );
}

#[test]
fn a_content_scanning_git_shim_below_the_wrapper_reaches_terminal_git_once() {
    // Given: a bookmarked repo, a real gh that runs `git remote -v`, and below knives'
    // wrapper on PATH a shim that finds "the real git" by scanning PATH from the top for
    // the first git whose content lacks its own marker. Handed a PATH it is still on, it
    // picks the wrapper above it, which hands straight back; a re-entered shim names the
    // git it chose and exits 1, so that ring is a one-line failure instead of a hang.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["edit", "feat/alpha"]);
    let scripts = tempfile::tempdir().expect("script directory");
    let (terminal, terminal_log) = terminal_git(scripts.path());
    let content_shim = scripts.path().join("content-shim");
    fs::create_dir(&content_shim).expect("content shim directory");
    let real_gh = scripts.path().join("gh");
    fs::write(&real_gh, "#!/bin/sh\ngit remote -v\n").expect("write real gh");
    fs::set_permissions(&real_gh, fs::Permissions::from_mode(0o755)).expect("chmod real gh");
    let shim_git = content_shim.join("git");
    fs::write(
        &shim_git,
        r#"#!/bin/bash
# content-scanning-shim
if [[ -n "$CONTENT_SHIM_CHOSE" ]]; then
    echo "content-scanning shim re-entered after choosing $CONTENT_SHIM_CHOSE" >&2
    exit 1
fi
IFS=':' read -ra _path_dirs <<< "$PATH"
for _d in "${_path_dirs[@]}"; do
    [[ -x "$_d/git" ]] || continue
    _header=""
    IFS= read -r -n 512 -d '' _header < "$_d/git" || true
    [[ "$_header" == *content-scanning-shim* ]] && continue
    CONTENT_SHIM_CHOSE="$_d/git" exec "$_d/git" "$@"
done
echo "error: git not found" >&2
exit 127
"#,
    )
    .expect("write content-scanning git shim");
    fs::set_permissions(&shim_git, fs::Permissions::from_mode(0o755))
        .expect("chmod content-scanning git shim");
    let path = format!(
        "{}:{}:{}",
        content_shim.display(),
        terminal.display(),
        std::env::var("PATH").expect("PATH")
    );

    // When: knives prepends its wrapper before invoking a real gh that passes through to git.
    let output = bounded_pr_view(&lab, scripts.path(), &real_gh, &path)
        .output()
        .expect("run timeout-bounded knives gh");

    // Then: the wrapper hands the shim a PATH it is no longer on, so the shim's scan
    // lands on the terminal git, which receives the passthrough once.
    assert!(
        output.status.success(),
        "knives gh failed ({:?}, 124 is the timeout): {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(&terminal_log)
            .expect("terminal git ran")
            .lines()
            .count(),
        1
    );
}

/// A fake gh that records each run's token and arguments in `$FAKE_DIR/calls`
/// and the branch git reports to it in `$FAKE_DIR/branches`; it watches (sleeps
/// three seconds, then exits 0) on its first run and on any later run exits at
/// once with `$FAKE_EXIT`, gh's own status for the watch's end. A helper that
/// answers `tok-1`, `tok-2`, … one per mint, and refuses as gh-app-token does
/// once it has minted `$FAKE_MINT_LIMIT` tokens.
fn watching_fakes() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("fake dir");
    let gh = dir.path().join("gh");
    fs::write(
        &gh,
        "#!/bin/sh\nn=$(($(cat \"$FAKE_DIR/gh-runs\" 2>/dev/null || echo 0) + 1))\necho \"$n\" > \"$FAKE_DIR/gh-runs\"\nprintf '%s %s\\n' \"$GH_TOKEN\" \"$*\" >> \"$FAKE_DIR/calls\"\ngit symbolic-ref --short HEAD >> \"$FAKE_DIR/branches\" 2>/dev/null\nif [ \"$n\" -gt 1 ]; then exit \"$FAKE_EXIT\"; fi\nexec sleep 3\n",
    )
    .expect("write watching fake gh");
    let helper = dir.path().join("gh-app-token");
    fs::write(
        &helper,
        "#!/bin/sh\ncat > /dev/null\nn=$(($(cat \"$FAKE_DIR/mints\" 2>/dev/null || echo 0) + 1))\necho \"$n\" > \"$FAKE_DIR/mints\"\nif [ -n \"$FAKE_MINT_LIMIT\" ] && [ \"$n\" -gt \"$FAKE_MINT_LIMIT\" ]; then echo 'gh-app-token: GitHub API 502' >&2; echo quit=1; exit 1; fi\nprintf 'username=x-access-token\\npassword=tok-%s\\n' \"$n\"\n",
    )
    .expect("write counting gh-app-token");
    for script in [&gh, &helper] {
        fs::set_permissions(script, fs::Permissions::from_mode(0o755)).expect("chmod fake");
    }
    token_config(dir.path(), "agent");
    dir
}

/// What a call through the [`watching_fakes`] left: knives' output, the runs
/// gh recorded, and the branches git reported to them.
struct Watched {
    output: std::process::Output,
    calls: String,
    branches: String,
}

/// Runs `arguments` through knives in `cwd` (a scratch directory when None)
/// with the [`watching_fakes`] and `env`, restarting a watch after one second.
fn run_watching(arguments: &[&str], cwd: Option<&Path>, env: &[(&str, &str)]) -> Watched {
    let fakes = watching_fakes();
    let scratch = tempfile::tempdir().expect("scratch");
    let output = knives_cmd(fakes.path())
        .args(["gh", "--"])
        .args(arguments)
        .current_dir(cwd.unwrap_or_else(|| scratch.path()))
        .env("KNIVES_REAL_GH", fakes.path().join("gh"))
        .env("KNIVES_GH_WATCH_RESTART_SECS", "1")
        .env("FAKE_DIR", fakes.path())
        .env("FAKE_EXIT", "1")
        .env("PATH", helper_path(fakes.path()))
        .envs(env.iter().copied())
        .output()
        .expect("run knives gh");
    let read = |name: &str| fs::read_to_string(fakes.path().join(name)).unwrap_or_default();
    Watched {
        output,
        calls: read("calls"),
        branches: read("branches"),
    }
}

#[test]
fn a_watch_that_outlives_its_run_window_runs_again_on_a_fresh_token() {
    // Given/When: a watch still running when its window (here one second) ends,
    // whose rerun ends as `gh run watch --exit-status` does for a failed run.
    let watched = run_watching(
        &["run", "watch", "9", "-R", "acme/widgets", "--exit-status"],
        None,
        &[],
    );

    // Then: knives ended it, ran the same command on a newly minted token, said so
    // once, and exits with the last run's own status.
    assert_eq!(
        watched.calls,
        "tok-1 run watch 9 -R acme/widgets --exit-status\ntok-2 run watch 9 -R acme/widgets --exit-status\n"
    );
    let stderr = String::from_utf8_lossy(&watched.output.stderr);
    assert_eq!(
        stderr.matches("running it again on a fresh one").count(),
        1,
        "{stderr}"
    );
    assert_eq!(watched.output.status.code(), Some(1), "{stderr}");
}

#[test]
fn a_restarted_pr_checks_watch_keeps_the_bookmark_and_gh_s_pending_status() {
    // Given: a jj checkout on a bookmarked change, where knives names the PR by
    // its bookmark and answers gh's HEAD reads through its git wrapper.
    let lab = lab::Lab::new();
    lab.branch("feat/alpha", "alpha.txt", "alpha\n");
    lab.jj_work(["edit", "feat/alpha"]);

    // When: `gh pr checks --watch` outlives its window and its rerun ends with
    // gh's exit 8, checks still pending.
    let watched = run_watching(
        &["pr", "checks", "--watch", "-R", "acme/widgets"],
        Some(&lab.work),
        &[("FAKE_EXIT", "8")],
    );

    // Then: both runs got the bookmark and the wrapper's branch, and the call
    // exits 8.
    assert_eq!(
        watched.calls,
        "tok-1 pr checks feat/alpha --watch -R acme/widgets\ntok-2 pr checks feat/alpha --watch -R acme/widgets\n"
    );
    assert_eq!(watched.branches, "feat/alpha\nfeat/alpha\n");
    assert_eq!(
        watched.output.status.code(),
        Some(8),
        "{:?}",
        watched.output
    );
}

#[test]
fn a_refused_renewal_ends_the_watch_with_the_helpers_reason() {
    // Given/When: a watch outlives its window, and the helper then refuses.
    let watched = run_watching(
        &["run", "watch", "9", "-R", "acme/widgets"],
        None,
        &[("FAKE_MINT_LIMIT", "1")],
    );

    // Then: gh is not run again, the helper's reason and exit stand, and no line
    // claims a restart.
    assert_eq!(watched.calls, "tok-1 run watch 9 -R acme/widgets\n");
    let stderr = String::from_utf8_lossy(&watched.output.stderr);
    assert!(stderr.contains("gh-app-token: GitHub API 502"), "{stderr}");
    assert!(!stderr.contains("running it again"), "{stderr}");
    assert_eq!(watched.output.status.code(), Some(1), "{stderr}");
}

#[test]
fn only_a_rerunnable_watch_on_a_token_knives_minted_is_restarted() {
    for (arguments, env) in [
        // Not a watch: it runs to its end however long it takes.
        (&["run", "view", "9", "-R", "acme/widgets"][..], &[][..]),
        (&["pr", "checks", "7", "-R", "acme/widgets"], &[]),
        // A rerun would submit a second task, or print the whole log again.
        (
            &[
                "agent-task",
                "create",
                "do it",
                "--follow",
                "-R",
                "acme/widgets",
            ],
            &[],
        ),
        (
            &[
                "agent-task",
                "view",
                "1",
                "--log",
                "--follow",
                "-R",
                "acme/widgets",
            ],
            &[],
        ),
        // A watch on an inherited GH_TOKEN: knives cannot renew a token it did not mint.
        (
            &["run", "watch", "9", "-R", "acme/widgets"],
            &[("GH_TOKEN", "ghs_inherited")],
        ),
    ] {
        // When: the call runs past the one-second window.
        let watched = run_watching(arguments, None, env);

        // Then: gh ran once, to its own end.
        assert_eq!(
            watched.calls.lines().count(),
            1,
            "{arguments:?}: {}",
            watched.calls
        );
        assert_eq!(
            watched.output.status.code(),
            Some(0),
            "{arguments:?}: {:?}",
            watched.output
        );
    }
}

/// A gh that answers a GraphQL call the way GitHub and gh do, after it records
/// its token: `FAKE_GH_ANSWER=missing` is a node id the token cannot see (the
/// `NOT_FOUND` body on stdout, gh's own line on stderr, exit 1), `found` the
/// node, `other` an unrelated failure, and `prompt` a stderr prompt with no
/// newline that waits for a line on stdin (a pager's `Press RETURN`).
fn fake_graphql_gh() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("fake gh dir");
    let log = dir.path().join("gh.log");
    let gh = dir.path().join("gh");
    fs::write(
        &gh,
        "#!/bin/sh\nprintf 'GH_TOKEN=%s\\n' \"$GH_TOKEN\" > \"$FAKE_GH_LOG\"\n\
         case \"$FAKE_GH_ANSWER\" in\n\
         found) printf '{\"data\":{\"node\":{\"id\":\"PR_x\"}}}'; exit 0 ;;\n\
         other) echo 'gh: Something went wrong while executing your query.' >&2; exit 1 ;;\n\
         prompt) printf 'Press RETURN' >&2; read -r reply; exit 0 ;;\n\
         esac\n\
         printf '{\"data\":{\"node\":null},\"errors\":[{\"type\":\"NOT_FOUND\"}]}'\n\
         echo \"gh: Could not resolve to a node with the global id of 'PR_x'.\" >&2\n\
         exit 1\n",
    )
    .expect("write fake gh");
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).expect("chmod fake gh");
    (dir, log)
}

/// `knives gh -- <arguments>` from a git checkout whose only remote is
/// acme/work, with `env` set and `FAKE_GH_ANSWER=answer`.
fn run_graphql(
    arguments: &[&str],
    answer: &str,
    env: &[(&str, &str)],
) -> (std::process::Output, String) {
    run_graphql_with(arguments, answer, env, |command| {
        command.output().expect("run knives gh")
    })
}

/// [`run_graphql`], with `run` running the command.
fn run_graphql_with(
    arguments: &[&str],
    answer: &str,
    env: &[(&str, &str)],
    run: impl FnOnce(&mut Command) -> std::process::Output,
) -> (std::process::Output, String) {
    let host = concat!("github", ".com");
    let scratch = tempfile::tempdir().expect("scratch");
    let work = scratch.path().join("work");
    lab::git_repository(
        &work,
        &[("origin", &format!("https://{host}/acme/work.git"))],
    );
    let (dir, log) = fake_graphql_gh();
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    let mut command = knives_cmd(helper_dir.path());
    command
        .arg("gh")
        .arg("--")
        .args(arguments)
        .current_dir(&work)
        .env_remove("GH_REPO")
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("FAKE_GH_ANSWER", answer)
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig);
    for (name, value) in env {
        command.env(name, value);
    }
    let output = run(&mut command);
    let recorded = fs::read_to_string(&log).expect("fake gh ran");
    (output, recorded)
}

const NODE_QUERY: &str = r#"query=query{node(id:"PR_x"){id}}"#;
const ENQUEUE: &str =
    r#"query=mutation{enqueuePullRequest(input:{pullRequestId:"PR_x"}){clientMutationId}}"#;

#[test]
fn an_ownerless_graphql_node_miss_names_the_checkouts_owner_and_gh_repo() {
    for query in [NODE_QUERY, ENQUEUE] {
        // When: a GraphQL call that names only a node id runs from acme/work's
        // checkout, and GitHub finds no such node for acme's App.
        let (output, recorded) = run_graphql(&["api", "graphql", "-f", query], "missing", &[]);

        // Then: gh's answer and status are kept, and knives says after gh's line
        // which owner the checkout chose and how to name the node's repository.
        assert!(
            recorded.contains("GH_TOKEN=tok-acme"),
            "{query}: {recorded}"
        );
        assert_eq!(output.status.code(), Some(1), "{query}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("NOT_FOUND"), "{query}: {stdout}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let gh_line = stderr
            .find("gh: Could not resolve to a node with the global id of 'PR_x'.")
            .unwrap_or_else(|| panic!("{query}: gh's line is kept: {stderr}"));
        let hint = stderr
            .find("knives gh: GitHub found no node")
            .unwrap_or_else(|| panic!("{query}: a routing hint: {stderr}"));
        assert!(gh_line < hint, "{query}: {stderr}");
        assert!(stderr.contains("owner acme"), "{query}: {stderr}");
        assert!(
            stderr.contains("GH_REPO=<owner>/<repo>"),
            "{query}: {stderr}"
        );
    }
}

#[test]
fn a_node_miss_hint_names_the_checkouts_repository_without_its_url_user() {
    // Given: checkouts whose remote URL holds a password, a query string or
    // a fragment.
    let host = concat!("github", ".com");
    let marker = "SyntheticRemoteSecret";
    for origin in [
        format!("https://foo:{marker}@{host}/acme/widgets.git"),
        format!("https://{host}/acme/widgets.git?access_token={marker}"),
        format!("https://{host}/acme/widgets#access_token={marker}"),
    ] {
        let scratch = tempfile::tempdir().expect("scratch");
        let work = scratch.path().join("work");
        lab::git_repository(&work, &[("origin", &origin)]);
        let (dir, log) = fake_graphql_gh();
        let helper_dir = fake_app_token();
        let gitconfig = token_config(helper_dir.path(), "fallback");

        // When: a GraphQL call that names only a node id misses.
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--", "api", "graphql", "-f", NODE_QUERY])
            .current_dir(&work)
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("FAKE_GH_ANSWER", "missing")
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: the hint names the repository and owner, and not the secret.
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            recorded.contains("GH_TOKEN=tok-acme"),
            "{origin}: {recorded}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("knives gh: GitHub found no node"),
            "{origin}: {stderr}"
        );
        assert!(stderr.contains("(acme/widgets)"), "{origin}: {stderr}");
        assert!(!stderr.contains(marker), "{origin}: {stderr}");
    }
}

#[test]
fn a_file_backed_graphql_field_names_the_owner_it_holds() {
    // Given: a checkout of checkout/repo, a helper that mints per owner, and
    // files that hold a query naming acme and the login acme.
    let host = concat!("github", ".com");
    let scratch = tempfile::tempdir().expect("scratch");
    let work = scratch.path().join("work");
    lab::git_repository(
        &work,
        &[("origin", &format!("https://{host}/checkout/repo.git"))],
    );
    fs::write(
        work.join("query.gql"),
        r#"{repository(owner:"acme",name:"widgets"){id}}"#,
    )
    .expect("query file");
    fs::write(work.join("owner.txt"), "acme").expect("owner file");
    fs::write(work.join("body.json"), "{}").expect("body file");
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "fallback");
    let bound = "query=query($owner:String!){repository(name:\"widgets\",owner:$owner){id}}";
    let decoy = r#"query={repository(owner:"decoy",name:"w"){id}}"#;
    let cases: [(Words<'_>, &str); 7] = [
        (&["api", "graphql", "-F", "query=@query.gql"], "tok-acme"),
        (&["api", "graphql", "--field=query=@query.gql"], "tok-acme"),
        (
            &["api", "graphql", "-f", bound, "-F", "owner=@owner.txt"],
            "tok-acme",
        ),
        // gh reads standard input, which knives does not: no owner is known.
        (&["api", "graphql", "-F", "query=@-"], "tok-checkout"),
        (
            &["api", "graphql", "-f", bound, "-F", "owner=@-"],
            "tok-checkout",
        ),
        // --input is the body gh sends, so a query field names no owner.
        (
            &["api", "graphql", "--input", "body.json", "-f", decoy],
            "tok-checkout",
        ),
        // -f sends `@query.gql` as text.
        (
            &["api", "graphql", "-f", "query=@query.gql"],
            "tok-checkout",
        ),
    ];
    for (call, token) in cases {
        let (dir, log) = fake_gh();

        // When: knives routes the call from the checkout.
        let output = knives_cmd(helper_dir.path())
            .args(["gh", "--"])
            .args(call)
            .current_dir(&work)
            .env_remove("GH_REPO")
            .env("KNIVES_REAL_GH", dir.path().join("gh"))
            .env("FAKE_GH_LOG", &log)
            .env("PATH", helper_path(helper_dir.path()))
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .output()
            .expect("run knives gh");

        // Then: the owner the file names routes it, or the checkout does.
        assert!(output.status.success(), "{call:?}: {output:?}");
        let recorded = fs::read_to_string(&log).expect("fake gh ran");
        assert!(
            recorded.contains(&format!("GH_TOKEN={token}")),
            "{call:?}: {recorded}"
        );
    }
}

#[test]
fn a_stderr_prompt_without_a_newline_shows_before_gh_reads_the_answer() {
    use std::io::{Read as _, Write as _};
    // When: gh, on a call knives copies stderr for, writes a prompt with no
    // newline and waits for an answer on stdin.
    let (output, _) = run_graphql_with(
        &["api", "graphql", "-f", NODE_QUERY],
        "prompt",
        &[],
        |command| {
            let mut child = command
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("run knives gh");
            let mut stderr = child.stderr.take().expect("stderr pipe");
            let (shown, seen) = std::sync::mpsc::channel();
            let reader = std::thread::spawn(move || {
                let mut text = Vec::new();
                let mut buffer = [0_u8; 256];
                while let Ok(read) = stderr.read(&mut buffer) {
                    if read == 0 {
                        break;
                    }
                    text.extend_from_slice(&buffer[..read]);
                    if text.ends_with(b"Press RETURN") {
                        let _ = shown.send(());
                    }
                }
                text
            });
            let prompt_shown = seen.recv_timeout(std::time::Duration::from_secs(30));
            // Answer either way, so that gh ends.
            child
                .stdin
                .take()
                .expect("stdin pipe")
                .write_all(b"\n")
                .expect("answer the prompt");
            let output = child.wait_with_output().expect("wait for knives gh");
            let text = reader.join().expect("stderr reader");

            // Then: the prompt reached the caller while gh was still waiting.
            assert!(
                prompt_shown.is_ok(),
                "the prompt was held back: {}",
                String::from_utf8_lossy(&text)
            );
            output
        },
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[test]
fn a_graphql_call_whose_target_is_named_or_that_finds_its_node_gets_no_routing_hint() {
    const OWNER_QUERY: &str =
        r#"query=query{repository(owner:"acme",name:"work"){pullRequest(number:1){id}}}"#;
    const VARIABLE_QUERY: &str =
        r#"query=query($owner:String!){repository(owner:$owner,name:"work"){id}}"#;
    /// The arguments, gh's answer, the environment, and the exit status.
    type Case = (
        &'static [&'static str],
        &'static str,
        &'static [(&'static str, &'static str)],
        i32,
    );
    let cases: [Case; 5] = [
        // GH_REPO names the repository: a miss is the node's own.
        (
            &["api", "graphql", "-f", NODE_QUERY],
            "missing",
            &[("GH_REPO", "acme/work")],
            1,
        ),
        // The query names its owner, inline or through a field.
        (&["api", "graphql", "-f", OWNER_QUERY], "missing", &[], 1),
        (
            &["api", "graphql", "-f", VARIABLE_QUERY, "-f", "owner=acme"],
            "missing",
            &[],
            1,
        ),
        // The checkout's owner was the right one.
        (&["api", "graphql", "-f", NODE_QUERY], "found", &[], 0),
        // Another failure says nothing about the route.
        (&["api", "graphql", "-f", ENQUEUE], "other", &[], 1),
    ];
    for (arguments, answer, env, code) in cases {
        // When: the call runs from acme/work's checkout.
        let (output, recorded) = run_graphql(arguments, answer, env);

        // Then: it ran as acme's App with gh's status, and knives added nothing.
        assert!(
            recorded.contains("GH_TOKEN=tok-acme"),
            "{arguments:?}: {recorded}"
        );
        assert_eq!(
            output.status.code(),
            Some(code),
            "{arguments:?}: {output:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("knives gh:"), "{arguments:?}: {stderr}");
    }
}

/// A gh-app-token stand-in that appends each profile it is asked for to
/// `profiles` in its own directory and answers `tok-<profile>`.
fn profile_app_token() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("fake helper dir");
    let helper = dir.path().join("gh-app-token");
    fs::write(
        &helper,
        "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"${0%/*}/profiles\"\ncat > /dev/null\n\
         printf 'username=x-access-token\\npassword=tok-%s\\n' \"$1\"\n",
    )
    .expect("write fake gh-app-token");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod helper");
    dir
}

/// A gh-app-token stand-in that refuses every owner as gh-app-token refuses
/// one it cannot serve: it appends the profile it is asked for to `profiles`
/// in its own directory, says why on stderr, answers `quit=1` and exits 1.
fn refusing_app_token() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("fake helper dir");
    let helper = dir.path().join("gh-app-token");
    fs::write(
        &helper,
        "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"${0%/*}/profiles\"\ncat > /dev/null\n\
         echo 'fixture helper refuses this owner' >&2\nprintf 'quit=1\\n'\nexit 1\n",
    )
    .expect("write refusing gh-app-token");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod helper");
    dir
}

/// Writes `text` as the git config file `name` in `dir`.
fn write_gitconfig(dir: &Path, name: &str, text: &str) -> PathBuf {
    let gitconfig = dir.join(name);
    fs::write(&gitconfig, text).expect("write gitconfig");
    gitconfig
}

/// A call's words after `gh`, and environment variables to set for it.
type Words<'a> = &'a [&'a str];
type Vars<'a> = &'a [(&'a str, &'a str)];

/// What one `knives gh` call did: its output, the fake gh's log when gh ran,
/// and the profiles the helper was asked for, when it was asked.
struct GhCall {
    output: std::process::Output,
    gh: Option<String>,
    profiles: Option<String>,
}

impl GhCall {
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.output.stderr).into_owned()
    }

    /// Asserts that knives refused the call: exit 1, gh did not run, the
    /// helper minted nothing, and stderr is one line that holds `needle`.
    fn assert_refused(&self, call: &[&str], needle: &str) {
        let stderr = self.stderr();
        assert_eq!(self.output.status.code(), Some(1), "{call:?}: {stderr}");
        assert_eq!(self.gh, None, "{call:?}: gh ran");
        assert_eq!(self.profiles, None, "{call:?}: a token was minted");
        assert_eq!(stderr.lines().count(), 1, "{call:?}: {stderr}");
        assert!(stderr.contains(needle), "{call:?}: {stderr}");
    }

    /// Asserts that gh ran and exited 0, and returns its log.
    fn assert_ran(&self, call: &[&str]) -> &str {
        assert!(self.output.status.success(), "{call:?}: {}", self.stderr());
        self.gh
            .as_deref()
            .unwrap_or_else(|| panic!("{call:?}: gh did not run: {}", self.stderr()))
    }
}

/// Runs `knives gh -- <args>` in `helper_dir`, a directory outside any
/// checkout, with the [`profile_app_token`] there first on PATH, `gitconfig` as git's global config, a fake
/// gh, no token, host or target from the test's own environment, and `env`.
fn knives_gh_call(
    helper_dir: &Path,
    gitconfig: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> GhCall {
    let (dir, log) = fake_gh();
    let profiles = helper_dir.join("profiles");
    let _ = fs::remove_file(&profiles);
    let mut command = knives_cmd(helper_dir);
    command
        .args(["gh", "--"])
        .args(args)
        .current_dir(helper_dir)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", helper_path(helper_dir))
        .env("GIT_CONFIG_GLOBAL", gitconfig);
    for name in [
        "GH_REPO",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "GH_HOST",
        "KNIVES_GH_REQUIRE_TOKEN",
        "GH_APP_TOKEN_PUBLIC_READ",
    ] {
        command.env_remove(name);
    }
    command.envs(env.iter().copied());
    let output = command.output().expect("run knives gh");
    GhCall {
        output,
        gh: fs::read_to_string(&log).ok(),
        profiles: fs::read_to_string(&profiles).ok(),
    }
}

#[test]
fn a_plain_http_url_is_refused_before_any_mint() {
    // Given: a helper that mints for profile agent, outside any checkout, and
    // plain http URLs of the hosts gh sends GH_TOKEN to (gh 2.98, measured
    // through a proxy), in any case, with a port, a trailing dot or a user.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let host = concat!("github", ".com");
    let upper = host.to_ascii_uppercase();
    let urls = [
        format!("http://api.{host}/repos/acme/widgets"),
        format!("http://uploads.{host}/repos/acme/widgets/releases/1/assets"),
        format!("http://{host}/repos/acme/widgets"),
        format!("http://gist.{host}/repos/acme/widgets"),
        "http://acme.ghe.com/api/v3/repos/acme/widgets".to_owned(),
        "http://api.acme.ghe.com/repos/acme/widgets".to_owned(),
        "http://github.localhost/api/v3/repos/acme/widgets".to_owned(),
        "http://api.github.localhost/repos/acme/widgets".to_owned(),
        format!("HTTP://API.{upper}:80/repos/acme/widgets"),
        format!("http://api.{host}./repos/acme/widgets"),
        format!("http://someone@api.{host}/repos/acme/widgets"),
    ];
    for url in &urls {
        let forms: [&[&str]; 3] = [
            &["api", url],
            &["api", "-X", "GET", url, "--jq", ".name"],
            &["api", "--", url],
        ];
        for form in forms {
            for env in [&[][..], &[("GH_TOKEN", "caller-token")][..]] {
                // When: knives gets the call, with and without a caller token.
                let call = knives_gh_call(helper_dir.path(), &gitconfig, form, env);

                // Then: it is refused before any mint, in one line that
                // names https:// and no part of the URL.
                call.assert_refused(form, "https://");
                let stderr = call.stderr().to_ascii_lowercase();
                for part in [
                    "acme",
                    "widgets",
                    "someone",
                    "uploads",
                    "gist",
                    "localhost",
                    ".com",
                    ":80",
                ] {
                    assert!(!stderr.contains(part), "{form:?}: {stderr}");
                }
            }
        }
    }

    // Control: the https URL of the same host mints and runs.
    let https = format!("https://api.{host}/repos/acme/widgets");
    let call = knives_gh_call(helper_dir.path(), &gitconfig, &["api", &https], &[]);
    let log = call.assert_ran(&["api", &https]);
    assert!(log.contains("GH_TOKEN=tok-agent"), "{log}");

    // A plain http URL of any other host is refused too: gh 2.98 sends it
    // the caller's enterprise token in cleartext.
    let forge = ["api", "http://forge.example/api/v3/repos/acme/widgets"];
    for env in [&[][..], &[("GH_ENTERPRISE_TOKEN", "caller-token")][..]] {
        let call = knives_gh_call(helper_dir.path(), &gitconfig, &forge, env);
        call.assert_refused(&forge, "https://");
        assert!(!call.stderr().contains("forge"), "{}", call.stderr());
    }
}

#[test]
fn a_flag_before_api_with_a_plain_http_url_is_refused() {
    // Given: a helper that mints for profile agent, outside any checkout.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let host = concat!("github", ".com");
    let https = format!("https://api.{host}/repos/acme/widgets");
    let http = format!("http://api.{host}/repos/acme/widgets");
    let upper = format!("HTTP://api.{host}/repos/acme/widgets");
    // gh's command finder (cobra) skips these flags and runs `gh api`.
    let shapes: [&[&str]; 5] = [
        &["--help=false", "api"],
        &["-X", "GET", "api"],
        &["-XGET", "api"],
        &["--method=GET", "api"],
        &["-f", "a=1", "api"],
    ];
    for shape in shapes {
        for url in [http.as_str(), upper.as_str()] {
            // When: knives gets a gh api call with a flag before `api` and
            // a plain http URL.
            let call = [shape, &[url][..]].concat();
            let result = knives_gh_call(helper_dir.path(), &gitconfig, &call, &[]);

            // Then: it is refused before any mint, in one line that names
            // no argument.
            result.assert_refused(&call, "http://");
            assert!(!result.stderr().contains("acme"), "{call:?}");
        }

        // Control: the same call with an https URL runs, as on main.
        let call = [shape, &[https.as_str()][..]].concat();
        knives_gh_call(helper_dir.path(), &gitconfig, &call, &[]).assert_ran(&call);
    }
}

#[test]
fn a_call_main_routes_runs_whatever_its_flag_shape() {
    // Given: an agent's checkout of base/project, and calls main routes: a
    // flag value that starts with `-` and holds an R, a short-flag cluster
    // that holds -R, a placeholder in a full https URL's path, and a flag
    // before `search` or `api`.
    let scratch = tempfile::tempdir().expect("scratch");
    let host = concat!("github", ".com");
    let origin = format!("https://{host}/base/project.git");
    lab::git_repository(scratch.path(), &[("origin", &origin)]);
    let issues = format!("https://api.{host}/repos/{{owner}}/{{repo}}/issues");
    let commits = format!("https://api.{host}/repos/base/project/commits/{{branch}}");
    let cases: [(&[&str], &str); 7] = [
        (
            &["pr", "list", "-R", "o/r", "--search", "-inReview"],
            "tok-o",
        ),
        (
            &[
                "pr",
                "view",
                "1",
                "-R",
                "o/r",
                "--json",
                "title",
                "--template",
                "-PR {{.title}}",
            ],
            "tok-o",
        ),
        (&["pr", "list", "-dRbase/project"], "tok-base"),
        (&["api", &issues], "tok-base"),
        (&["api", &commits], "tok-base"),
        (&["-R", "o/r", "search", "issues", "foo"], "tok-o"),
        (&["-X", "GET", "api", "repos/base/project"], "tok-base"),
    ];
    let mut mismatches = Vec::new();
    for env in [&[][..], &[("KNIVES_GH_REQUIRE_TOKEN", "1")][..]] {
        for (arguments, token) in cases {
            // When: the agent runs the call.
            let (output, ran) = agent_gh(scratch.path(), arguments, env);

            // Then: gh runs with the token main routes the call to.
            let expected = format!("GH_TOKEN={token}");
            if !ran.as_deref().is_some_and(|ran| ran.contains(&expected)) {
                mismatches.push(format!(
                    "{arguments:?} {env:?}: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "{} of 14 calls did not run with main's token:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}

#[test]
fn a_call_with_flags_before_its_command_routes_as_the_command_first() {
    // Given: an agent session outside any checkout, with GH_REPO naming
    // sjawhar/legion, and calls whose flags come before `api` or `search`.
    // gh's command finder skips those flags, and cobra parses them as the
    // command's own, so each call is the same call with the command first.
    let scratch = tempfile::tempdir().expect("scratch");
    let gh_repo = ("GH_REPO", "sjawhar/legion");
    let cases: [(&[&str], &str); 6] = [
        (
            &["--help=false", "api", "repos/octocat/Hello-World"],
            "tok-octocat",
        ),
        (
            &["-X", "GET", "api", "repos/octocat/Hello-World"],
            "tok-octocat",
        ),
        (
            &[
                "--help=false",
                "search",
                "issues",
                "--owner",
                "octocat",
                "bug",
            ],
            "tok-octocat",
        ),
        // gh's built-in `co` alias after a flag is `pr checkout`, whose
        // selector URL names the repository.
        (
            &[
                "--help=false",
                "co",
                "https://github.com/octocat/Hello-World/pull/5",
            ],
            "tok-octocat",
        ),
        // Control: the endpoint names no owner, and a -R inside a template
        // value names none either, so GH_REPO routes the call.
        (
            &["--help=false", "api", "user", "--template", "-Rdecoy/x"],
            "tok-sjawhar",
        ),
        // Control: the command first, as before.
        (&["api", "repos/octocat/Hello-World"], "tok-octocat"),
    ];
    let mut mismatches = Vec::new();
    for env in [
        &[gh_repo][..],
        &[gh_repo, ("KNIVES_GH_REQUIRE_TOKEN", "1")][..],
    ] {
        for (arguments, token) in cases {
            // When: the agent runs the call.
            let (output, ran) = agent_gh(scratch.path(), arguments, env);

            // Then: gh runs with the token of the owner the command names.
            let expected = format!("GH_TOKEN={token}");
            if !ran.as_deref().is_some_and(|ran| ran.contains(&expected)) {
                mismatches.push(format!(
                    "{arguments:?} {env:?}: want {token}; ran {ran:?}; {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            // And: gh runs the caller's own words, with at most `--include`
            // right after `api`, where knives reads the response head.
            let words = ran
                .as_deref()
                .and_then(|ran| ran.rsplit_once("\nGH_TOKEN="))
                .map(|(words, _)| words.lines().collect::<Vec<_>>());
            let with_include = arguments.iter().position(|word| *word == "api").map(|at| {
                let mut words = arguments.to_vec();
                words.insert(at + 1, "--include");
                words
            });
            if words.as_deref() != Some(arguments) && words != with_include {
                mismatches.push(format!("{arguments:?} {env:?}: gh ran {words:?}"));
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "{} calls did not route as the command first:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}

#[test]
fn a_required_token_refuses_a_call_that_would_run_with_none() {
    // Given: outside any checkout, a helper that mints for profile agent,
    // and an empty git config in which no helper is named.
    let helper_dir = profile_app_token();
    let routed = token_config(helper_dir.path(), "agent");
    let empty = write_gitconfig(helper_dir.path(), "empty.gitconfig", "");
    let cases: [(Words<'_>, Vars<'_>, &Path); 10] = [
        // No target names a repository.
        (&["issue", "list", "--search", "FixtureWord"], &[], &routed),
        (&["api", "user"], &[], &routed),
        // The target's owner is no login.
        (&["pr", "list", "-R", "a:b/FixtureRepo"], &[], &routed),
        // No helper is named for the target.
        (&["pr", "list", "-R", "acme/FixtureRepo"], &[], &empty),
        // GH_TOKEN is set, but empty: knives routes nothing, and gh reads none.
        (
            &["pr", "list", "-R", "acme/FixtureRepo"],
            &[("GH_TOKEN", "")],
            &routed,
        ),
        // gh auth status checks a login on GitHub.
        (&["auth", "status"], &[], &routed),
        // `-h` is gh repo create's --homepage, not help.
        (
            &[
                "repo",
                "create",
                "FixtureRepo",
                "-h",
                "https://example.invalid",
            ],
            &[],
            &routed,
        ),
        (
            &[
                "repo",
                "-h",
                "https://example.invalid",
                "create",
                "FixtureRepo",
            ],
            &[],
            &routed,
        ),
        // `--help` is the value of issue list's -a, not help.
        (&["issue", "list", "-a", "--help"], &[], &routed),
        // gh's command finder takes `alias` as -X's value: this is gh pr list.
        (&["-X", "alias", "pr", "list"], &[], &routed),
    ];
    for (call, env, gitconfig) in cases {
        // When: the session requires a token.
        let mut required = env.to_vec();
        required.push(("KNIVES_GH_REQUIRE_TOKEN", "1"));
        let result = knives_gh_call(helper_dir.path(), gitconfig, call, &required);

        // Then: gh does not run, and one line says why.
        result.assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");

        // Control: without the variable, the same call runs with no token.
        let result = knives_gh_call(helper_dir.path(), gitconfig, call, env);
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=unset"), "{call:?}: {log}");
    }
}

#[test]
fn a_required_token_runs_local_calls_and_calls_with_a_token() {
    // Given: outside any checkout, a helper that mints for profile agent.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let required = ("KNIVES_GH_REQUIRE_TOKEN", "1");
    let caller = ("GH_TOKEN", "caller-token");
    let github_token = ("GITHUB_TOKEN", "caller-token");
    let cases: [(Words<'_>, Vars<'_>); 22] = [
        // Local commands, help, and gh auth commands that read local state.
        (&["alias", "list"], &[required]),
        (&["--version"], &[required]),
        (&["version"], &[required]),
        (&["help", "pr"], &[required]),
        (&["pr", "list", "--help"], &[required]),
        (&["pr", "list", "-h"], &[required]),
        (&["pr", "list", "-L", "5", "--help"], &[required]),
        (&["api", "--help"], &[required]),
        (&["repo", "view", "-h"], &[required]),
        (&["auth", "token"], &[required]),
        (&["auth", "git-credential", "get"], &[required]),
        // A token of the caller's.
        (&["auth", "status"], &[required, caller]),
        (&["api", "user"], &[required, caller]),
        (&["api", "user"], &[required, github_token]),
        (
            &["api", "user"],
            &[required, ("GH_TOKEN", ""), github_token],
        ),
        (
            &["api", "user", "-H", "Authorization: token fixture"],
            &[required],
        ),
        (
            &["issue", "list", "--search", "FixtureWord"],
            &[required, caller],
        ),
        // Not required.
        (&["api", "user"], &[("KNIVES_GH_REQUIRE_TOKEN", "0")]),
        (&["api", "user"], &[("KNIVES_GH_REQUIRE_TOKEN", "")]),
        (&["auth", "status"], &[]),
        // A routed call gets its App token.
        (&["pr", "list", "-R", "acme/widgets"], &[required]),
        (&["api", "repos/acme/widgets"], &[required]),
    ];
    for (call, env) in cases {
        // When: knives gets the call.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, env);

        // Then: gh runs.
        result.assert_ran(call);
    }
    for call in [
        &["pr", "list", "-R", "acme/widgets"][..],
        &["api", "repos/acme/widgets"][..],
    ] {
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &[required]);
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=tok-agent"), "{call:?}: {log}");
    }
}

#[test]
fn a_blank_token_or_helper_password_is_no_token() {
    // Given: outside any checkout, a helper that mints for profile agent,
    // and a second helper that answers a password of one space. gh takes
    // the first non-empty token variable, so a blank GH_TOKEN hides
    // GITHUB_TOKEN, and a blank token is no credential.
    let helper_dir = profile_app_token();
    let routed = token_config(helper_dir.path(), "agent");
    let blank_dir = tempfile::tempdir().expect("blank helper dir");
    let blank = blank_dir.path().join("gh-app-token");
    fs::write(
        &blank,
        "#!/bin/sh\ncat > /dev/null\nprintf 'password= \\n'\n",
    )
    .expect("write blank helper");
    fs::set_permissions(&blank, fs::Permissions::from_mode(0o755)).expect("chmod helper");
    let blank_config = token_config(blank_dir.path(), "agent");
    let cases: [(&Path, &Path, Words<'_>, Vars<'_>); 4] = [
        (
            helper_dir.path(),
            &routed,
            &["api", "user"],
            &[("GH_TOKEN", " ")],
        ),
        (
            helper_dir.path(),
            &routed,
            &["api", "user"],
            &[("GH_TOKEN", " "), ("GITHUB_TOKEN", "caller-token")],
        ),
        (
            helper_dir.path(),
            &routed,
            &["api", "--hostname=forge.example", "repos/acme/widgets"],
            &[("GH_ENTERPRISE_TOKEN", " \t")],
        ),
        (
            blank_dir.path(),
            &blank_config,
            &["pr", "list", "-R", "acme/widgets"],
            &[],
        ),
    ];
    for (dir, gitconfig, call, env) in cases {
        // When: the session requires a token.
        let mut required = env.to_vec();
        required.push(("KNIVES_GH_REQUIRE_TOKEN", "1"));
        let result = knives_gh_call(dir, gitconfig, call, &required);

        // Then: gh does not run, and one line says why.
        result.assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");
    }
}

#[test]
fn a_command_group_alone_asks_no_helper() {
    // Given: GH_REPO names a repository the helper refuses (quit=1, exit 1),
    // and calls that name a gh command group with no subcommand, which gh
    // answers with its help and no request.
    let refusing_dir = tempfile::tempdir().expect("refusing helper dir");
    let refusing = refusing_dir.path().join("gh-app-token");
    fs::write(
        &refusing,
        "#!/bin/sh\ncat > /dev/null\nprintf 'quit=1\\n'\necho 'gh-app-token: no App installation' >&2\nexit 1\n",
    )
    .expect("write refusing helper");
    fs::set_permissions(&refusing, fs::Permissions::from_mode(0o755)).expect("chmod helper");
    let gitconfig = token_config(refusing_dir.path(), "agent");
    for call in [
        &["pr"][..],
        &["issue"],
        &["repo"],
        &["search"],
        &["cs"],
        &["ext"],
        &["extensions"],
        &["rs"],
        &["at"],
        &["repo", "autolink"],
        &["repo", "deploy-key"],
        &["repo", "gitignore"],
        &["repo", "license"],
    ] {
        for required in [&[][..], &[("KNIVES_GH_REQUIRE_TOKEN", "1")][..]] {
            let mut env = vec![("GH_REPO", "uncovered/project")];
            env.extend_from_slice(required);

            // When: knives gets the call.
            let result = knives_gh_call(refusing_dir.path(), &gitconfig, call, &env);

            // Then: gh runs, with no token.
            let log = result.assert_ran(call);
            assert!(log.contains("GH_TOKEN=unset"), "{call:?} {env:?}: {log}");
        }
    }

    // Control: a subcommand asks the helper, which refuses.
    let call = ["pr", "list"];
    let env = [("GH_REPO", "uncovered/project")];
    let result = knives_gh_call(refusing_dir.path(), &gitconfig, &call, &env);
    assert_ne!(result.output.status.code(), Some(0), "{}", result.stderr());
    assert_eq!(result.gh, None, "gh ran");
}

#[test]
fn the_helper_after_the_last_reset_is_the_one_knives_asks() {
    // Given: outside any checkout, git config in which an earlier helper of
    // the exact key is reset, and the layout this repository's users ship:
    // other keys reset before the exact key's own reset.
    let helper_dir = profile_app_token();
    let host = concat!("github", ".com");
    let ours = format!("[credential \"https://{host}/\"]\n");
    let layouts = [
        format!(
            "{ours}\thelper = !gh-app-token oldprofile\n\thelper =\n\thelper = !gh-app-token agent\n"
        ),
        format!(
            "[credential \"https://{host}\"]\n\thelper =\n\thelper = !gh auth git-credential\n\
             [credential \"https://gist.{host}\"]\n\thelper =\n\thelper = !gh auth git-credential\n\
             [credential]\n\thelper =\n\thelper = !gh-app-token human\n\tuseHttpPath = true\n\
             {ours}\thelper =\n\thelper = !gh-app-token agent\n"
        ),
    ];
    for (index, layout) in layouts.iter().enumerate() {
        let gitconfig = write_gitconfig(helper_dir.path(), &format!("layout{index}"), layout);
        let call = ["pr", "list", "-R", "acme/widgets"];

        // When: knives routes a call for acme.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, &call, &[]);

        // Then: it asks the helper git would run, profile agent, alone.
        let log = result.assert_ran(&call);
        assert!(log.contains("GH_TOKEN=tok-agent"), "{layout}: {log}");
        assert_eq!(result.profiles.as_deref(), Some("agent\n"), "{layout}");
    }
}

#[test]
fn knives_reads_the_helper_git_reads_whatever_git_config_names() {
    // Given: global git config whose helper is profile agent, and GIT_CONFIG
    // naming a second file whose helper is profile human. GIT_CONFIG steers
    // the git config command alone; git's credential operation reads the
    // global file.
    let helper_dir = profile_app_token();
    let host = concat!("github", ".com");
    let ours = format!("[credential \"https://{host}/\"]\n\thelper =\n");
    let gitconfig = write_gitconfig(
        helper_dir.path(),
        "global",
        &format!("{ours}\thelper = !gh-app-token agent\n"),
    );
    let other = write_gitconfig(
        helper_dir.path(),
        "other",
        &format!("{ours}\thelper = !gh-app-token human\n"),
    );
    let other = other.to_str().expect("UTF-8 scratch path");
    let call = ["pr", "list", "-R", "acme/widgets"];

    // When: knives routes a call for acme.
    let result = knives_gh_call(
        helper_dir.path(),
        &gitconfig,
        &call,
        &[("GIT_CONFIG", other)],
    );

    // Then: it asks the helper git would run, profile agent.
    let log = result.assert_ran(&call);
    assert!(log.contains("GH_TOKEN=tok-agent"), "{log}");
    assert_eq!(result.profiles.as_deref(), Some("agent\n"));
}

#[test]
fn a_helper_knives_cannot_be_sure_git_runs_mints_nothing() {
    // Given: outside any checkout, git config in which another helper key,
    // whose URL may or may not match, resets or names gh-app-token where it
    // counts, a generic helper resets or names one after ours, an entry has
    // no value (git dies on it), or the exact key is only reset.
    let helper_dir = profile_app_token();
    let host = concat!("github", ".com");
    let ours =
        format!("[credential \"https://{host}/\"]\n\thelper =\n\thelper = !gh-app-token agent\n");
    let layouts = [
        format!("{ours}[credential \"https://{host}\"]\n\thelper =\n"),
        format!("{ours}[credential \"https://*.com\"]\n\thelper = !gh-app-token human\n"),
        format!("{ours}[credential]\n\thelper =\n"),
        format!("{ours}[credential]\n\thelper = !gh-app-token human\n"),
        format!(
            "[credential \"https://{host}\"]\n\thelper = !gh-app-token human\n\
             [credential \"https://{host}/\"]\n\thelper = !gh-app-token agent\n"
        ),
        format!("[credential]\n\thelper\n{ours}"),
        format!("[credential \"https://{host}/\"]\n\thelper = !gh-app-token human\n\thelper =\n"),
        // An empty subsection is a key for every URL.
        format!("{ours}[credential \"\"]\n\thelper =\n\thelper = !gh-app-token human\n"),
        format!("{ours}[credential \"\"]\n\thelper\n"),
        // git's shell reads the profile word otherwise than as written.
        format!("[credential \"https://{host}/\"]\n\thelper =\n\thelper = !gh-app-token 'agent'\n"),
        format!("[credential \"https://{host}/\"]\n\thelper =\n\thelper = !gh-app-token  agent\n"),
        format!(
            "[credential \"https://{host}/\"]\n\thelper =\n\thelper = !gh-app-token $PROFILE\n"
        ),
        format!(
            "[credential \"https://{host}/\"]\n\thelper =\n\thelper = !gh-app-token agent extra\n"
        ),
        // git runs a helper before ours first, and its answer wins.
        format!(
            "[credential \"https://{host}/\"]\n\thelper =\n\thelper = !early\n\thelper = !gh-app-token agent\n"
        ),
        format!(
            "[credential \"https://{host}/\"]\n\thelper =\n[credential]\n\thelper = cache\n\
             [credential \"https://{host}/\"]\n\thelper = !gh-app-token agent\n"
        ),
    ];
    for (index, layout) in layouts.iter().enumerate() {
        let gitconfig = write_gitconfig(helper_dir.path(), &format!("unsure{index}"), layout);
        let call = ["pr", "list", "-R", "acme/widgets"];

        // When: knives routes a call for acme.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, &call, &[]);

        // Then: it mints nothing, and gh runs on no token of knives'.
        let log = result.assert_ran(&call);
        assert!(log.contains("GH_TOKEN=unset"), "{layout}: {log}");
        assert_eq!(result.profiles, None, "{layout}");

        // When: the session requires a token, the call is refused.
        let result = knives_gh_call(
            helper_dir.path(),
            &gitconfig,
            &call,
            &[("KNIVES_GH_REQUIRE_TOKEN", "1")],
        );
        result.assert_refused(&call, "KNIVES_GH_REQUIRE_TOKEN");
    }
}

#[test]
fn a_relative_endpoint_placeholder_routes_by_the_base_repository() {
    // Given: a helper that mints for profile agent, outside any checkout.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");

    // When and then: in a relative endpoint, `{owner}` and `:owner` are
    // gh's base repository's owner, which GH_REPO names; another
    // placeholder in the owner's place names an owner knives cannot know.
    let gh_repo = [("GH_REPO", "acme/widgets")];
    for call in [
        &["api", "repos/{owner}/{repo}/pulls"][..],
        &["api", "repos/:owner/:repo/pulls"],
    ] {
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &gh_repo);
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=tok-agent"), "{call:?}: {log}");
    }
    let call = ["api", "repos/{repo}/x/pulls"];
    let result = knives_gh_call(helper_dir.path(), &gitconfig, &call, &gh_repo);
    let log = result.assert_ran(&call);
    assert!(log.contains("GH_TOKEN=unset"), "{log}");
    assert_eq!(result.profiles, None);
}

#[test]
fn a_call_gh_sends_to_github_localhost_over_plain_http_is_refused() {
    // Given: gh 2.98 reaches `github.localhost`'s API over plain http
    // (`internal/ghinstance/host.go` `RESTPrefix`, `GraphQLEndpoint`), and
    // calls that name that host by --hostname, GH_HOST, a repository or a
    // selector URL.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let cases: [(Words<'_>, Vars<'_>); 6] = [
        (
            &["api", "--hostname=github.localhost", "repos/acme/widgets"],
            &[],
        ),
        (
            &[
                "api",
                "--hostname",
                "GITHUB.LOCALHOST",
                "repos/acme/widgets",
            ],
            &[],
        ),
        (
            &["api", "repos/acme/widgets"],
            &[("GH_HOST", "github.localhost")],
        ),
        (&["pr", "list", "-R", "github.localhost/acme/widgets"], &[]),
        (
            &["pr", "list", "-R", "acme/widgets"],
            &[("GH_HOST", "github.localhost")],
        ),
        (
            &["pr", "view", "https://github.localhost/acme/widgets/pull/1"],
            &[],
        ),
    ];
    for (call, env) in cases {
        for caller in [&[][..], &[("GH_TOKEN", "caller-token")][..]] {
            // When: knives gets the call, with and without a caller token.
            let mut vars = env.to_vec();
            vars.extend_from_slice(caller);
            let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);

            // Then: it is refused before any mint.
            result.assert_refused(call, "plain http");
        }
    }

    // Control: a call gh answers without GitHub sends nothing to that host,
    // and runs with GH_HOST naming it.
    let local: [Words<'_>; 3] = [&["version"], &["pr", "list", "--help"], &["api", "--help"]];
    for call in local {
        let result = knives_gh_call(
            helper_dir.path(),
            &gitconfig,
            call,
            &[("GH_HOST", "github.localhost")],
        );
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=unset"), "{call:?}: {log}");
    }
}

#[test]
fn a_call_that_names_github_localhost_is_refused() {
    // Given: calls that name github.localhost, whose API gh 2.98 reaches
    // over plain http, by a path knives does not follow as gh does: a lone
    // `-` endpoint, a cluster after a `--` that is a flag's value, a
    // repository host with `www.` (gh drops it), a fork's source, GH_HOST
    // beside a repository of GitHub's own host, gh's `co` alias, and the
    // host in another case.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let host = concat!("github", ".com");
    let github = format!("{host}/acme/widgets");
    let gh_host = [("GH_HOST", "github.localhost")];
    let both = [
        ("GH_HOST", "github.localhost"),
        ("GH_REPO", github.as_str()),
    ];
    let cases: [(Words<'_>, Vars<'_>); 10] = [
        (
            &["api", "-", "--hostname", "github.localhost"],
            &[("GH_REPO", "acme/widgets")],
        ),
        (
            &["pr", "list", "-R", "www.github.localhost/acme/widgets"],
            &[],
        ),
        (
            &["repo", "view", "https://www.github.localhost/acme/widgets"],
            &[],
        ),
        (
            &[
                "repo",
                "fork",
                "github.localhost/acme/widgets",
                "--org",
                "other",
            ],
            &[],
        ),
        (&["search", "issues", "-R", &github], &gh_host),
        (&["search", "repos", "--owner", "acme"], &both),
        (&["repo", "list", "acme"], &both),
        (&["status"], &both),
        (
            &["co", "https://github.localhost/acme/widgets/pull/1"],
            &[("GH_REPO", "checkout/repo")],
        ),
        (&["pr", "list", "-R", "GitHub.Localhost/acme/widgets"], &[]),
    ];
    for (call, env) in cases {
        for caller in [&[][..], &[("GH_TOKEN", "caller-token")][..]] {
            // When: knives gets the call, with and without a caller token.
            let mut vars = env.to_vec();
            vars.extend_from_slice(caller);
            let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);

            // Then: it is refused before any mint.
            result.assert_refused(call, "gh does not run");
        }
    }
}

#[test]
fn a_call_that_mentions_github_localhost_only_as_text_runs() {
    // Given: calls to acme/widgets on GitHub whose search term or template
    // holds the text github.localhost, which names no host gh sends the call
    // to, and a helper that mints for profile agent.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let cases: [Words<'_>; 2] = [
        &[
            "pr",
            "list",
            "--search",
            "is:open github.localhost",
            "-R",
            "acme/widgets",
        ],
        &[
            "api",
            "repos/acme/widgets",
            "--template",
            "github.localhost",
        ],
    ];
    for call in cases {
        for env in [&[][..], &[("KNIVES_GH_REQUIRE_TOKEN", "1")][..]] {
            // When: knives gets the call, with and without a required token.
            let result = knives_gh_call(helper_dir.path(), &gitconfig, call, env);

            // Then: gh runs on the App token, as it does without the text.
            let log = result.assert_ran(call);
            assert!(log.contains("GH_TOKEN=tok-agent"), "{call:?}: {log}");
        }
    }
}

#[test]
fn a_call_to_a_subdomain_of_github_localhost_is_refused() {
    // Given: gh 2.98 normalizes a repository's or GH_HOST's host in the
    // github.localhost family to github.localhost, whose API it reaches over
    // plain http, and a helper that mints for profile agent.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let subdomain_env = [
        ("GH_HOST", "x.github.localhost"),
        ("GH_REPO", "acme/widgets"),
    ];
    let cases: [(Words<'_>, Vars<'_>); 10] = [
        (
            &["pr", "list", "-R", "x.github.localhost/acme/widgets"],
            &[],
        ),
        (
            &["issue", "list", "-R", "api.github.localhost/acme/widgets"],
            &[],
        ),
        (&["repo", "view", "x.github.localhost/acme/widgets"], &[]),
        (
            &[
                "repo",
                "fork",
                "x.github.localhost/acme/widgets",
                "--org",
                "other",
            ],
            &[],
        ),
        (
            &["pr", "list", "-R", "a.b.github.localhost/acme/widgets"],
            &[],
        ),
        (&["pr", "list"], &subdomain_env),
        (&["status"], &subdomain_env),
        (&["search", "issues", "-R", "acme/widgets"], &subdomain_env),
        (
            &[
                "api",
                "--hostname",
                "x.github.localhost",
                "repos/acme/widgets",
            ],
            &[],
        ),
        (
            &["api", "repos/acme/widgets"],
            &[("GH_HOST", "X.GitHub.LocalHost")],
        ),
    ];
    for (call, env) in cases {
        for caller in [&[][..], &[("GH_TOKEN", "caller-token")][..]] {
            // When: knives gets the call, with and without a caller token.
            let mut vars = env.to_vec();
            vars.extend_from_slice(caller);
            let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);

            // Then: it is refused before any mint.
            result.assert_refused(call, "gh does not run");
        }
    }
}

#[test]
fn gh_s_hosts_file_or_a_checkout_remote_naming_github_localhost_refuses_the_call() {
    // Given: gh's hosts.yml naming github.localhost, block or flow style,
    // beside github.com, and a helper that mints for profile agent.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let host = concat!("github", ".com");
    for hosts in [
        format!("{host}: {{}}\ngithub.localhost: {{}}\n"),
        "{github.localhost: {user: fixture}}\n".to_owned(),
        format!("{host}:\n    user: fixture\nx.GitHub.localhost:\n    user: fixture\n"),
    ] {
        let config = tempfile::tempdir().expect("gh config dir");
        fs::write(config.path().join("config.yml"), "version: 1\n").expect("config.yml");
        fs::write(config.path().join("hosts.yml"), &hosts).expect("hosts.yml");
        let config_dir = config.path().to_str().expect("UTF-8 path");
        for (call, caller) in [
            (&["auth", "status"][..], &[("GH_TOKEN", "caller-token")][..]),
            (&["api", "repos/acme/widgets"], &[]),
        ] {
            let mut vars = vec![("GH_CONFIG_DIR", config_dir)];
            vars.extend_from_slice(caller);

            // When: knives gets a call that reaches GitHub.
            let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);

            // Then: it is refused before any mint.
            result.assert_refused(call, "gh does not run");
        }
    }

    // Given: a checkout whose remote names github.localhost.
    let scratch = tempfile::tempdir().expect("scratch");
    let work = scratch.path().join("work");
    lab::git_repository(
        &work,
        &[
            ("origin", "https://github.localhost/acme/widgets.git"),
            ("upstream", &format!("https://{host}/acme/widgets.git")),
        ],
    );
    let (dir, log) = fake_gh();
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "pr", "list", "-R", "acme/widgets"])
        .current_dir(&work)
        .env_remove("GH_REPO")
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run knives gh");

    // Then: a call from it that reaches GitHub is refused.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(!log.exists(), "gh ran");
    assert!(stderr.contains("gh does not run"), "{stderr}");

    // Control: a local call from it runs.
    let output = knives_cmd(helper_dir.path())
        .args(["gh", "--", "pr", "list", "--help"])
        .current_dir(&work)
        .env("KNIVES_REAL_GH", dir.path().join("gh"))
        .env("FAKE_GH_LOG", &log)
        .env("PATH", helper_path(helper_dir.path()))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .output()
        .expect("run knives gh");
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn a_call_to_a_host_gh_sends_no_gh_token_mints_nothing() {
    // Given: calls gh sends to a host it reads no GH_TOKEN for: another
    // host by --hostname or GH_HOST; or GitHub's API host with a port or a
    // trailing dot, where gh 2.98's token lookup keeps the port
    // (`api/http_client.go` `getHost`) and gh 2.106 drops it
    // (`getHostname`) but finds no caller token here. A helper that mints
    // for profile agent, and one that refuses every owner.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let refusing = refusing_app_token();
    let refusing_config = token_config(refusing.path(), "agent");
    let host = concat!("github", ".com");
    let port = format!("https://api.{host}:443/repos/acme/widgets");
    let dot = format!("https://api.{host}./repos/acme/widgets");
    let other_host: [(Words<'_>, Vars<'_>); 2] = [
        (
            &["api", "--hostname=forge.example", "repos/acme/widgets"],
            &[],
        ),
        (
            &["pr", "list", "-R", "acme/widgets"],
            &[("GH_HOST", "forge.example")],
        ),
    ];
    let api_host: [(Words<'_>, Vars<'_>); 2] = [(&["api", &port], &[]), (&["api", &dot], &[])];
    for (call, env) in other_host.iter().chain(&api_host) {
        // When: the session does not require a token.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, env);

        // Then: knives mints nothing, and gh runs on its own auth.
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=unset"), "{call:?}: {log}");
        assert_eq!(result.profiles, None, "{call:?}");

        // And: so does an agent session that requires no token, also where
        // the caller brings an enterprise token and the helper refuses every
        // owner: knives asks it nothing, so its refusal stops nothing, and
        // gh runs on the caller's enterprise token.
        let call_log = refusing.path().join("calls");
        let mut agent = env.to_vec();
        agent.extend([
            AGENT_SESSION,
            (
                "KNIVES_GH_CALL_LOG_DIR",
                call_log.to_str().expect("UTF-8 path"),
            ),
            ("GH_ENTERPRISE_TOKEN", "caller-token"),
        ]);
        let result = knives_gh_call(refusing.path(), &refusing_config, call, &agent);
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=unset"), "{call:?}: {log}");
        assert!(
            log.contains("GH_ENTERPRISE_TOKEN=caller-token"),
            "{call:?}: {log}"
        );
        assert_eq!(result.profiles, None, "{call:?}: agent session");

        // When: the session requires a token, the call is refused.
        let mut required = env.to_vec();
        required.push(("KNIVES_GH_REQUIRE_TOKEN", "1"));
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &required);
        result.assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");
    }

    // Control: a token gh reads for the other host runs the call.
    for (call, env) in other_host {
        let mut vars = env.to_vec();
        vars.extend([
            ("KNIVES_GH_REQUIRE_TOKEN", "1"),
            ("GH_ENTERPRISE_TOKEN", "caller-token"),
        ]);
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);
        result.assert_ran(call);
        assert_eq!(result.profiles, None, "{call:?}");
    }

    // Control: the refusing helper does refuse, and stops a call gh sends
    // to github.com in the same agent session.
    let call_log = refusing.path().join("calls");
    let agent = [
        AGENT_SESSION,
        (
            "KNIVES_GH_CALL_LOG_DIR",
            call_log.to_str().expect("UTF-8 path"),
        ),
        ("GH_ENTERPRISE_TOKEN", "caller-token"),
    ];
    let call = ["api", "repos/acme/widgets"];
    let result = knives_gh_call(refusing.path(), &refusing_config, &call, &agent);
    assert_eq!(result.output.status.code(), Some(1), "{}", result.stderr());
    assert_eq!(result.gh, None, "gh ran past the helper's refusal");
    assert_eq!(result.profiles.as_deref(), Some("agent\n"));
    assert!(
        result
            .stderr()
            .contains("fixture helper refuses this owner"),
        "{}",
        result.stderr()
    );
}

#[test]
fn a_call_gh_sends_off_github_mints_nothing() {
    // Given: calls whose effective host is not github.com: by --hostname,
    // also before the command, GH_HOST, a repository's or selector's host, a
    // fork's source, or a search's GH_HOST; and a helper that mints for
    // profile agent.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let host = concat!("github", ".com");
    let ghe_selector = "https://acme.ghe.com/acme/widgets/pull/1";
    let github_repo = format!("{host}/acme/widgets");
    let call_log = helper_dir.path().join("calls");
    let agent = [
        AGENT_SESSION,
        (
            "KNIVES_GH_CALL_LOG_DIR",
            call_log.to_str().expect("UTF-8 path"),
        ),
    ];
    let cases: [(Words<'_>, Vars<'_>, &str); 7] = [
        (
            &["api", "--hostname", "acme.ghe.com", "repos/acme/widgets"],
            &[],
            "GH_TOKEN",
        ),
        (
            &["--hostname", "acme.ghe.com", "api", "repos/acme/widgets"],
            &[],
            "GH_TOKEN",
        ),
        (
            &["api", "repos/acme/widgets"],
            &[("GH_HOST", "acme.ghe.com")],
            "GH_TOKEN",
        ),
        (
            &["pr", "list", "-R", "acme.ghe.com/acme/widgets"],
            &[],
            "GH_TOKEN",
        ),
        (
            &["co", ghe_selector],
            &[("GH_REPO", "checkout/repo")],
            "GH_TOKEN",
        ),
        (
            &[
                "repo",
                "fork",
                "forge.example/acme/widgets",
                "--org",
                "other",
            ],
            &[],
            "GH_ENTERPRISE_TOKEN",
        ),
        (
            &["search", "issues", "-R", &github_repo],
            &[("GH_HOST", "forge.example")],
            "GH_ENTERPRISE_TOKEN",
        ),
    ];
    let required = ("KNIVES_GH_REQUIRE_TOKEN", "1");
    for (call, env, credential) in cases {
        // When: knives gets the call.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, env);

        // Then: it runs on no token knives minted.
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=unset"), "{call:?}: {log}");
        assert_eq!(result.profiles, None, "{call:?}");

        // And: so does an agent session that requires no token (7.9.5
        // minted there, and gh sent the token on to a *.ghe.com host).
        let mut vars = env.to_vec();
        vars.extend(agent);
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=unset"), "{call:?}: {log}");
        assert_eq!(result.profiles, None, "{call:?}: agent session");

        // And: a session that requires a token refuses it, unless the
        // caller passes a credential gh sends to that host.
        let mut vars = env.to_vec();
        vars.push(required);
        knives_gh_call(helper_dir.path(), &gitconfig, call, &vars)
            .assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");
        vars.push((credential, "caller-token"));
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);
        result.assert_ran(call);
        assert_eq!(result.profiles, None, "{call:?}");
    }

    // Controls: a call gh sends to github.com mints, whatever filter or
    // API host name it carries.
    let api_host = format!("api.{host}");
    let controls: [(Words<'_>, Vars<'_>); 3] = [
        (&["api", "--hostname", &api_host, "repos/acme/widgets"], &[]),
        (
            &["search", "issues", "-R", "forge.example/acme/widgets"],
            &[("GH_ENTERPRISE_TOKEN", "caller-token")],
        ),
        (&["pr", "list", "-R", "acme/widgets"], &[]),
    ];
    for (call, env) in controls {
        let mut vars = env.to_vec();
        vars.push(required);
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=tok-agent"), "{call:?}: {log}");
    }
}

#[test]
fn a_host_that_is_no_hostname_mints_nothing() {
    // Given: GH_HOST naming acme.ghe.com, a helper that mints for profile
    // agent, and hosts that end in `.github.com` after a `?`: gh forms
    // `https://api.acme.ghe.com?x=.github.com/…`, sends it to
    // api.acme.ghe.com, and sends GH_TOKEN there.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let host = concat!("github", ".com");
    let spoofed = format!("acme.ghe.com?x=.{host}");
    let flag = format!("--hostname={spoofed}");
    let ghe = [("GH_HOST", "acme.ghe.com")];
    let spoofed_env = [("GH_HOST", spoofed.as_str())];
    let cases: [(Words<'_>, Vars<'_>); 3] = [
        (&[&flag, "api", "repos/acme/widgets"], &ghe),
        (&["api", &flag, "repos/acme/widgets"], &ghe),
        (&["api", "repos/acme/widgets"], &spoofed_env),
    ];
    let call_log = helper_dir.path().join("calls");
    let agent = [
        AGENT_SESSION,
        (
            "KNIVES_GH_CALL_LOG_DIR",
            call_log.to_str().expect("UTF-8 path"),
        ),
    ];
    let required = ("KNIVES_GH_REQUIRE_TOKEN", "1");
    for (call, env) in cases {
        // When: the session requires a token, with no token of the caller's
        // or with a GH_TOKEN of the caller's.
        let mut vars = env.to_vec();
        vars.push(required);
        // Then: knives mints nothing and gh does not run.
        knives_gh_call(helper_dir.path(), &gitconfig, call, &vars)
            .assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");
        vars.push(("GH_TOKEN", "tok-caller-fixture"));
        knives_gh_call(helper_dir.path(), &gitconfig, call, &vars)
            .assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");

        // And: an agent session that requires no token runs gh on no token
        // knives minted.
        let mut vars = env.to_vec();
        vars.extend(agent);
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=unset"), "{call:?}: {log}");
        assert_eq!(result.profiles, None, "{call:?}: agent session");
    }

    // Control: `--hostname github.com`, leading or after `api`, mints.
    let mut vars = ghe.to_vec();
    vars.push(required);
    for call in [
        &["--hostname", host, "api", "repos/acme/widgets"][..],
        &["api", "--hostname", host, "repos/acme/widgets"],
    ] {
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=tok-agent"), "{call:?}: {log}");
    }
}

/// Asserts that `knives gh -- <call>`, as [`agent_gh`] runs it, was refused
/// before gh ran, for a session that requires a token.
fn assert_agent_call_refused(cwd: &Path, call: &[&str], env: &[(&str, &str)]) {
    let (output, ran) = agent_gh(cwd, call, env);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{call:?}: {ran:?} {stderr}");
    assert_eq!(ran, None, "{call:?}: gh ran; {stderr}");
    assert!(
        stderr.contains("KNIVES_GH_REQUIRE_TOKEN"),
        "{call:?}: {stderr}"
    );
}

/// Asserts that `knives gh -- <call>`, as [`agent_gh`] runs it, ran gh with
/// the token the helper mints for `owner`.
fn assert_agent_call_routes_to(cwd: &Path, call: &[&str], env: &[(&str, &str)], owner: &str) {
    let (output, ran) = agent_gh(cwd, call, env);
    let expected = format!("GH_TOKEN=tok-{owner}");
    assert!(
        ran.as_deref().is_some_and(|ran| ran.contains(&expected)),
        "{call:?}: want {expected}; ran {ran:?}; {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn an_escaped_selector_url_routes_as_gh_reads_it() {
    // Given: an agent session outside any checkout that requires a token,
    // GH_REPO naming sjawhar/legion, and checkout selector URLs whose path
    // gh matches percent-decoded (Go's url.Parse, then URL.Path).
    let scratch = tempfile::tempdir().expect("scratch");
    let env = [
        ("GH_REPO", "sjawhar/legion"),
        ("KNIVES_GH_REQUIRE_TOKEN", "1"),
    ];
    let host = concat!("github", ".com");
    let enterprise = "https://acme.ghe.com/octocat/Hello-World/%70ull/5";
    let public = format!("https://{host}/%6Fctocat/Hello-World/pull/5");
    for call in [&["--help=false", "co", enterprise][..], &["co", enterprise]] {
        // When/Then: a pull request of acme.ghe.com mints nothing and is
        // refused.
        assert_agent_call_refused(scratch.path(), call, &env);
    }
    for call in [
        &["--help=false", "co", public.as_str()][..],
        &["co", public.as_str()],
    ] {
        // When/Then: an escaped owner on github.com routes to that owner.
        assert_agent_call_routes_to(scratch.path(), call, &env, "octocat");
    }
}

#[test]
fn a_clustered_repo_flags_value_does_not_hide_the_selector() {
    // Given: the same session; pflag reads `-fR acme/widgets` as `-f -R
    // acme/widgets`, so the URL after it is gh pr checkout's selector.
    let scratch = tempfile::tempdir().expect("scratch");
    let env = [
        ("GH_REPO", "sjawhar/legion"),
        ("KNIVES_GH_REQUIRE_TOKEN", "1"),
    ];
    let host = concat!("github", ".com");
    let enterprise = "https://acme.ghe.com/octocat/Hello-World/pull/5";
    let public = format!("https://{host}/octocat/Hello-World/pull/5");
    for call in [
        &["--help=false", "co", "-fR", "acme/widgets", enterprise][..],
        &["co", "-fR", "acme/widgets", enterprise],
        &["-fRacme/widgets", "co", enterprise],
    ] {
        // When/Then: a pull request of acme.ghe.com mints nothing and is
        // refused.
        assert_agent_call_refused(scratch.path(), call, &env);
    }
    for call in [
        &["--help=false", "co", "-fR", "acme/widgets", public.as_str()][..],
        &["co", "-fR", "acme/widgets", public.as_str()],
    ] {
        // When/Then: a selector on github.com routes to its owner.
        assert_agent_call_routes_to(scratch.path(), call, &env, "octocat");
    }
    // And: a clustered -R is still no source of the target, as before.
    assert_agent_call_routes_to(
        scratch.path(),
        &["co", "-fR", "acme/widgets", "5"],
        &env,
        "sjawhar",
    );
}

#[test]
fn a_callers_token_on_an_api_url_with_a_port_runs_gh() {
    // Given: a session that requires a token, a helper that mints for
    // profile agent, and full API URLs with a port. gh 2.106 drops the port
    // before it picks a token (`api/http_client.go` `getHostname`) and sends
    // the caller's GH_TOKEN; gh 2.98 keeps it. knives mints nothing there.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let host = concat!("github", ".com");
    let required = ("KNIVES_GH_REQUIRE_TOKEN", "1");
    for url in [
        "https://api.acme.ghe.com:443/repos/acme/widgets".to_owned(),
        format!("https://api.{host}:443/repos/acme/widgets"),
    ] {
        for call in [
            &["-XGET", "api", url.as_str()][..],
            &["api", "-XGET", url.as_str()],
        ] {
            // When: the caller brings GH_TOKEN.
            let vars = [required, ("GH_TOKEN", "tok-caller-fixture")];
            let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);

            // Then: gh runs with the caller's token, and knives mints none.
            let log = result.assert_ran(call);
            assert!(
                log.contains("GH_TOKEN=tok-caller-fixture"),
                "{call:?}: {log}"
            );
            assert_eq!(result.profiles, None, "{call:?}");

            // Control: an empty GH_TOKEN carries no token, so the call is
            // refused.
            let vars = [required, ("GH_TOKEN", "")];
            knives_gh_call(helper_dir.path(), &gitconfig, call, &vars)
                .assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");
        }
    }
}

#[test]
fn an_empty_basic_credential_is_no_token() {
    // Given: Authorization headers whose Basic credential encodes `:`, an
    // empty user and password, and a caller token gh does not send there.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    for header in [
        "Authorization: Basic Og==",
        "Authorization: basic Og",
        "Authorization: Basic Og=",
        "Authorization: Basic",
    ] {
        let call = ["api", "user", "-H", header];
        let env = [
            ("KNIVES_GH_REQUIRE_TOKEN", "1"),
            ("GH_ENTERPRISE_TOKEN", "caller-token"),
        ];

        // When: the session requires a token.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, &call, &env);

        // Then: gh does not run.
        result.assert_refused(&call, "KNIVES_GH_REQUIRE_TOKEN");
    }

    // Control: a Basic credential that holds a user runs.
    let call = ["api", "user", "-H", "Authorization: Basic dXNlcjpwYXNz"];
    let env = [("KNIVES_GH_REQUIRE_TOKEN", "1")];
    knives_gh_call(helper_dir.path(), &gitconfig, &call, &env).assert_ran(&call);
}

#[test]
fn a_double_dash_that_is_a_flags_value_ends_no_flag_scan() {
    // Given: calls in which `-p` (gh api) or `-a` (gh pr list) takes `--`
    // as its value, so gh reads the words after it as flags too.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let required = ("KNIVES_GH_REQUIRE_TOKEN", "1");
    let caller = ("GH_TOKEN", "caller-token");
    let refused: [(Words<'_>, Vars<'_>); 2] = [
        // `--help=false` clears help: gh sends the request.
        (
            &["api", "user", "--help", "-p", "--", "--help=false"],
            &[required],
        ),
        // The host is forge.example, which gets no GH_TOKEN.
        (
            &["api", "-p", "--", "--hostname=forge.example", "user"],
            &[required, caller],
        ),
    ];
    for (call, env) in refused {
        // When: the session requires a token.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, env);

        // Then: the call is refused.
        result.assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");
    }
    // gh lists acme/widgets' pull requests: knives routes it to acme's App.
    let call = [
        "pr",
        "list",
        "--help",
        "-a",
        "--",
        "--help=false",
        "-R",
        "acme/widgets",
    ];
    let result = knives_gh_call(helper_dir.path(), &gitconfig, &call, &[required]);
    let log = result.assert_ran(&call);
    assert!(log.contains("GH_TOKEN=tok-agent"), "{log}");
    assert_eq!(result.profiles.as_deref(), Some("agent\n"));

    // Controls: help alone is local, and a caller token for GitHub runs.
    let controls: [(Words<'_>, Vars<'_>); 2] = [
        (&["api", "user", "--help"], &[required]),
        (&["api", "user", "-p", "x"], &[required, caller]),
    ];
    for (call, env) in controls {
        knives_gh_call(helper_dir.path(), &gitconfig, call, env).assert_ran(call);
    }
}

#[test]
fn a_help_flag_cleared_anywhere_in_the_call_is_no_help() {
    // Given: calls in which a flag takes `--` as its value twice, so gh
    // reads the `--help=false` after them as a flag and sends the request.
    let helper_dir = profile_app_token();
    let routed = token_config(helper_dir.path(), "agent");
    let empty = write_gitconfig(helper_dir.path(), "empty.gitconfig", "");
    let required = ("KNIVES_GH_REQUIRE_TOKEN", "1");
    let api: Words<'_> = &[
        "api",
        "user",
        "--help",
        "-p",
        "--",
        "-p",
        "--",
        "--help=false",
    ];
    let pr: Words<'_> = &[
        "pr",
        "list",
        "--help",
        "-a",
        "--",
        "-a",
        "--",
        "--help=false",
        "-R",
        "acme/widgets",
    ];
    for call in [api, pr] {
        // When: the session requires a token, and no helper gives one.
        let result = knives_gh_call(helper_dir.path(), &empty, call, &[required]);

        // Then: the call is refused, not run with no token.
        result.assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");
    }

    // And: with a helper, the pr list call runs on its App token.
    let result = knives_gh_call(helper_dir.path(), &routed, pr, &[required]);
    let log = result.assert_ran(pr);
    assert!(log.contains("GH_TOKEN=tok-agent"), "{log}");

    // And: with a caller token, the call that names github.localhost is
    // refused, as gh sends that token there over plain http.
    let call = [api, &["--hostname=github.localhost"]].concat();
    let result = knives_gh_call(
        helper_dir.path(),
        &routed,
        &call,
        &[("GH_TOKEN", "caller-token")],
    );
    result.assert_refused(&call, "plain http");
}

#[test]
fn a_lone_dash_is_the_gh_api_endpoint() {
    // Given: pflag reads a lone `-` as a positional, so it is gh api's
    // endpoint, and the flags after it are still flags.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let vars = [
        ("GH_REPO", "acme/widgets"),
        ("KNIVES_GH_REQUIRE_TOKEN", "1"),
    ];
    for call in [
        &["api", "-", "--hostname", "forge.example"][..],
        &["api", "-H", "Authorization: Bearer", "-"],
    ] {
        // When: GH_REPO names an owner the helper routes, and the session
        // requires a token.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &vars);

        // Then: gh would send no GH_TOKEN (another host, or a header of the
        // caller's that holds no credential), so knives mints nothing, and
        // refuses the call.
        result.assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");
    }
}

#[test]
fn only_the_endpoint_and_a_graphql_query_name_a_gh_api_owner() {
    // Given: a helper that mints per owner, outside any checkout.
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let host = concat!("github", ".com");
    let decoy = format!("https://api.{host}/repos/decoy/other");
    let acme = format!("https://api.{host}/repos/acme/widgets");
    for call in [
        &["api", "--template", &decoy, &acme][..],
        &["api", "-t", &decoy, &acme],
        &[
            "api",
            "--template",
            "repos/decoy/other",
            "repos/acme/widgets",
        ],
    ] {
        // When: a template's value comes before the endpoint.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &[]);

        // Then: the endpoint's owner routes the call.
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=tok-acme"), "{call:?}: {log}");
    }

    // A REST endpoint's query text that reads as GraphQL names no owner.
    let call = ["api", "user?x=repository(owner:\"decoy\")"];
    let result = knives_gh_call(helper_dir.path(), &gitconfig, &call, &[]);
    let log = result.assert_ran(&call);
    assert!(log.contains("GH_TOKEN=unset"), "{log}");
}

#[test]
fn only_a_graphql_query_field_and_its_bound_variables_name_the_owner() {
    // Given: a helper that mints per owner, outside any checkout, and
    // GraphQL calls whose template, jq filter or header holds text that
    // reads as GraphQL, or whose query names the owner after the name.
    let helper_dir = fake_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let host = concat!("github", ".com");
    let graphql = format!("https://api.{host}/graphql");
    let decoy = r#"repository(owner:"decoy")"#;
    let query = r#"query={repository(owner:"acme",name:"widgets"){id}}"#;
    let reordered = r#"query={repository(name:"widgets",owner:"acme"){id}}"#;
    let bound = r#"query=query($owner:String!){repository(owner:$owner,name:"widgets"){id}}"#;
    let header = format!("X-Fixture: {decoy}");
    let cases: [(Words<'_>, Vars<'_>); 5] = [
        (&["api", "graphql", "--template", decoy, "-f", query], &[]),
        (&["api", &graphql, "--template", decoy, "-f", query], &[]),
        (
            &["api", "graphql", "-f", reordered],
            &[("GH_REPO", "checkout/repo")],
        ),
        (
            &[
                "api",
                "graphql",
                "--template",
                "-fowner=decoy",
                "-f",
                bound,
                "-f",
                "owner=acme",
            ],
            &[],
        ),
        (
            &["api", "graphql", "--jq", decoy, "-H", &header, "-f", query],
            &[],
        ),
    ];
    for (call, env) in cases {
        // When: knives routes the call.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, env);

        // Then: the owner the query acts on routes it.
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=tok-acme"), "{call:?}: {log}");
    }
}

#[test]
fn a_repo_flag_attached_or_alone_routes() {
    // Given: a helper that mints for profile agent, outside any checkout.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");

    // When and then: -R attached or alone, a cluster with no R, and an R
    // in the value of a letter that takes one in that command, route.
    for call in [
        &["pr", "list", "-Racme/widgets"][..],
        &["pr", "list", "-R", "acme/widgets", "-L5"],
        &["pr", "list", "-R", "acme/widgets", "-lRx"],
        &[
            "issue",
            "develop",
            "7",
            "-Racme/widgets",
            "-nxRother/widgets",
        ],
    ] {
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &[]);
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=tok-agent"), "{call:?}: {log}");
    }
}

#[test]
fn a_gh_auth_call_with_a_flag_before_auth_mints_nothing() {
    // Given: gh's command finder skips `--help=false`, so gh runs gh auth.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let gh_repo = ("GH_REPO", "acme/widgets");
    for call in [
        &["--help=false", "auth", "status"][..],
        &["--help=false", "auth", "token"],
    ] {
        // When: knives gets the call where GH_REPO names a routed owner.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &[gh_repo]);

        // Then: gh auth runs with no token of knives'.
        let log = result.assert_ran(call);
        assert!(log.contains("GH_TOKEN=unset"), "{call:?}: {log}");
        assert_eq!(result.profiles, None, "{call:?}");
    }
    let call = ["--help=false", "auth", "status"];
    let required = [gh_repo, ("KNIVES_GH_REQUIRE_TOKEN", "1")];
    knives_gh_call(helper_dir.path(), &gitconfig, &call, &required)
        .assert_refused(&call, "KNIVES_GH_REQUIRE_TOKEN");
}

#[test]
fn a_header_or_url_user_with_no_credential_is_no_token_of_the_callers() {
    // Given: Go's client sends a URL's userinfo as Basic credentials and gh
    // then adds no token; gh adds none after an Authorization header either.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    let required = [("KNIVES_GH_REQUIRE_TOKEN", "1")];
    let host = concat!("github", ".com");
    let empty = format!("https://@api.{host}/user");
    let colon = format!("https://:@api.{host}/user");
    for call in [
        &["api", &empty][..],
        &["api", &colon],
        &["api", "user", "-H", "Authorization: Bearer"],
        &["api", "user", "-H", "Authorization: token "],
    ] {
        // When: the session requires a token.
        let result = knives_gh_call(helper_dir.path(), &gitconfig, call, &required);

        // Then: the call, which carries no credential, is refused.
        result.assert_refused(call, "KNIVES_GH_REQUIRE_TOKEN");
    }

    // Controls: a credential in either runs.
    let user = format!("https://x:fixture@api.{host}/user");
    for call in [
        &["api", &user][..],
        &["api", "user", "-H", "Authorization: token fixture"],
    ] {
        knives_gh_call(helper_dir.path(), &gitconfig, call, &required).assert_ran(call);
    }
}

#[test]
fn a_local_call_mints_nothing() {
    // Given: GH_REPO names an owner the helper routes.
    let helper_dir = profile_app_token();
    let gitconfig = token_config(helper_dir.path(), "agent");
    for call in [
        &["version"][..],
        &["pr", "list", "--help"],
        &["alias", "list"],
        &["api", "--help"],
    ] {
        // When: knives gets a call gh answers without GitHub.
        let result = knives_gh_call(
            helper_dir.path(),
            &gitconfig,
            call,
            &[("GH_REPO", "acme/widgets")],
        );

        // Then: gh runs, and nothing is minted.
        result.assert_ran(call);
        assert_eq!(result.profiles, None, "{call:?}");
    }
}
