#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a fixture or assertion that cannot proceed IS the test failure"
)]

//! `knives gh` writes one JSON line for each call it runs in an agent context
//! (`src/commands/gh/call_log.rs`), and changes nothing gh prints or returns.

#[path = "common/lab.rs"]
mod lab;

use std::fs;
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SESSION: &str = "01234567-89ab-cdef-0123-456789abcdef";
const TOKEN: &str = "ghs_minted_token_never_logged";
const BODY: &str = "private body never logged";

/// A gh that prints on both streams and exits 7, and a credential helper that
/// mints [`TOKEN`] for the agent profile.
fn fakes(root: &Path) -> PathBuf {
    let gh = root.join("gh");
    fs::write(
        &gh,
        "#!/bin/sh\nprintf 'gh output\\n'\nprintf 'gh error\\n' >&2\nexit 7\n",
    )
    .expect("write fake gh");
    let helper = root.join("gh-app-token");
    fs::write(
        &helper,
        format!(
            "#!/bin/sh\ncat >/dev/null\nprintf 'username=x-access-token\\npassword={TOKEN}\\n'\n"
        ),
    )
    .expect("write fake gh-app-token");
    for script in [&gh, &helper] {
        fs::set_permissions(script, fs::Permissions::from_mode(0o755)).expect("chmod fake");
    }
    let host = concat!("github", ".com");
    let gitconfig = root.join("gitconfig");
    fs::write(
        &gitconfig,
        format!("[credential \"https://{host}/\"]\n\thelper = !gh-app-token agent\n"),
    )
    .expect("write gitconfig");
    gh
}

/// `knives gh -- <args>` as the shim's inner pass, from `root`, with the fakes
/// of [`fakes`] and only the environment `env` adds to the isolated one.
fn knives_gh(
    root: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
    markers: &[(&str, &str)],
) -> Output {
    knives_gh_command(root, args, env, markers)
        .output()
        .expect("run knives gh")
}

/// [`knives_gh`]'s command, not yet run.
fn knives_gh_command(
    root: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
    markers: &[(&str, &str)],
) -> Command {
    let gh = fakes(root);
    let path = format!(
        "{}:{}",
        root.display(),
        std::env::var("PATH").expect("PATH")
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_knives"));
    command
        .arg("gh")
        .arg("--")
        .args(args)
        .current_dir(root)
        .env("HOME", root)
        .env("KNIVES_CONFIG_HOME", root)
        .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("KNIVES_GH_SHIM_DEPTH", "1")
        .env("KNIVES_REAL_GH", gh)
        .env("PATH", path)
        // gh's own debug switches, which decide whether knives asks for
        // gh's trace; a test that needs one sets it.
        .env_remove("GH_DEBUG")
        .env_remove("DEBUG");
    for (name, value) in env {
        command.env(name, value);
    }
    for (name, value) in markers {
        command.env(name, value);
    }
    command
}

/// Every line of every file below `dir`, as (file, line).
fn records(dir: &Path) -> Vec<(PathBuf, serde_json::Value)> {
    let mut found = Vec::new();
    let Ok(days) = fs::read_dir(dir) else {
        return found;
    };
    for day in days {
        let day = day.expect("day entry").path();
        for file in fs::read_dir(&day).expect("read day") {
            let file = file.expect("file entry").path();
            let text = fs::read_to_string(&file).expect("read record file");
            for line in text.lines() {
                found.push((
                    file.clone(),
                    serde_json::from_str(line).expect("a JSON line"),
                ));
            }
        }
    }
    found
}

/// All the bytes written below `dir`, to look for what must never be there.
fn every_byte(dir: &Path) -> String {
    records(dir)
        .iter()
        .map(|(_, line)| line.to_string())
        .collect()
}

#[test]
fn an_agent_api_call_writes_one_record_without_its_token_or_body_and_keeps_gh_output() {
    // Given: an agent session's POST through gh api, routed to a minted App token.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");

    // When: knives runs it.
    let output = knives_gh(
        scratch.path(),
        &[
            "api",
            "repos/acme/widgets/issues?state=open",
            "-f",
            &format!("body={BODY}"),
        ],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    );

    // Then: gh's own output and exit code reach the caller unchanged.
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(output.stdout, b"gh output\n");
    assert_eq!(output.stderr, b"gh error\n");

    // And: exactly one record, which names the call and holds no token or body.
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    let (file, record) = &found[0];
    let written = every_byte(&log);
    assert!(!written.contains(TOKEN), "{written}");
    assert!(!written.contains("ghs_"), "{written}");
    assert!(!written.contains("private body"), "{written}");
    assert!(!written.contains("state=open"), "{written}");
    assert_eq!(record["session_id"], SESSION);
    assert_eq!(record["command"], "api");
    assert_eq!(
        record["args"],
        serde_json::json!(["repos/acme/widgets/issues"])
    );
    assert_eq!(record["method"], "POST");
    assert_eq!(record["path"], "repos/acme/widgets/issues");
    assert_eq!(record["profile"], "agent");
    assert_eq!(record["owner"], "acme");
    assert_eq!(record["token"], "installation");
    assert_eq!(record["exit_code"], 7);
    assert_eq!(record.get("refusal"), Some(&serde_json::Value::Null));
    assert_eq!(record.get("http_status"), Some(&serde_json::Value::Null));
    let host = record["box"].as_str().expect("box");
    assert_ne!(host, "");
    assert_eq!(
        file.file_name().and_then(|n| n.to_str()),
        Some(&*format!("{host}.jsonl"))
    );
    let time = record["time"].as_str().expect("time");
    assert!(time.ends_with('Z') && time.len() > 20, "{time}");
    let day = file
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .expect("day");
    assert_eq!(&time[..10], day);
}

#[test]
fn a_recorded_path_or_argument_holds_no_fragment() {
    // Given: agent calls whose URL carries a fragment, which gh never sends
    // and which may hold a credential: an endpoint gh runs, and a plain http
    // one knives refuses.
    const MARKER: &str = "SyntheticFragmentSecret";
    let host = concat!("github", ".com");
    for scheme in ["https", "http"] {
        let scratch = tempfile::tempdir().expect("scratch");
        let log = scratch.path().join("calls");
        let endpoint = format!("{scheme}://api.{host}/user#access_token={MARKER}");

        // When: knives runs it.
        knives_gh(
            scratch.path(),
            &["api", &endpoint],
            &[("KNIVES_GH_CALL_LOG_DIR", &log)],
            &[("OMP_SESSION_ID", SESSION)],
        );

        // Then: the record's path and argument are the URL up to its
        // fragment, and the record holds no part of it.
        let found = records(&log);
        assert_eq!(found.len(), 1, "{found:?}");
        let (_, record) = &found[0];
        let cut = format!("{scheme}://api.{host}/user");
        assert_eq!(record["path"], cut, "{record}");
        assert_eq!(record["args"], serde_json::json!([cut]), "{record}");
        assert!(!every_byte(&log).contains(MARKER), "{record}");
    }
}

#[test]
fn each_call_appends_its_own_record() {
    // Given: two calls of one agent session.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");

    // When: knives runs both.
    for _ in 0..2 {
        knives_gh(
            scratch.path(),
            &["api", "rate_limit"],
            &[("KNIVES_GH_CALL_LOG_DIR", &log)],
            &[("OMP_SESSION_ID", SESSION)],
        );
    }

    // Then: one record each, a GET of the path with no owner and so no token.
    let found = records(&log);
    assert_eq!(found.len(), 2, "{found:?}");
    for (_, record) in found {
        assert_eq!(record["method"], "GET");
        assert_eq!(record["path"], "rate_limit");
        assert_eq!(record["token"], "none");
        assert_eq!(record["profile"], serde_json::Value::Null);
    }
}

#[test]
fn a_call_outside_an_agent_context_writes_no_record() {
    // Given: a person's call: no agent marker and no gh-app routing include.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");

    // When: knives runs it.
    let output = knives_gh(
        scratch.path(),
        &["api", "repos/acme/widgets"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[],
    );

    // Then: gh ran, and nothing was recorded.
    assert_eq!(output.status.code(), Some(7));
    assert!(!log.exists(), "{:?}", records(&log));
}

#[test]
fn an_agent_box_call_is_recorded_on_the_durable_disk_under_its_box_session() {
    // Given: an agent box (AGENTBOX_DURABLE) whose omp reported its session in the
    // box's session file, and a gh call that is not gh api.
    let scratch = tempfile::tempdir().expect("scratch");
    let durable = scratch.path().join("durable");
    let runtime = scratch.path().join("run");
    fs::create_dir_all(&durable).expect("durable");
    fs::create_dir_all(&runtime).expect("runtime");
    fs::write(
        runtime.join("agentbox-session"),
        format!("version=1\npid=1\nsession={SESSION}\nfile=/x/y_{SESSION}.jsonl\n"),
    )
    .expect("session file");

    // When: knives runs `gh pr view 12 -R acme/widgets` there.
    let output = knives_gh(
        scratch.path(),
        &["pr", "view", "12", "-R", "acme/widgets"],
        &[
            ("AGENTBOX_DURABLE", &durable),
            ("XDG_RUNTIME_DIR", &runtime),
        ],
        &[("AGENT_SHIM_AGENT", "1")],
    );

    // Then: its record is on the durable disk, with the box's session, the
    // subcommand and its first two arguments, and no method or path.
    assert_eq!(output.status.code(), Some(7));
    let found = records(&durable.join("knives/gh-calls"));
    assert_eq!(found.len(), 1, "{found:?}");
    let record = &found[0].1;
    assert_eq!(record["session_id"], SESSION);
    assert_eq!(record["command"], "pr");
    assert_eq!(record["args"], serde_json::json!(["view", "12"]));
    assert_eq!(record["method"], serde_json::Value::Null);
    assert_eq!(record["path"], serde_json::Value::Null);
    assert_eq!(record["owner"], "acme");
}

#[test]
fn a_search_records_its_kind_and_never_its_query() {
    // Given: an agent's code search whose query holds what looks like a secret.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");

    // When: knives runs it.
    knives_gh(
        scratch.path(),
        &["search", "code", "password=hunter2 org:acme"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    );

    // Then: the record names the search's kind alone.
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["command"], "search");
    assert_eq!(found[0].1["args"], serde_json::json!(["code"]));
    assert!(!every_byte(&log).contains("hunter2"));
}

#[test]
fn a_search_label_is_a_search_child_and_an_api_method_is_the_one_gh_sends() {
    // Given: an agent's search whose first word after its flags is query
    // text, not one of gh's search children (gh fails it with no request),
    // and api calls whose input or method flags are empty.
    for (args, label, method) in [
        (
            &["search", "--owner", "octocat", "proof-marker-56a07b"][..],
            serde_json::json!([]),
            serde_json::Value::Null,
        ),
        (
            &[
                "search",
                "--owner",
                "octocat",
                "issues",
                "proof-marker-56a07b",
            ],
            serde_json::json!(["issues"]),
            serde_json::Value::Null,
        ),
        (
            &["--input=", "api", "repos/acme/widgets"],
            serde_json::json!(["repos/acme/widgets"]),
            serde_json::json!("GET"),
        ),
        (
            &[
                "--input=decoy.json",
                "api",
                "--input=",
                "repos/acme/widgets",
            ],
            serde_json::json!(["repos/acme/widgets"]),
            serde_json::json!("GET"),
        ),
        (
            &["--method=", "api", "repos/acme/widgets"],
            serde_json::json!(["repos/acme/widgets"]),
            serde_json::json!("GET"),
        ),
        (
            &["-iXPOST", "api", "repos/acme/widgets"],
            serde_json::json!(["repos/acme/widgets"]),
            serde_json::json!("POST"),
        ),
    ] {
        let scratch = tempfile::tempdir().expect("scratch");
        let log = scratch.path().join("calls");

        // When: knives runs it.
        knives_gh(
            scratch.path(),
            args,
            &[("KNIVES_GH_CALL_LOG_DIR", &log)],
            &[("OMP_SESSION_ID", SESSION)],
        );

        // Then: the record keeps a search child alone, never the query, and
        // the method gh would send.
        let found = records(&log);
        assert_eq!(found.len(), 1, "{args:?}: {found:?}");
        assert_eq!(found[0].1["args"], label, "{args:?}");
        assert_eq!(found[0].1["method"], method, "{args:?}");
        assert!(!every_byte(&log).contains("proof-marker"), "{args:?}");
    }
}

#[test]
fn a_flag_ahead_of_the_command_does_not_take_the_commands_place() {
    // Given: `gh -R acme/widgets pr view 5`, whose repository flag comes first.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");

    // When: knives runs it.
    knives_gh(
        scratch.path(),
        &["-R", "acme/widgets", "pr", "view", "5"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    );

    // Then: the record's command is gh's subcommand, with the two words after it.
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["command"], "pr");
    assert_eq!(found[0].1["args"], serde_json::json!(["view", "5"]));
}

/// How [`start_watch`] starts knives.
#[derive(Clone, Copy)]
enum Launch {
    /// As it is.
    Plain,
    /// In a process group of its own, as a shell's job.
    OwnGroup,
    /// As the argument of this program, such as `nohup`.
    Under(&'static str),
}

/// The agent's gh `call` started through knives as `launch` says, whose gh
/// marks that it started, then sleeps 3 seconds and exits 7. Returns once gh
/// has started.
fn start_watch(root: &Path, log: &Path, call: &[&str], launch: Launch) -> std::process::Child {
    let knives = knives_gh_command(
        root,
        call,
        &[("KNIVES_GH_CALL_LOG_DIR", log)],
        &[("OMP_SESSION_ID", SESSION)],
    );
    let started = root.join("started");
    fs::write(
        root.join("gh"),
        format!("#!/bin/sh\n: > '{}'\nsleep 3\nexit 7\n", started.display()),
    )
    .expect("write sleeping gh");
    let mut command = match launch {
        Launch::Plain | Launch::OwnGroup => knives,
        Launch::Under(wrapper) => {
            let mut command = Command::new(wrapper);
            command.arg(knives.get_program()).args(knives.get_args());
            for (name, value) in knives.get_envs() {
                if let Some(value) = value {
                    command.env(name, value);
                }
            }
            if let Some(dir) = knives.get_current_dir() {
                command.current_dir(dir);
            }
            command
        }
    };
    if matches!(launch, Launch::OwnGroup) {
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
    }
    let child = command
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("start knives gh");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !started.exists() {
        assert!(std::time::Instant::now() < deadline, "gh never started");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child
}

/// `kill -<signal> <target>`, which must succeed.
fn kill(signal: &str, target: &str) {
    let killed = Command::new("kill")
        .args([signal, "--", target])
        .status()
        .expect("run kill");
    assert!(killed.success(), "kill {signal} {target}");
}

/// An agent's watch of a run, which knives polls while it runs.
const WATCH: &[&str] = &["run", "watch", "9", "-R", "acme/widgets"];

#[test]
fn a_call_stopped_by_sigterm_records_itself_and_still_dies_by_the_signal() {
    // Given: an agent's watch whose gh runs for a while.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let mut child = start_watch(scratch.path(), &log, WATCH, Launch::Plain);

    // When: knives alone gets SIGTERM while gh runs, as from a tool's timeout.
    kill("-TERM", &child.id().to_string());
    let status = child.wait().expect("wait for knives");

    // Then: knives died by SIGTERM, as before, and the call has its one record
    // with the shell's code for that death.
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(15)
    );
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["command"], "run");
    assert_eq!(found[0].1["exit_code"], 143);
}

#[test]
fn a_call_whose_process_group_gets_sigterm_records_itself_and_dies_by_it() {
    // Given: an agent's call in a process group of its own, as a shell's job;
    // a call knives waits on with no poll, so it sees gh end at once.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    // `gh api rate_limit` names no owner, so in an agent session knives would
    // refuse it before gh starts; this call names one.
    let mut child = start_watch(
        scratch.path(),
        &log,
        &["api", "repos/acme/widgets"],
        Launch::OwnGroup,
    );

    // When: the whole group gets SIGTERM, so gh ends at the same moment.
    kill("-TERM", &format!("-{}", child.id()));
    let status = child.wait().expect("wait for knives");

    // Then: knives still died by the signal, not with an exit code of its own,
    // and the call has its one record.
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(15)
    );
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["exit_code"], 143);
}

#[test]
fn a_signal_the_call_started_with_ignored_stays_ignored() {
    // Given: an agent's watch under nohup, which starts it with SIGHUP ignored.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let mut child = start_watch(scratch.path(), &log, WATCH, Launch::Under("nohup"));

    // When: knives gets SIGHUP while gh runs.
    kill("-HUP", &child.id().to_string());
    let status = child.wait().expect("wait for knives");

    // Then: knives went on, as before, and ended with gh's own exit code.
    assert_eq!(status.code(), Some(7), "{status:?}");
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["exit_code"], 7);
}

#[test]
fn a_log_path_that_is_no_regular_file_changes_nothing_and_holds_nothing() {
    // Given: a FIFO with no reader where the day's record file would be.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    // The node name knives reads (uname), which in an agent box differs from
    // /proc/sys/kernel/hostname.
    let host = Command::new("uname").arg("-n").output().expect("run uname");
    let host = String::from_utf8(host.stdout).expect("UTF-8");
    let day = log.join(jiff_day());
    fs::create_dir_all(&day).expect("day directory");
    let fifo = day.join(format!("{}.jsonl", host.trim()));
    let made = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(made.success());

    // When: knives runs a call, with a bound on how long it may take.
    let mut child = knives_gh_command(
        scratch.path(),
        &["api", "repos/acme/widgets"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    )
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .spawn()
    .expect("start knives gh");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll knives") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("knives did not exit with a FIFO at its log path");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };

    // Then: gh's exit code, the FIFO is left as it was, and knives wrote no
    // record anywhere else: the FIFO is the only entry below the log.
    assert_eq!(status.code(), Some(7));
    assert!(fs::metadata(&fifo).expect("fifo").file_type().is_fifo());
    let entries: Vec<_> = fs::read_dir(&log)
        .expect("log")
        .flat_map(|day| fs::read_dir(day.expect("day").path()).expect("read day"))
        .map(|entry| entry.expect("entry").path())
        .collect();
    assert_eq!(entries, vec![fifo]);
}

/// Today's UTC day, as the records' directories name it.
fn jiff_day() -> String {
    let out = Command::new("date")
        .args(["-u", "+%Y-%m-%d"])
        .output()
        .expect("run date");
    String::from_utf8(out.stdout)
        .expect("UTF-8")
        .trim()
        .to_owned()
}

#[test]
fn a_url_argument_keeps_no_user_or_password() {
    // Given: an agent's clone of a URL that carries a token as its password.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");

    // When: knives runs it.
    knives_gh(
        scratch.path(),
        &[
            "repo",
            "clone",
            // Split so that no added line reads as a URL with a password.
            concat!(
                "https://x-access-token:",
                "secretvalue",
                "@github.com/acme/widgets"
            ),
        ],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    );

    // Then: the record keeps the URL without its user and password.
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].1["args"],
        serde_json::json!(["clone", "https://github.com/acme/widgets"])
    );
    assert!(!every_byte(&log).contains("secretvalue"));
}

/// The lines gh 2.106.1 writes to stderr when GitHub refuses a call for rate
/// reasons, each read from the real gh run against a server that answered
/// with GitHub's refusal shapes: the call, the line, the class the record
/// names and the HTTP status gh's line names. Here gh's line is all knives
/// reads; a line with no status names no limit knives can trust.
const REFUSALS: &[(&[&str], &str, &str, Option<u16>)] = &[
    (
        &["api", "repos/acme/widgets"],
        "gh: API rate limit exceeded for installation ID 170684165. (HTTP 403)\n",
        "primary",
        Some(403),
    ),
    (
        &["run", "view", "5", "-R", "acme/widgets"],
        "failed to get run: HTTP 403: API rate limit exceeded for installation ID 170684165. (https://api.github.com/repos/acme/widgets/actions/runs/5?exclude_pull_requests=true)\n",
        "primary",
        Some(403),
    ),
    (
        &["run", "list", "-R", "acme/widgets"],
        "could not get workflows: HTTP 403: You have exceeded a secondary rate limit. (https://api.github.com/repos/acme/widgets/actions/workflows)\n",
        "secondary",
        Some(403),
    ),
    (
        &["pr", "create", "-R", "acme/widgets"],
        "pull request create failed: HTTP 403: You have exceeded a secondary rate limit. (https://api.github.com/graphql)\n",
        "secondary",
        Some(403),
    ),
    (
        &["pr", "ready", "1", "-R", "acme/widgets"],
        "API call failed: HTTP 403: API rate limit exceeded for installation ID 170684165. (https://api.github.com/graphql)\n",
        "primary",
        Some(403),
    ),
    (
        &["pr", "create", "-R", "acme/widgets"],
        "error checking for existing pull request: GraphQL: API rate limit already exceeded for installation ID 170684165.\n",
        "unknown",
        None,
    ),
    (
        &["pr", "ready", "1", "-R", "acme/widgets"],
        "API call failed: GraphQL: API rate limit already exceeded for installation ID 170684165.\n",
        "unknown",
        None,
    ),
    (
        &["api", "repos/acme/widgets"],
        "gh: You have exceeded a secondary rate limit. Please wait a few minutes before you try again. If you reach out to GitHub Support for help, please include the request ID 0000:1111:2222:3333:4444. (HTTP 403)\n",
        "secondary",
        Some(403),
    ),
    (
        &["pr", "view", "1", "-R", "acme/widgets"],
        "HTTP 429: You have exceeded a secondary rate limit. Please wait a few minutes before you try again. If you reach out to GitHub Support for help, please include the request ID 0000:1111:2222:3333:4444. (https://api.github.com/graphql)\n",
        "secondary",
        Some(429),
    ),
    (
        &[
            "api",
            "graphql",
            "-f",
            "query=query{repository(owner:\"acme\",name:\"widgets\"){id}}",
        ],
        "gh: API rate limit already exceeded for installation ID 170684165.\n",
        "unknown",
        None,
    ),
    (
        &["pr", "view", "1", "-R", "acme/widgets"],
        "GraphQL: API rate limit already exceeded for installation ID 170684165.\n",
        "unknown",
        None,
    ),
    (
        &["api", "repos/acme/widgets"],
        "gh: You have triggered an abuse detection mechanism. Please wait a few minutes before you try again. (HTTP 403)\n",
        "secondary",
        Some(403),
    ),
    (
        &["api", "repos/acme/widgets"],
        "[{\n  \"message\": \"API rate limit exceeded for installation ID 170684165.\"\n}]\ngh: API rate limit exceeded for installation ID 170684165. (HTTP 403)\n",
        "primary",
        Some(403),
    ),
];

/// `knives_gh_command` whose gh writes `stderr` to its stderr and exits 1.
fn refused_call(root: &Path, args: &[&str], log: &Path, stderr: &str) -> Output {
    let mut command = knives_gh_command(
        root,
        args,
        &[("KNIVES_GH_CALL_LOG_DIR", log)],
        &[("OMP_SESSION_ID", SESSION)],
    );
    fs::write(root.join("refusal"), stderr).expect("write refusal text");
    fs::write(
        root.join("gh"),
        format!(
            "#!/bin/sh\nprintf 'gh output\\n'\ncat '{}' >&2\nexit 1\n",
            root.join("refusal").display()
        ),
    )
    .expect("write refused gh");
    command.output().expect("run knives gh")
}

/// Classify from the stored response alone. An old stderr-based marker cannot
/// establish which budget refused the command.
fn response_limit(receipt: &serde_json::Value) -> Option<&'static str> {
    let headers = receipt["rate_limit_headers"].as_object()?;
    let status = receipt["http_status"].as_u64()?;
    let body: serde_json::Value = serde_json::from_str(receipt["response_body"].as_str()?).ok()?;
    match status {
        403 if headers.contains_key("retry-after") => Some("secondary"),
        403 if !headers.is_empty()
            && body["message"].as_str()?.contains("secondary rate limit") =>
        {
            Some("secondary")
        }
        403 if headers.get("x-ratelimit-remaining")?.as_str()? == "0" => Some("primary"),
        200 if headers.get("x-ratelimit-resource")?.as_str()? == "graphql"
            && body["errors"]
                .as_array()?
                .iter()
                .any(|error| error["type"] == "RATE_LIMITED") =>
        {
            Some("graphql")
        }
        _ => None,
    }
}

struct ApiRefusal<'a> {
    status: u16,
    body: &'a str,
    stderr: &'a str,
}

fn api_refusal_receipt(
    args: &[&str],
    response: ApiRefusal<'_>,
    headers: &serde_json::Value,
) -> serde_json::Value {
    let reason = if response.status == 200 {
        "OK"
    } else {
        "Forbidden"
    };
    api_refusal_receipt_with_reason(args, response, headers, reason)
}

fn api_refusal_receipt_with_reason(
    args: &[&str],
    ApiRefusal {
        status,
        body,
        stderr,
    }: ApiRefusal<'_>,
    headers: &serde_json::Value,
    reason: &str,
) -> serde_json::Value {
    let scratch = tempfile::tempdir().expect("scratch");
    let root = scratch.path();
    let log = root.join("calls");
    let mut command = knives_gh_command(
        root,
        args,
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    );
    let mut head = format!(
        "HTTP/2 {status} {reason}\nContent-Type: application/json\r\nContent-Length: {}\r\nSet-Cookie: not-for-the-receipt\r\n",
        body.len(),
    );
    for (name, value) in headers.as_object().expect("header map") {
        use std::fmt::Write as _;
        write!(
            head,
            "{name}: {}\r\n",
            value.as_str().expect("header value")
        )
        .expect("format header line");
    }
    head.push_str("\r\n");
    fs::write(root.join("head"), &head).expect("write HTTP response head");
    fs::write(root.join("body"), body).expect("write HTTP response body");
    fs::write(root.join("refusal"), stderr).expect("write gh error");
    fs::write(
        root.join("gh"),
        "#!/bin/sh\nfor arg do\n  case \"$arg\" in --include|-iq) cat head ;; esac\ndone\ncat body\ncat refusal >&2\nexit 1\n",
    )
    .expect("write gh response fixture");

    let output = command.output().expect("run knives gh");
    assert_eq!(output.status.code(), Some(1), "{args:?}");
    assert_eq!(output.stderr, stderr.as_bytes(), "{args:?}");
    let expected_stdout = if args.contains(&"--include") || args.contains(&"-iq") {
        format!("{head}{body}")
    } else {
        body.to_owned()
    };
    assert!(
        output.stdout == expected_stdout.as_bytes(),
        "stdout for {args:?}: expected {} bytes, got {}",
        expected_stdout.len(),
        output.stdout.len()
    );
    let mut found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    found.pop().expect("one stored receipt").1
}

#[test]
fn refused_responses_can_be_classified_after_reading_the_receipt() {
    let mut unknown = Vec::new();
    for (args, class, status, stderr, body, resource, remaining, retry) in [
        (
            &["api", "repos/acme/widgets"][..],
            "primary",
            403,
            "gh: API rate limit exceeded for installation ID 170684165. (HTTP 403)\n",
            r#"{"message":"API rate limit exceeded for installation ID 170684165."}"#,
            "core",
            "0",
            None,
        ),
        (
            &["api", "repos/acme/widgets", "--include", "--paginate=false"][..],
            "secondary",
            403,
            "gh: You have exceeded a secondary rate limit. (HTTP 403)\n",
            r#"{"message":"You have exceeded a secondary rate limit."}"#,
            "core",
            "9271",
            Some("60"),
        ),
        (
            &["api", "-iq", ".", "repos/acme/widgets"][..],
            "secondary",
            403,
            "gh: You have exceeded a secondary rate limit. (HTTP 403)\n",
            r#"{"message":"You have exceeded a secondary rate limit."}"#,
            "core",
            "0",
            None,
        ),
        (
            &[
                "api",
                "graphql",
                "-f",
                "query={repository(owner:\"acme\",name:\"widgets\"){id}}",
            ][..],
            "graphql",
            200,
            "gh: API rate limit already exceeded for installation ID 170684165.\n",
            r#"{"data":null,"errors":[{"type":"RATE_LIMITED","message":"API rate limit already exceeded for installation ID 170684165."}]}"#,
            "graphql",
            "0",
            None,
        ),
    ] {
        let body = if class == "secondary" {
            format!("{body}{}", " ".repeat(5000))
        } else {
            body.to_owned()
        };
        let mut headers = serde_json::json!({
            "x-ratelimit-limit": "15000",
            "x-ratelimit-remaining": remaining,
            "x-ratelimit-used": if remaining == "0" { "15000" } else { "5729" },
            "x-ratelimit-reset": "1798592400",
            "x-ratelimit-resource": resource,
            "x-github-request-id": "ABCD:4321:6789",
        });
        if let Some(retry) = retry {
            headers["retry-after"] = retry.into();
        }
        let mut receipt = api_refusal_receipt(
            args,
            ApiRefusal {
                status,
                body: &body,
                stderr,
            },
            &headers,
        );
        if response_limit(&receipt) != Some(class) {
            unknown.push(format!("{class}: {receipt}"));
            continue;
        }
        assert_eq!(receipt["http_status"], status, "{class}");
        let saved: serde_json::Value =
            serde_json::from_str(receipt["response_body"].as_str().expect("stored JSON"))
                .expect("valid response fields");
        let mut expected: serde_json::Value = serde_json::from_str(&body).expect("fixture JSON");
        expected
            .as_object_mut()
            .expect("JSON object")
            .remove("data");
        assert_eq!(saved, expected, "{class}");
        assert_eq!(receipt["rate_limit_headers"], headers, "{class}");
        assert_eq!(receipt["refusal"], class);
        receipt
            .as_object_mut()
            .expect("receipt is an object")
            .remove("rate_limit_headers");
        assert_eq!(response_limit(&receipt), None, "headerless {class} control");
    }
    assert!(unknown.is_empty(), "unclassified refusals: {unknown:#?}");
}

#[test]
fn oversized_response_headers_keep_stdout_and_the_allowlisted_headers() {
    let body = format!(
        "{:113}",
        r#"{"message":"API rate limit exceeded for installation ID 170684165."}"#
    );
    assert_eq!(body.len(), 113);
    let headers = serde_json::json!({
        "X-Aaa-Padding": "x".repeat(66_000),
        "X-GitHub-Request-Id": "ABCD:4321:6789",
        "X-RateLimit-Limit": "15000",
        "X-RateLimit-Remaining": "0",
        "X-RateLimit-Reset": "1798592400",
        "X-RateLimit-Resource": "core",
        "X-RateLimit-Used": "15000",
        "Retry-After": "120",
    });
    for args in [
        &["api", "repos/acme/widgets"][..],
        &["api", "repos/acme/widgets", "--include"],
    ] {
        let receipt = api_refusal_receipt(
            args,
            ApiRefusal {
                status: 403,
                body: &body,
                stderr: "gh: API rate limit exceeded (HTTP 403)\n",
            },
            &headers,
        );
        assert_eq!(receipt["http_status"], 403);
        assert_eq!(receipt["refusal"], "primary");
        assert_eq!(
            receipt["rate_limit_headers"],
            serde_json::json!({
                "x-github-request-id": "ABCD:4321:6789",
                "x-ratelimit-limit": "15000",
                "x-ratelimit-remaining": "0",
                "x-ratelimit-reset": "1798592400",
                "x-ratelimit-resource": "core",
                "x-ratelimit-used": "15000",
                "retry-after": "120",
            }),
            "late budget headers must survive padding"
        );
        assert!(receipt.get("response_headers_truncated").is_none());
        let saved: serde_json::Value =
            serde_json::from_str(receipt["response_body"].as_str().expect("stored JSON"))
                .expect("valid stored JSON");
        assert_eq!(
            saved["message"],
            "API rate limit exceeded for installation ID 170684165."
        );
    }
}

#[test]
fn oversized_status_line_keeps_stdout_and_the_response_status() {
    let reason = "x".repeat(66_000);
    let body = r#"{"message":"API rate limit exceeded for installation ID 170684165."}"#;
    for args in [
        &["api", "repos/acme/widgets"][..],
        &["api", "repos/acme/widgets", "--include"],
    ] {
        let receipt = api_refusal_receipt_with_reason(
            args,
            ApiRefusal {
                status: 403,
                body,
                stderr: "gh: API rate limit exceeded (HTTP 403)\n",
            },
            &serde_json::json!({"X-RateLimit-Remaining": "0"}),
            &reason,
        );
        assert_eq!(receipt["http_status"], 403);
        assert_eq!(receipt["rate_limit_headers"]["x-ratelimit-remaining"], "0");
        assert_eq!(receipt["refusal"], "primary");
    }
}

#[test]
fn oversized_allowed_value_reports_truncation_without_a_partial_counter() {
    let receipt = api_refusal_receipt(
        &["api", "repos/acme/widgets"],
        ApiRefusal {
            status: 403,
            body: r#"{"message":"API rate limit exceeded."}"#,
            stderr: "gh: API rate limit exceeded (HTTP 403)\n",
        },
        &serde_json::json!({
            "X-RateLimit-Limit": "1".repeat(66_000),
            "X-RateLimit-Remaining": "0",
        }),
    );
    assert_eq!(
        receipt["rate_limit_headers"],
        serde_json::json!({"x-ratelimit-remaining": "0"}),
        "only complete budget fields count"
    );
    assert_eq!(receipt["response_headers_truncated"], true);
}

#[test]
fn refusal_receipts_keep_no_secret_fields_or_encoded_url_userinfo() {
    let evidence = "API rate limit exceeded for installation ID 170684165.";
    let secrets = [
        ("client_secret", "SyntheticOAuthValue"),
        ("fixture_secret", "SyntheticCustomSecret"),
        ("fixture_token", "SyntheticCustomToken"),
        ("password", "SyntheticPassword"),
        ("passwd", "SyntheticPasswd"),
        ("private_key", "SyntheticPrivateKey"),
        ("refresh_token", "SyntheticRefreshToken"),
        ("id_token", "SyntheticIdentityToken"),
        ("authorization", "SyntheticAuthorization"),
        ("cookie", "SyntheticCookie"),
        ("api_key", "SyntheticApiKey"),
        ("apikey", "SyntheticCompactApiKey"),
        ("X-API-Key", "SyntheticHyphenApiKey"),
        ("db_password", "SyntheticDatabaseValue"),
        ("my.project.passwd", "SyntheticDotPassword"),
        ("app-private_key", "SyntheticApplicationKey"),
        ("servicecredential", "SyntheticServiceCredential"),
    ];
    let mut message = evidence.to_owned();
    for (key, value) in secrets {
        use std::fmt::Write as _;
        write!(message, r#" {{"{key}":"{value}"}}"#).expect("nested JSON fixture");
    }
    message.push_str(" system_password=SyntheticEqualsValue db.credential: SyntheticColonValue");
    message.push_str(
        " https%3A%2F%2Ffixture%3ASyntheticEncodedUserInfo%40forge.example%2Flimit?signature%3DSyntheticEncodedQuery",
    );
    let body = serde_json::json!({"message": message}).to_string();
    let stderr = format!("gh: {message} (HTTP 403)\n");
    let receipt = api_refusal_receipt(
        &["api", "repos/acme/widgets"],
        ApiRefusal {
            status: 403,
            body: &body,
            stderr: &stderr,
        },
        &serde_json::json!({}),
    );
    let mut leaked = Vec::new();
    for field in ["response_body", "refusal_stderr"] {
        let saved = receipt[field].as_str().expect("stored diagnostic");
        assert!(saved.contains(evidence), "lost rate evidence in {field}");
        assert!(saved.contains("forge.example"), "lost host in {field}");
        for (key, value) in secrets {
            if saved.contains(value) {
                leaked.push((field, key));
            }
        }
        if saved.contains("SyntheticEncodedUserInfo") {
            leaked.push((field, "encoded URL userinfo"));
        }
        if saved.contains("SyntheticEncodedQuery") {
            leaked.push((field, "encoded URL query"));
        }
        for (label, value) in [
            ("system_password=…", "SyntheticEqualsValue"),
            ("db.credential: …", "SyntheticColonValue"),
        ] {
            if saved.contains(value) {
                leaked.push((field, label));
            }
        }
    }
    assert!(
        leaked.is_empty(),
        "receipt leaked synthetic fields: {leaked:?}"
    );
}

#[test]
fn a_percent_encoded_token_in_an_api_endpoint_is_never_recorded() {
    let receipt = api_refusal_receipt(
        &["api", "repos/acme/widgets/ghp%5FSyntheticPath"],
        ApiRefusal {
            status: 403,
            body: r#"{"message":"API rate limit exceeded."}"#,
            stderr: "gh: API rate limit exceeded (HTTP 403)\n",
        },
        &serde_json::json!({}),
    );
    assert_eq!(receipt["command"], "api");
    assert_eq!(receipt["refusal"], "primary");
    assert!(
        !receipt.to_string().contains("SyntheticPath"),
        "receipt kept an encoded token from the endpoint"
    );
    assert_eq!(receipt["path"], serde_json::Value::Null);
    assert_eq!(receipt["args"], serde_json::json!([]));
}

#[test]
fn a_credential_or_a_token_in_any_case_in_the_call_is_never_recorded() {
    // Given: an agent's calls on an inherited opaque credential whose words
    // hold that credential, or a token prefix in upper case.
    const CREDENTIAL: &str = "OpaqueArgCredential";
    for args in [
        &["api", "repos/acme/OpaqueArgCredential/pulls"][..],
        &["api", "-X", "OpaqueArgCredential", "repos/acme/widgets"],
        &["pr", "view", "GHP_UpperCaseFixture", "-R", "acme/widgets"],
    ] {
        let scratch = tempfile::tempdir().expect("scratch");
        let log = scratch.path().join("calls");
        let mut command = knives_gh_command(
            scratch.path(),
            args,
            &[("KNIVES_GH_CALL_LOG_DIR", &log)],
            &[("OMP_SESSION_ID", SESSION), ("GH_TOKEN", CREDENTIAL)],
        );
        command.env_remove("GH_HOST");

        // When: knives runs each.
        command.output().expect("run knives gh");

        // Then: the record holds neither, in any case.
        assert_eq!(records(&log).len(), 1, "{args:?}");
        let written = every_byte(&log).to_ascii_lowercase();
        assert!(!written.contains("opaqueargcredential"), "{written}");
        assert!(!written.contains("ghp_"), "{written}");
    }
}

#[test]
fn an_owner_that_spells_an_inherited_credential_is_never_recorded() {
    // Given: an agent's call whose GH_REPO owner spells the inherited
    // GITHUB_TOKEN, which knives routes to a minted token for that owner.
    const CREDENTIAL: &str = "OpaqueOwnerCredential";
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let mut command = knives_gh_command(
        scratch.path(),
        &["api", "user"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[
            ("OMP_SESSION_ID", SESSION),
            ("GITHUB_TOKEN", CREDENTIAL),
            ("GH_REPO", "OpaqueOwnerCredential/widgets"),
        ],
    );
    command.env_remove("GH_HOST").env_remove("GH_TOKEN");

    // When: knives runs it.
    command.output().expect("run knives gh");

    // Then: the record names the minted route and holds no credential.
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    let (_, record) = &found[0];
    assert_eq!(record["token"], "installation", "{record}");
    assert_eq!(record["profile"], "agent", "{record}");
    assert_eq!(record["owner"], serde_json::Value::Null, "{record}");
    let written = every_byte(&log).to_ascii_lowercase();
    assert!(!written.contains("opaqueownercredential"), "{written}");
}

#[test]
fn a_profile_that_spells_an_inherited_credential_is_never_recorded() {
    // Given: an agent's routed call whose helper profile spells the
    // inherited GITHUB_TOKEN.
    const CREDENTIAL: &str = "OpaqueProfileCredential";
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let mut command = knives_gh_command(
        scratch.path(),
        &["api", "repos/acme/widgets"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION), ("GITHUB_TOKEN", CREDENTIAL)],
    );
    command.env_remove("GH_HOST").env_remove("GH_TOKEN");
    let host = concat!("github", ".com");
    fs::write(
        scratch.path().join("gitconfig"),
        format!("[credential \"https://{host}/\"]\n\thelper = !gh-app-token {CREDENTIAL}\n"),
    )
    .expect("write gitconfig");

    // When: knives runs it.
    command.output().expect("run knives gh");

    // Then: the record names the minted route, but not the profile.
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    let (_, record) = &found[0];
    assert_eq!(record["token"], "installation", "{record}");
    assert_eq!(record["owner"], "acme", "{record}");
    assert_eq!(record["profile"], serde_json::Value::Null, "{record}");
    let written = every_byte(&log).to_ascii_lowercase();
    assert!(!written.contains("opaqueprofilecredential"), "{written}");
}

#[test]
fn an_opaque_inherited_credential_is_scrubbed_from_every_refusal_field() {
    const CREDENTIAL: &str = "FixtureOpaqueCredential";
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let mut command = knives_gh_command(
        scratch.path(),
        &["api", "repos/acme/widgets"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION), ("GH_TOKEN", CREDENTIAL)],
    );
    command.env_remove("GH_HOST");
    fs::write(
        scratch.path().join("gh"),
        r#"#!/bin/sh
printf 'HTTP/1.1 403 Forbidden\r\nX-GitHub-Request-Id: %s\r\n\r\n' "$GH_TOKEN"
printf '{"message":"API rate limit exceeded for %s."}' "$GH_TOKEN"
printf 'gh: API rate limit exceeded for %s. (HTTP 403)\n' "$GH_TOKEN" >&2
exit 1
"#,
    )
    .expect("write refusal fixture");
    let output = command.output().expect("run knives gh");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains(CREDENTIAL));
    let found = records(&log);
    assert_eq!(found.len(), 1);
    let (_, receipt) = &found[0];
    assert_eq!(receipt["token_source"], "GH_TOKEN");
    assert_eq!(receipt["refusal"], "primary");
    assert_eq!(receipt["http_status"], 403);
    assert!(
        !receipt.to_string().contains(CREDENTIAL),
        "receipt retained the synthetic credential"
    );
}

#[test]
fn an_ordinary_graphql_error_quoting_limit_wording_is_unknown() {
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let line = "GraphQL: Invalid label, API rate limit exceeded, for this query\n";
    let output = refused_call(
        scratch.path(),
        &["pr", "list", "-R", "acme/widgets"],
        &log,
        line,
    );
    assert_eq!(output.stderr, line.as_bytes());
    assert_eq!(output.status.code(), Some(1));
    let found = records(&log);
    assert_eq!(found.len(), 1);
    let (_, receipt) = &found[0];
    assert_eq!(receipt["refusal"], "unknown");
    assert_eq!(receipt["refusal_stderr"], line.trim_end());
}

/// What stock gh 2.98.0 writes to stderr under `GH_DEBUG=api` for one
/// request to `url` that GitHub answered with `status` and `headers` and the
/// JSON `body`, which gh prints indented. The request's own headers are cut
/// to two; gh prints the `Authorization` value as blocks.
fn gh_trace(url: &str, status: &str, headers: &[&str], body: &serde_json::Value) -> String {
    use std::fmt::Write as _;
    let mut trace = format!(
        "* Request at 2026-12-30 16:09:33.310425259 +0000 UTC m=+0.100225063\n\
         * Request to {url}\n\
         > POST /graphql HTTP/1.1\n\
         > Authorization: token \u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\n\
         \n\
         < HTTP/1.1 {status}\n"
    );
    for header in headers {
        writeln!(trace, "< {header}").expect("format header line");
    }
    writeln!(
        trace,
        "\n{}\n\n* Request took 6.60813ms",
        serde_json::to_string_pretty(body).expect("format body")
    )
    .expect("format trace");
    trace
}

/// `knives_gh_command`, recording under `root/calls`, whose gh writes
/// `trace` to its stderr when its `GH_DEBUG` asks for the HTTP trace, then
/// `stderr`, and exits 1. gh's `GH_DEBUG`, or `unset`, is left in
/// `root/gh-debug`.
fn traced_call(root: &Path, args: &[&str], trace: &str, stderr: &str) -> Command {
    let command = knives_gh_command(
        root,
        args,
        &[("KNIVES_GH_CALL_LOG_DIR", &root.join("calls"))],
        &[("OMP_SESSION_ID", SESSION)],
    );
    fs::write(root.join("trace"), trace).expect("write trace");
    fs::write(root.join("refusal"), stderr).expect("write refusal text");
    fs::write(
        root.join("gh"),
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"${{GH_DEBUG-unset}}\" > '{debug}'\nprintf 'gh output\\n'\ncase \"${{GH_DEBUG-}}\" in *api*) cat '{trace}' >&2 ;; esac\ncat '{refusal}' >&2\nexit 1\n",
            debug = root.join("gh-debug").display(),
            trace = root.join("trace").display(),
            refusal = root.join("refusal").display(),
        ),
    )
    .expect("write traced gh");
    command
}

fn rate_limited_trace(errors: &serde_json::Value) -> String {
    gh_trace(
        "http://api.github.localhost/graphql",
        "200 OK",
        &[
            "Content-Type: application/json; charset=utf-8",
            "Set-Cookie: not-for-the-receipt",
            "X-Ratelimit-Remaining: 0",
            "X-Ratelimit-Resource: graphql",
        ],
        &serde_json::json!({"data": null, "errors": errors}),
    )
}

#[test]
fn a_typed_refusal_reads_github_s_answer_from_gh_s_trace_and_relays_only_gh_s_lines() {
    // Given: an agent's `gh pr list` that GitHub refused with a GraphQL
    // RATE_LIMITED error after an unrelated one, which gh joins into one line.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let trace = rate_limited_trace(&serde_json::json!([
        {"type": "NOT_FOUND", "message": "Invalid label"},
        {"type": "RATE_LIMITED", "message": "API rate limit already exceeded for installation ID 170684165."},
    ]));
    let line =
        "GraphQL: Invalid label, API rate limit already exceeded for installation ID 170684165.\n";

    // When: knives runs it.
    let output = traced_call(
        scratch.path(),
        &["pr", "list", "-R", "acme/widgets"],
        &trace,
        line,
    )
    .output()
    .expect("run knives gh");

    // Then: knives asked gh for its trace, and the caller gets gh's output
    // as gh writes it without that trace.
    assert_eq!(
        fs::read_to_string(scratch.path().join("gh-debug")).expect("gh's GH_DEBUG"),
        "api\n"
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"gh output\n");
    assert_eq!(String::from_utf8_lossy(&output.stderr), line);

    // And: the record holds GitHub's status, rate headers and body, and
    // names the limit from the body's error type.
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    let (_, receipt) = &found[0];
    assert_eq!(receipt["refusal"], "graphql");
    assert_eq!(receipt["http_status"], 200);
    assert_eq!(
        receipt["rate_limit_headers"],
        serde_json::json!({"x-ratelimit-remaining": "0", "x-ratelimit-resource": "graphql"})
    );
    assert_eq!(
        receipt["response_headers_unavailable_reason"],
        serde_json::Value::Null
    );
    assert!(
        receipt["response_body"]
            .as_str()
            .expect("stored body")
            .contains("RATE_LIMITED"),
        "{receipt}"
    );
    assert_eq!(receipt["refusal_stderr"], line.trim_end());
    assert!(!receipt.to_string().contains("not-for-the-receipt"));
    assert!(!receipt.to_string().contains(TOKEN));
}

#[test]
fn a_traced_graphql_error_that_only_quotes_limit_wording_is_no_refusal() {
    // Given: a typed call GitHub answered with an ordinary GraphQL error
    // whose message quotes a limit's words after a comma.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let trace = rate_limited_trace(&serde_json::json!([
        {"type": "NOT_FOUND", "message": "Invalid label, API rate limit exceeded, for this query"},
    ]));
    let line = "GraphQL: Invalid label, API rate limit exceeded, for this query\n";

    // When: knives runs it.
    let output = traced_call(
        scratch.path(),
        &["pr", "list", "-R", "acme/widgets"],
        &trace,
        line,
    )
    .output()
    .expect("run knives gh");

    // Then: the error's type, not its words, decides: no refusal.
    assert_eq!(String::from_utf8_lossy(&output.stderr), line);
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["refusal"], serde_json::Value::Null);
    assert_eq!(found[0].1["http_status"], 200);
}

#[test]
fn a_traced_rest_refusal_keeps_its_status_headers_and_class() {
    // Given: an agent's `gh run list` that GitHub refused with HTTP 403 and
    // its primary limit's headers.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let url = "http://api.github.localhost/repos/acme/widgets/actions/runs?exclude_pull_requests=true&per_page=20";
    let trace = gh_trace(
        url,
        "403 Forbidden",
        &[
            "Content-Type: application/json; charset=utf-8",
            "X-Ratelimit-Remaining: 0",
            "X-Ratelimit-Reset: 1798650000",
            "X-Ratelimit-Resource: core",
        ],
        &serde_json::json!({
            "message": "API rate limit exceeded for installation ID 170684165.",
            "documentation_url": "https://docs.github.com/rest",
        }),
    );
    let line = format!(
        "failed to get runs: HTTP 403: API rate limit exceeded for installation ID 170684165. ({url})\n"
    );

    // When: knives runs it.
    let output = traced_call(
        scratch.path(),
        &["run", "list", "-R", "acme/widgets"],
        &trace,
        &line,
    )
    .output()
    .expect("run knives gh");

    // Then: the caller gets gh's line alone, and the record GitHub's answer.
    assert_eq!(String::from_utf8_lossy(&output.stderr), line);
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    let (_, receipt) = &found[0];
    assert_eq!(receipt["refusal"], "primary");
    assert_eq!(receipt["http_status"], 403);
    assert_eq!(
        receipt["rate_limit_headers"],
        serde_json::json!({
            "x-ratelimit-remaining": "0",
            "x-ratelimit-reset": "1798650000",
            "x-ratelimit-resource": "core",
        })
    );
    assert_eq!(receipt["rate_limit_resource"], serde_json::Value::Null);
}

#[test]
fn an_opaque_credential_echoed_in_a_traced_response_is_scrubbed() {
    // Given: an agent's typed call on an inherited opaque credential, whose
    // refusal GitHub echoes in a header and in the body.
    const CREDENTIAL: &str = "FixtureOpaqueTracedCredential";
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let trace = gh_trace(
        "http://api.github.localhost/repos/acme/widgets/actions/runs",
        "403 Forbidden",
        &[
            &format!("X-Github-Request-Id: {CREDENTIAL}"),
            "X-Ratelimit-Remaining: 0",
        ],
        &serde_json::json!({"message": format!("API rate limit exceeded for {CREDENTIAL}.")}),
    );
    let line = format!(
        "failed to get runs: HTTP 403: API rate limit exceeded for {CREDENTIAL}. (http://api.github.localhost/repos/acme/widgets/actions/runs)\n"
    );
    let mut command = traced_call(
        scratch.path(),
        &["run", "list", "-R", "acme/widgets"],
        &trace,
        &line,
    );
    command.env("GH_TOKEN", CREDENTIAL);

    // When: knives runs it.
    let output = command.output().expect("run knives gh");

    // Then: the record names the limit and holds no byte of the credential.
    assert_eq!(output.status.code(), Some(1));
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    let (_, receipt) = &found[0];
    assert_eq!(receipt["token_source"], "GH_TOKEN");
    assert_eq!(receipt["refusal"], "primary");
    assert!(
        !receipt.to_string().contains(CREDENTIAL),
        "receipt retained the credential: {receipt}"
    );
}

#[test]
fn a_trace_the_caller_asked_for_reaches_the_caller_and_the_record() {
    // Given: an agent's typed call whose caller set GH_DEBUG for gh's trace.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let trace = rate_limited_trace(&serde_json::json!([
        {"type": "RATE_LIMITED", "message": "API rate limit already exceeded for installation ID 170684165."},
    ]));
    let line = "GraphQL: API rate limit already exceeded for installation ID 170684165.\n";
    let mut command = traced_call(
        scratch.path(),
        &["pr", "list", "-R", "acme/widgets"],
        &trace,
        line,
    );
    command.env("GH_DEBUG", "api,oauth");

    // When: knives runs it.
    let output = command.output().expect("run knives gh");

    // Then: gh got the caller's value, the caller gets the trace, and the
    // record still reads it.
    assert_eq!(
        fs::read_to_string(scratch.path().join("gh-debug")).expect("gh's GH_DEBUG"),
        "api,oauth\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("{trace}{line}")
    );
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["refusal"], "graphql");
    assert_eq!(found[0].1["http_status"], 200);
}

#[test]
fn gh_s_trace_is_asked_for_only_by_an_agent_s_call_that_reads_it() {
    let trace = rate_limited_trace(&serde_json::json!([
        {"type": "RATE_LIMITED", "message": "API rate limit already exceeded for installation ID 170684165."},
    ]));
    let line = "GraphQL: API rate limit already exceeded for installation ID 170684165.\n";
    for (args, agent, debug, expected) in [
        // A caller's GH_DEBUG without the HTTP trace is left as it is.
        (&["pr", "list"][..], true, Some("1"), "1"),
        // A command whose debug output knives does not read.
        (&["codespace", "list"][..], true, None, "unset"),
        // A person's call keeps no record, so it needs no trace.
        (&["pr", "list"][..], false, None, "unset"),
    ] {
        let scratch = tempfile::tempdir().expect("scratch");
        let log = scratch.path().join("calls");
        let mut command = traced_call(scratch.path(), args, &trace, line);
        // An inherited token: no App route, so knives writes no routing line.
        command.env("GH_TOKEN", "FixtureTraceGate");
        if !agent {
            command.env_remove("OMP_SESSION_ID");
        }
        if let Some(debug) = debug {
            command.env("GH_DEBUG", debug);
        }
        let output = command.output().expect("run knives gh");
        assert_eq!(
            fs::read_to_string(scratch.path().join("gh-debug")).expect("gh's GH_DEBUG"),
            format!("{expected}\n"),
            "{args:?} agent={agent} debug={debug:?}"
        );
        assert_eq!(String::from_utf8_lossy(&output.stderr), line, "{args:?}");
        let found = records(&log);
        if agent {
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(found[0].1["refusal"], "unknown", "{args:?}");
            assert_eq!(
                found[0].1["response_headers_unavailable_reason"],
                "gh typed command exposes no response headers",
                "{args:?}"
            );
        } else {
            assert!(found.is_empty(), "{found:?}");
        }
    }
}

#[test]
fn a_watch_stopped_by_sigterm_keeps_the_answer_gh_s_trace_showed() {
    // Given: an agent's watch whose gh traces a refused request, reports it,
    // then keeps running.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let trace = gh_trace(
        "http://api.github.localhost/repos/acme/widgets/actions/runs/9",
        "403 Forbidden",
        &["Retry-After: 60"],
        &serde_json::json!({"message": "You have exceeded a secondary rate limit."}),
    );
    let line = "failed to get run: HTTP 403: You have exceeded a secondary rate limit. (http://api.github.localhost/repos/acme/widgets/actions/runs/9)\n";
    let mut knives = traced_call(scratch.path(), WATCH, &trace, line);
    let started = scratch.path().join("started");
    let gh = scratch.path().join("gh");
    let script = fs::read_to_string(&gh).expect("read traced gh");
    fs::write(
        &gh,
        script.replace(
            "exit 1\n",
            &format!("sleep 0.5\n: > '{}'\nsleep 3\nexit 7\n", started.display()),
        ),
    )
    .expect("write watching gh");
    let mut child = knives
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start knives gh");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !started.exists() {
        assert!(std::time::Instant::now() < deadline, "gh never started");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // When: knives gets SIGTERM, as from a tool's timeout.
    kill("-TERM", &child.id().to_string());
    child.wait().expect("wait for knives");

    // Then: the record the signal wrote holds GitHub's answer from the trace.
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    let (_, receipt) = &found[0];
    assert_eq!(receipt["exit_code"], 143);
    assert_eq!(receipt["refusal"], "secondary");
    assert_eq!(receipt["http_status"], 403);
    assert_eq!(
        receipt["rate_limit_headers"],
        serde_json::json!({"retry-after": "60"})
    );
}

#[test]
fn statusless_graphql_refusals_without_a_response_are_unknown() {
    for line in [
        "GraphQL: You have exceeded a secondary rate limit.\n",
        "GraphQL: API rate limit exceeded for installation ID 170684165.\n",
        "GraphQL: You have exceeded your primary rate limit.\n",
        "GraphQL: Unrelated field was unavailable., You have exceeded a secondary rate limit.\n",
        "GraphQL: Unrelated field was unavailable., API rate limit exceeded for installation ID 170684165.\n",
        "could not list pull requests: GraphQL: API rate limit exceeded., You have exceeded a secondary rate limit.\n",
    ] {
        let scratch = tempfile::tempdir().expect("scratch");
        let log = scratch.path().join("calls");
        let output = refused_call(
            scratch.path(),
            &["pr", "list", "-R", "acme/widgets"],
            &log,
            line,
        );
        assert_eq!(output.stderr, line.as_bytes());
        let found = records(&log);
        assert_eq!(found.len(), 1);
        let (_, receipt) = &found[0];
        assert_eq!(receipt["refusal"], "unknown", "{line}");
        assert_eq!(receipt["http_status"], serde_json::Value::Null);
        assert_eq!(receipt["refusal_stderr"], line.trim_end());
        assert_eq!(receipt["rate_limit_resource"], "graphql", "typed resource");
        assert_eq!(
            receipt.get("rate_limit_headers"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(
            receipt["response_headers_unavailable_reason"],
            "gh's trace shows no response to this call"
        );
        assert_eq!(receipt["profile"], "agent");
        assert_eq!(receipt["owner"], "acme");
        assert_eq!(receipt["token"], "installation");
        assert!(!receipt.to_string().contains(TOKEN));
    }
}

#[test]
fn typed_graphql_refusal_with_http_status_keeps_the_budget() {
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let stderr = "HTTP 403: API rate limit exceeded for installation ID 170684165. (https://forge.example/api/graphql)\n";
    let output = refused_call(
        scratch.path(),
        &["pr", "list", "-R", "acme/widgets"],
        &log,
        stderr,
    );
    assert_eq!(output.stderr, stderr.as_bytes());
    let found = records(&log);
    assert_eq!(found.len(), 1);
    let (_, receipt) = &found[0];
    assert_eq!(receipt["http_status"], 403);
    assert_eq!(receipt["refusal"], "primary");
    assert_eq!(
        receipt["rate_limit_resource"], "graphql",
        "typed HTTP GraphQL resource"
    );
    assert_eq!(
        receipt.get("rate_limit_headers"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(
        receipt["response_headers_unavailable_reason"],
        "gh's trace shows no response to this call"
    );
}

#[test]
fn long_typed_http_refusal_reads_graphql_url_from_stderr_tail() {
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let stderr = format!(
        "HTTP 403: API rate limit exceeded for installation ID 170684165. {} (https://forge.example/api/graphql)\n",
        "detail ".repeat(2_000),
    );
    let output = refused_call(
        scratch.path(),
        &["pr", "view", "7", "-R", "forge.example/acme/widgets"],
        &log,
        &stderr,
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, stderr.as_bytes());
    let found = records(&log);
    assert_eq!(found.len(), 1);
    let (_, receipt) = &found[0];
    assert_eq!(receipt["http_status"], 403);
    assert_eq!(receipt["refusal"], "primary");
    assert_eq!(
        receipt.get("rate_limit_headers"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(
        receipt["response_headers_unavailable_reason"],
        "gh's trace shows no response to this call"
    );
    assert_eq!(
        receipt["rate_limit_resource"], "graphql",
        "GraphQL URL in stderr tail"
    );
}

#[test]
fn credential_source_follows_the_selected_hosts_precedence() {
    let secrets = [
        ("GH_TOKEN", "FixturePublicFirst"),
        ("GITHUB_TOKEN", "FixturePublicFallback"),
        ("GH_ENTERPRISE_TOKEN", "FixtureEnterpriseFirst"),
        ("GITHUB_ENTERPRISE_TOKEN", "FixtureEnterpriseFallback"),
    ];
    let mut mismatches = Vec::new();
    // With GH_TOKEN unset, knives exports the token the helper mints as
    // GH_TOKEN, which outranks GITHUB_TOKEN; gh sends it to no enterprise host.
    for (host, active, expected, token) in [
        (
            "forge.example",
            &[2][..],
            "GH_ENTERPRISE_TOKEN",
            "inherited",
        ),
        (
            "forge.example",
            &[0, 1, 2, 3],
            "GH_ENTERPRISE_TOKEN",
            "inherited",
        ),
        (
            "forge.example",
            &[0, 1, 3],
            "GITHUB_ENTERPRISE_TOKEN",
            "inherited",
        ),
        // gh reaches the github.localhost family over plain http, so knives
        // refuses it; a *.ghe.com host gets https and the GH_TOKEN family.
        // knives mints no github.com App token for it, also in this agent
        // session that requires no token, so gh sends the caller's
        // GITHUB_TOKEN when GH_TOKEN is unset.
        ("example.ghe.com", &[0, 1, 2, 3], "GH_TOKEN", "inherited"),
        ("example.ghe.com", &[0, 2, 3], "GH_TOKEN", "inherited"),
        ("example.ghe.com", &[1, 2, 3], "GITHUB_TOKEN", "inherited"),
        ("forge.example", &[], "gh_config", "gh_config"),
    ] {
        let scratch = tempfile::tempdir().expect("scratch");
        let root = scratch.path();
        let log = root.join("calls");
        let mut command = knives_gh_command(
            root,
            &["api", "--hostname", host, "rate_limit"],
            &[("KNIVES_GH_CALL_LOG_DIR", &log)],
            &[("OMP_SESSION_ID", SESSION)],
        );
        command.env("GH_REPO", format!("{host}/acme/widgets"));
        for (index, (variable, value)) in secrets.iter().enumerate() {
            if active.contains(&index) {
                command.env(variable, value);
            } else {
                command.env_remove(variable);
            }
        }
        fs::write(
            root.join("gh"),
            "#!/bin/sh\nprintf 'HTTP/1.1 403 Forbidden\\r\\nX-RateLimit-Remaining: 0\\r\\n\\r\\n{}'\nprintf 'gh: API rate limit exceeded (HTTP 403)\\n' >&2\nexit 1\n",
        ).expect("write authenticated refusal fixture");
        let output = command.output().expect("run knives gh");
        assert_eq!(output.status.code(), Some(1));
        let found = records(&log);
        assert_eq!(found.len(), 1);
        let (_, receipt) = &found[0];
        assert_eq!(receipt["refusal"], "primary");
        for (_, value) in secrets {
            assert!(!receipt.to_string().contains(value));
        }
        if receipt["token_source"] != expected
            || (token != "gh_config" && receipt["token"] != token)
        {
            mismatches.push(format!(
                "{host} {active:?}: expected {expected}, got {} ({})",
                receipt["token_source"], receipt["token"]
            ));
        }
    }
    assert!(
        mismatches.is_empty(),
        "wrong credential source: {mismatches:?}"
    );
}

#[test]
fn a_public_pull_request_url_keeps_its_host_over_the_enterprise_default() {
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let mut command = knives_gh_command(
        scratch.path(),
        &[
            "pr",
            "view",
            concat!("https://github", ".com/acme/widgets/pull/7"),
        ],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION), ("GH_HOST", "forge.example")],
    );
    command
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env("GH_ENTERPRISE_TOKEN", "SyntheticWrongHost");
    assert_eq!(
        command.output().expect("run knives gh").status.code(),
        Some(7)
    );
    let found = records(&log);
    assert_eq!(found.len(), 1);
    let (_, receipt) = &found[0];
    assert_eq!(
        receipt["profile"], "agent",
        "public URL must route its App token"
    );
    assert_eq!(receipt["owner"], "acme");
    assert_eq!(receipt["token"], "installation");
    assert_eq!(receipt["token_source"], "GH_TOKEN");
    assert!(!receipt.to_string().contains("SyntheticWrongHost"));
}

#[test]
fn explicit_authorization_takes_precedence_over_environment_authentication() {
    let mut incorrect = Vec::new();
    for args in [
        &[
            "api",
            "repos/acme/widgets",
            "-H=Authorization: Basic SyntheticHeader",
        ][..],
        &[
            "api",
            "https://fixture:SyntheticUserInfo@forge.example/api/v3/rate_limit",
        ],
    ] {
        let scratch = tempfile::tempdir().expect("scratch");
        let log = scratch.path().join("calls");
        let mut command = knives_gh_command(
            scratch.path(),
            args,
            &[("KNIVES_GH_CALL_LOG_DIR", &log)],
            &[("OMP_SESSION_ID", SESSION)],
        );
        command
            .env("GH_TOKEN", "SyntheticPublic")
            .env("GH_ENTERPRISE_TOKEN", "SyntheticEnterprise");
        assert_eq!(
            command.output().expect("run knives gh").status.code(),
            Some(7)
        );
        let found = records(&log);
        assert_eq!(found.len(), 1);
        let (_, receipt) = &found[0];
        assert!(!receipt.to_string().contains("Synthetic"));
        if receipt["token_source"] != "authorization_header" {
            incorrect.push(receipt["token_source"].clone());
        }
    }
    assert!(
        incorrect.is_empty(),
        "explicit auth precedence: {incorrect:?}"
    );
}

#[test]
fn an_explicitly_empty_gh_token_in_an_agent_session_is_routed_as_if_unset() {
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let mut command = knives_gh_command(
        scratch.path(),
        &["api", "repos/acme/widgets"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION), ("GH_TOKEN", "")],
    );
    command.env_remove("GITHUB_TOKEN");
    // gh reads an empty GH_TOKEN as unset and would send the agent config's
    // placeholder login, so in an agent session knives routes the call.
    assert_eq!(
        command.output().expect("run knives gh").status.code(),
        Some(7)
    );
    let found = records(&log);
    assert_eq!(found.len(), 1);
    let (_, receipt) = &found[0];
    assert_eq!(receipt["profile"], "agent");
    assert_eq!(receipt["owner"], "acme");
    assert_eq!(receipt["token"], "installation");
}

#[test]
fn an_empty_first_authorization_header_uses_the_environment_token() {
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let output = knives_gh(
        scratch.path(),
        &[
            "api",
            "user",
            "-H",
            "Authorization:",
            "--header=authorization: token SyntheticSecond",
        ],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[
            ("OMP_SESSION_ID", SESSION),
            ("GH_HOST", "example.ghe.com"),
            ("GH_TOKEN", "SyntheticEnvironment"),
        ],
    );
    assert_eq!(output.status.code(), Some(7));
    let found = records(&log);
    assert_eq!(found.len(), 1);
    let (_, receipt) = &found[0];
    assert_eq!(
        receipt["token_source"], "GH_TOKEN",
        "first Authorization header decides"
    );
    assert!(!receipt.to_string().contains("Synthetic"));
}

#[test]
fn an_attached_repository_flag_uses_the_enterprise_token() {
    let scratch = tempfile::tempdir().expect("scratch");
    let root = scratch.path();
    let log = root.join("calls");
    let mut command = knives_gh_command(
        root,
        &["pr", "list", "-Rforge.example/acme/widgets"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log), ("GH_CONFIG_DIR", root)],
        &[
            ("OMP_SESSION_ID", SESSION),
            ("GH_TOKEN", "SyntheticPublic"),
            ("GH_ENTERPRISE_TOKEN", "SyntheticEnterprise"),
        ],
    );
    command.env_remove("GH_HOST").env_remove("GH_REPO");
    assert_eq!(
        command.output().expect("run knives gh").status.code(),
        Some(7)
    );
    let found = records(&log);
    assert_eq!(found.len(), 1);
    let (_, receipt) = &found[0];
    assert_eq!(
        receipt["token_source"], "GH_ENTERPRISE_TOKEN",
        "attached -R chooses its host"
    );
    assert!(!receipt.to_string().contains("Synthetic"));
}

const APP_ROUTE_FLAG_CASES: &[(&str, &[&str], &str)] = &[
    (
        "literal template",
        &[
            "pr",
            "view",
            "7",
            "--json",
            "number",
            "--template",
            "-Rother-owner/widgets",
        ],
        "acme",
    ),
    (
        "double dash as template value",
        &[
            "pr",
            "view",
            "7",
            "--json",
            "number",
            "--template",
            "--",
            "-Rother-owner/widgets",
        ],
        "other-owner",
    ),
    (
        "URL as grouped template value",
        &[
            "pr",
            "list",
            "-dt",
            concat!("https://github", ".com/other-owner/widgets/pull/7"),
            "--json",
            "number",
        ],
        "acme",
    ),
    (
        "repo spelling as label value",
        &["pr", "list", "-l", "-Rother-owner/widgets"],
        "acme",
    ),
    (
        "last repository flag",
        &[
            "pr",
            "list",
            "-Rother-owner/widgets",
            "-R",
            "final-owner/widgets",
        ],
        "final-owner",
    ),
    (
        "repo spelling in attached branch name",
        &[
            "issue",
            "develop",
            "7",
            "-Racme/widgets",
            "-nxRother-owner/widgets",
        ],
        "acme",
    ),
    (
        "double dash as template value before subcommand",
        &[
            "pr",
            "--template",
            "--",
            "view",
            "7",
            "--json",
            "number",
            "-Rother-owner/widgets",
        ],
        "other-owner",
    ),
];

#[test]
fn an_attached_repo_spelling_in_a_template_keeps_the_checkout_app_route() {
    let scratch = tempfile::tempdir().expect("scratch");
    let root = scratch.path();
    let log = root.join("calls");
    for args in [
        &["init", "-q"][..],
        &[
            "remote",
            "add",
            "origin",
            concat!("https://github", ".com/acme/widgets.git"),
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .expect("start git")
                .success(),
            "{args:?}"
        );
    }
    let mut wrong_owners = Vec::new();
    for (index, &(name, args, owner)) in APP_ROUTE_FLAG_CASES.iter().enumerate() {
        let log = log.join(index.to_string());
        let mut command = knives_gh_command(
            root,
            args,
            &[("KNIVES_GH_CALL_LOG_DIR", &log), ("GH_CONFIG_DIR", root)],
            &[("OMP_SESSION_ID", SESSION)],
        );
        for name in ["GH_HOST", "GH_REPO", "GH_TOKEN", "GITHUB_TOKEN"] {
            command.env_remove(name);
        }
        assert_eq!(
            command.output().expect("run knives gh").status.code(),
            Some(7)
        );
        let found = records(&log);
        assert_eq!(found.len(), 1);
        let (_, receipt) = &found[0];
        assert_eq!(receipt["profile"], "agent");
        assert_eq!(receipt["token"], "installation");
        if receipt["owner"] != owner {
            wrong_owners.push(format!(
                "{name}: expected {owner}, got {}",
                receipt["owner"]
            ));
        }
    }
    assert!(
        wrong_owners.is_empty(),
        "flag values changed App routes: {wrong_owners:?}"
    );
}

#[test]
fn an_enterprise_default_filters_out_a_public_remote_marker() {
    let scratch = tempfile::tempdir().expect("scratch");
    let root = scratch.path();
    let log = root.join("calls");
    fs::write(
        root.join("hosts.yml"),
        "forge.example:\n    user: fixture\n",
    )
    .expect("write sole Enterprise host");
    for args in [
        &["init", "-q"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://forge.example/acme/widgets.git",
        ],
        &[
            "remote",
            "add",
            "upstream",
            concat!("https://github", ".com/acme/widgets.git"),
        ],
        &["config", "--local", "remote.upstream.gh-resolved", "base"],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .expect("start git")
                .success(),
            "{args:?}"
        );
    }
    let mut command = knives_gh_command(
        root,
        &["pr", "list"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log), ("GH_CONFIG_DIR", root)],
        &[
            ("OMP_SESSION_ID", SESSION),
            ("GH_TOKEN", "SyntheticPublic"),
            ("GH_ENTERPRISE_TOKEN", "SyntheticEnterprise"),
        ],
    );
    command.env_remove("GH_HOST").env_remove("GH_REPO");
    assert_eq!(
        command.output().expect("run knives gh").status.code(),
        Some(7)
    );
    let found = records(&log);
    assert_eq!(found.len(), 1);
    let (_, receipt) = &found[0];
    assert_eq!(
        receipt["token_source"], "GH_ENTERPRISE_TOKEN",
        "stock default-host filter excludes the public marker"
    );
    assert!(!receipt.to_string().contains("Synthetic"));
}

#[cfg(target_os = "linux")]
#[test]
fn captured_api_stdout_write_failure_exits_nonzero() {
    let scratch = tempfile::tempdir().expect("scratch");
    let root = scratch.path();
    let log = root.join("calls");
    let mut command = knives_gh_command(
        root,
        &["api", "repos/acme/widgets"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    );
    fs::write(root.join("gh"), "#!/bin/sh\nprintf 'HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\n\\r\\n{}\\n'\n").expect("write stdout fixture");
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .expect("open /dev/full");
    let result = command.stdout(full).output().expect("run knives gh");
    assert!(
        !result.status.success(),
        "stdout write failure reported success"
    );
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("stdout"),
        "{result:?}"
    );
    let found = records(&log);
    assert_eq!(found.len(), 1);
    assert_eq!(
        found[0].1["exit_code"],
        result.status.code().expect("normal exit")
    );
}

/// Spawns `command` with stdout and stderr piped, reads a few bytes of its
/// stdout, closes that pipe as `| head -c 16` does, and waits.
fn read_a_little_then_close(command: &mut Command) -> Output {
    use std::io::Read as _;
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start the writer");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut first = [0_u8; 16];
    stdout.read_exact(&mut first).expect("read the first bytes");
    drop(stdout);
    child.wait_with_output().expect("wait for the writer")
}

#[test]
fn a_captured_api_call_whose_reader_closes_stdout_ends_as_gh_does_without_knives() {
    use std::os::unix::process::ExitStatusExt as _;
    // Given: a gh whose `gh api` answer is longer than a pipe holds, and
    // which, as gh does, dies by SIGPIPE when it writes to a closed stdout.
    let scratch = tempfile::tempdir().expect("scratch");
    let root = scratch.path();
    let log = root.join("calls");
    let mut command = knives_gh_command(
        root,
        &["api", "repos/acme/widgets"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    );
    fs::write(
        root.join("gh"),
        "#!/bin/sh\nprintf 'HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\n\\r\\n'\nexec head -c 8388608 /dev/zero\n",
    )
    .expect("write long gh");

    // When: the caller reads a little of knives' stdout and closes it, and
    // the same of gh's own stdout, as when gh writes to the caller itself.
    let knives = read_a_little_then_close(&mut command);
    let alone = read_a_little_then_close(&mut Command::new(root.join("gh")));

    // Then: knives exits as the shell reports gh's end, and says no more than
    // gh does; the record holds that exit.
    let signal = alone.status.signal().expect("gh ended by a signal");
    assert_eq!(signal, 13, "{alone:?}");
    assert_eq!(knives.status.code(), Some(128 + signal), "{knives:?}");
    assert_eq!(
        String::from_utf8_lossy(&knives.stderr),
        String::from_utf8_lossy(&alone.stderr)
    );
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["exit_code"], 141);
}

#[test]
fn a_watch_restart_s_fresh_token_is_kept_out_of_the_record() {
    // Given: an agent's watch that outlives its window (one second), whose
    // fresh token is opaque, and whose second run's refusal names it.
    const RENEWED: &str = "OpaqueRenewedWatchCred";
    let scratch = tempfile::tempdir().expect("scratch");
    let root = scratch.path();
    let log = root.join("calls");
    let mut command = knives_gh_command(
        root,
        WATCH,
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    );
    command.env("KNIVES_GH_WATCH_RESTART_SECS", "1");
    for name in ["GH_HOST", "GH_REPO", "GH_TOKEN", "GITHUB_TOKEN"] {
        command.env_remove(name);
    }
    let runs = root.join("runs");
    let mints = root.join("mints");
    fs::write(
        root.join("gh"),
        format!(
            "#!/bin/sh\nn=$(($(cat '{runs}' 2>/dev/null || echo 0) + 1))\necho \"$n\" > '{runs}'\nif [ \"$n\" -gt 1 ]; then printf 'failed to get run: HTTP 403: API rate limit exceeded for installation ID 170684165. Seen %s (https://api.github.com/repos/acme/widgets/actions/runs/9)\\n' \"$GH_TOKEN\" >&2; exit 1; fi\nexec sleep 3\n",
            runs = runs.display()
        ),
    )
    .expect("write watching gh");
    fs::write(
        root.join("gh-app-token"),
        format!(
            "#!/bin/sh\ncat >/dev/null\nn=$(($(cat '{mints}' 2>/dev/null || echo 0) + 1))\necho \"$n\" > '{mints}'\nif [ \"$n\" -gt 1 ]; then t={RENEWED}; else t={TOKEN}; fi\nprintf 'username=x-access-token\\npassword=%s\\n' \"$t\"\n",
            mints = mints.display()
        ),
    )
    .expect("write counting gh-app-token");

    // When: knives runs it.
    let output = command.output().expect("run knives gh");

    // Then: gh's second run reported its refusal, and the record names it
    // without the token that run used.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(RENEWED), "{stderr}");
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["refusal"], "primary");
    assert_eq!(found[0].1["http_status"], 403);
    assert!(!every_byte(&log).contains(RENEWED), "{found:?}");
}

#[test]
fn a_refused_request_s_answer_outlasts_a_later_request_that_succeeded() {
    // Given: an agent's typed call whose first request GitHub refused with
    // its primary limit's headers and whose next request it answered.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let url = "http://api.github.localhost/repos/acme/widgets/actions/runs";
    let refused = gh_trace(
        url,
        "403 Forbidden",
        &[
            "Content-Type: application/json; charset=utf-8",
            "X-Ratelimit-Remaining: 0",
            "X-Ratelimit-Resource: core",
        ],
        &serde_json::json!({"message": "API rate limit exceeded for installation ID 170684165."}),
    );
    let answered = gh_trace(
        "http://api.github.localhost/repos/acme/widgets",
        "200 OK",
        &["Content-Type: application/json; charset=utf-8"],
        &serde_json::json!({"name": "widgets"}),
    );
    let line = format!(
        "failed to get runs: HTTP 403: API rate limit exceeded for installation ID 170684165. ({url})\n"
    );

    // When: knives runs it.
    let output = traced_call(
        scratch.path(),
        &["run", "list", "-R", "acme/widgets"],
        &format!("{refused}{answered}"),
        &line,
    )
    .output()
    .expect("run knives gh");

    // Then: the record keeps the refusal's status and headers.
    assert_eq!(String::from_utf8_lossy(&output.stderr), line);
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    let (_, receipt) = &found[0];
    assert_eq!(receipt["refusal"], "primary");
    assert_eq!(receipt["http_status"], 403);
    assert_eq!(
        receipt["rate_limit_headers"],
        serde_json::json!({"x-ratelimit-remaining": "0", "x-ratelimit-resource": "core"})
    );
}

#[test]
fn refusal_receipts_keep_only_scrubbed_error_fields() {
    let message = "API rate limit exceeded for installation ID 170684165. See https://signed-user:fixture-password@api.example.test/help?signature=fixture-signature before retrying. ghp_fixture_token Bearer opaque-bearer token opaque-token access_token=opaque-query echo-request-fixture";
    let rest = serde_json::json!({
        "message": message,
        "documentation_url": "https://docs.example.test/limits?signature=fixture-signature",
        "status": "403",
        "debug": "unlisted-echo-fixture",
    })
    .to_string();
    let graphql = serde_json::json!({
        "errors": [{"type":"RATE_LIMITED", "message":message, "extensions":{"details":"unlisted-echo-fixture"}}],
        "data": {"secret":"unlisted-echo-fixture"},
    }).to_string();
    for (endpoint, status, body) in [
        ("repos/acme/widgets", 403, rest.as_str()),
        ("graphql", 200, graphql.as_str()),
    ] {
        let stderr = if status == 403 {
            format!("gh: {message} (HTTP 403)\n")
        } else {
            format!("gh: {message}\n")
        };
        let receipt = api_refusal_receipt(
            &[
                "api",
                endpoint,
                "-f",
                r#"query={repository(owner:"acme",name:"widgets"){id}}"#,
                "-f",
                "private=echo-request-fixture",
            ],
            ApiRefusal {
                status,
                body,
                stderr: &stderr,
            },
            &serde_json::json!({"x-ratelimit-remaining":"0"}),
        );
        let saved = receipt.to_string();
        for secret in [
            "signed-user",
            "fixture-password",
            "fixture-signature",
            "ghp_fixture_token",
            "opaque-bearer",
            "opaque-token",
            "opaque-query",
            "echo-request-fixture",
            "unlisted-echo-fixture",
        ] {
            assert!(!saved.contains(secret), "receipt leaked planted {secret}");
        }
        for evidence in [&receipt["response_body"], &receipt["refusal_stderr"]] {
            assert!(
                evidence
                    .to_string()
                    .contains("API rate limit exceeded for installation ID 170684165")
            );
        }
        assert!(saved.contains("https://api.example.test/help"));
    }
}

#[test]
fn refusal_receipts_remove_encoded_and_multiline_credentials() {
    let evidence = "API rate limit exceeded for installation ID 170684165.";
    let message = format!(
        "{evidence}\n{{\"access_token\":\"NestedFakeValue\"}}; ghp%5FFakeEncodedValue;\
         %67%68%70%5fFullyEncodedFakeValue; Bearer\nFakeBearerOnNextLine;\
         ghp_FAKEFIRST\nFakeTokenTail\nAnotherTokenTail\n{evidence}"
    );
    let body = serde_json::json!({"message": message}).to_string();
    let receipt = api_refusal_receipt(
        &["api", "repos/acme/widgets"],
        ApiRefusal {
            status: 403,
            body: &body,
            stderr: "gh: API rate limit exceeded (HTTP 403)\n",
        },
        &serde_json::json!({}),
    );
    let saved = receipt["response_body"].as_str().expect("stored JSON");
    let leaked: Vec<_> = [
        "NestedFakeValue",
        "FakeEncodedValue",
        "FullyEncodedFakeValue",
        "FakeBearerOnNextLine",
        "ghp_FAKEFIRST",
        "FakeTokenTail",
        "AnotherTokenTail",
    ]
    .into_iter()
    .filter(|secret| saved.contains(secret))
    .collect();
    assert!(
        leaked.is_empty(),
        "receipt leaked decoded credentials: {leaked:?}"
    );
    assert_eq!(saved.matches(evidence).count(), 2, "{saved}");
}

#[test]
fn refusal_receipts_scrub_authorization_and_wrapped_tokens_before_prose() {
    let evidence = "API rate limit exceeded for installation ID 170684165.";
    let mut leaked = Vec::new();
    for (name, diagnostic, secrets, suffix) in [
        (
            "wrapped GitHub token before parentheses",
            "ghp_FakeFirstFragment\nFakeMiddleFragment\nFakeFinalFragment (invalid credential)",
            &[
                "ghp_FakeFirstFragment",
                "FakeMiddleFragment",
                "FakeFinalFragment",
            ][..],
            "(invalid credential)",
        ),
        (
            "wrapped fine-grained token before prose",
            "github_pat_FakeHead\r\n\tFakeContinuation was rejected",
            &["github_pat_FakeHead", "FakeContinuation"],
            "was rejected",
        ),
        (
            "Basic authorization",
            "Authorization: bAsIc Zml4dHVyZTpmYWtl (invalid credential)",
            &["Zml4dHVyZTpmYWtl"],
            "(invalid credential)",
        ),
        (
            "wrapped Basic authorization",
            "Basic Zml4dHVyZTpm\nYWtlLQ== (invalid credential)",
            &["Zml4dHVyZTpm", "YWtlLQ=="],
            "(invalid credential)",
        ),
        (
            "Bearer authorization",
            "Authorization: bEaReR FakeOpaqueBearer+/= (invalid credential)",
            &["FakeOpaqueBearer+/="],
            "(invalid credential)",
        ),
        (
            "Basic authorization after a credential label",
            "Authorization token: Basic Zml4dHVyZTpmYWtl (invalid credential)",
            &["Zml4dHVyZTpmYWtl"],
            "(invalid credential)",
        ),
        (
            "Bearer authorization after a credential label",
            concat!(
                "Authorization token: ",
                "Bearer ",
                "FakeBearerAfterLabel+/= (invalid credential)"
            ),
            &["FakeBearerAfterLabel+/="],
            "(invalid credential)",
        ),
    ] {
        let message = format!("{evidence}\n{diagnostic}\n{evidence}");
        let body = serde_json::json!({"message": message}).to_string();
        let receipt = api_refusal_receipt(
            &["api", "repos/acme/widgets"],
            ApiRefusal {
                status: 403,
                body: &body,
                stderr: "gh: API rate limit exceeded (HTTP 403)\n",
            },
            &serde_json::json!({}),
        );
        let saved = receipt["response_body"].as_str().expect("stored JSON");
        if secrets.iter().any(|secret| saved.contains(secret)) {
            leaked.push(name);
        }
        assert!(
            saved.contains(suffix),
            "lost trailing diagnostic for {name}"
        );
        assert_eq!(
            saved.matches(evidence).count(),
            2,
            "lost limit evidence for {name}"
        );
    }
    assert!(
        leaked.is_empty(),
        "receipt leaked credentials in: {leaked:?}"
    );
}

#[test]
fn receipt_keeps_rate_evidence_at_a_wrapped_credential_boundary() {
    let mut mismatches = Vec::new();
    for (name, diagnostic, absent, retained) in [
        (
            "adjacent schemes",
            concat!(
                "Authorization: Basic\n",
                "Bearer ",
                "FakeNextScheme (invalid credential)"
            ),
            "FakeNextScheme",
            "(invalid credential)",
        ),
        (
            "comma between fragments",
            "ghp_FakeHead\nFakeMiddle,\nFakeAfterComma",
            "FakeAfterComma",
            "[redacted]",
        ),
        (
            "encoded newline",
            "ghp_FakeHead\nFakeTail%0AAPI rate limit exceeded for user ID 271828.",
            "FakeTail",
            "API rate limit exceeded for user ID 271828.",
        ),
        (
            "short secondary wording",
            "ghp_FakeHead\nSecondary rate limit exceeded.",
            "ghp_FakeHead",
            "Secondary rate limit exceeded.",
        ),
        (
            "phrase begins inside a fragment",
            "ghp_FakeHead\nFakeTail+API rate limit exceeded for user ID 396.",
            "API rate limit exceeded for user ID 396.",
            "rate limit exceeded for user ID 396.",
        ),
        (
            "Basic before a labeled value",
            "Authorization: Basic token: FakeLabeledValue (invalid credential)",
            "FakeLabeledValue",
            "(invalid credential)",
        ),
        (
            "encoded punctuation before a wrapped line",
            "ghp_FakeHead%2C\nFakeTailAfterEncodedComma",
            "FakeTailAfterEncodedComma",
            "[redacted]",
        ),
    ] {
        let body = serde_json::json!({"message": diagnostic}).to_string();
        let receipt = api_refusal_receipt(
            &["api", "repos/acme/widgets"],
            ApiRefusal {
                status: 403,
                body: &body,
                stderr: "gh: API rate limit exceeded (HTTP 403)\n",
            },
            &serde_json::json!({}),
        );
        let saved = receipt["response_body"].as_str().expect("stored JSON");
        if saved.contains(absent) || !saved.contains(retained) {
            mismatches.push(name);
        }
    }
    assert!(
        mismatches.is_empty(),
        "incorrect credential spans: {mismatches:?}"
    );
}

#[test]
fn non_json_refusal_body_keeps_only_byte_length() {
    let body = "plaintext refusal with private text\n";
    let receipt = api_refusal_receipt(
        &["api", "repos/acme/widgets"],
        ApiRefusal {
            status: 429,
            body,
            stderr: "gh: HTTP 429\n",
        },
        &serde_json::json!({}),
    );
    assert!(
        receipt.get("response_body").is_none(),
        "non-JSON response body was recorded"
    );
    assert_eq!(receipt["response_body_bytes"], body.len());
}

#[test]
fn receipt_scrubber_handles_alternate_secret_forms_and_preserves_limit_evidence() {
    let expected = "API rate limit exceeded for installation ID 170684165.";
    let long_value = "opaqueEchoFixture".repeat(600);
    let long_arg = format!("long={long_value}");
    let message = format!(
        "{expected} token=fixture-token access_token: fixture-query x-private-header echoed-part ghp_echoed_token shared-prefix overlap-tail github_pat_fixture_suffix https://marker-user:marker-password@api.example.test?signature=marker-query"
    );
    let rest = serde_json::json!({
        "message": message,
        "documentation_url": "/limits?signature=relative-url-secret",
        "status": 987_654_321,
    })
    .to_string();
    let stderr = format!("gh: {message}. {long_value} (HTTP 403)\n");
    let receipt = api_refusal_receipt(
        &[
            "api",
            "repos/acme/widgets",
            "--field=note=rate",
            "-f",
            "suffix=70684165",
            "-f",
            "mixed=echoed-part ghp_echoed_token",
            "-f",
            "prefix=shared-prefix",
            "-f",
            "complete=shared-prefix overlap-tail",
            "-f",
            "marker=github_pat_",
            "-f",
            "scheme=https://",
            "-F",
            "code=987654321",
            "-F",
            "count=11",
            "-H",
            "X-Secret:x-private-header",
            "-f",
            &long_arg,
        ],
        ApiRefusal {
            status: 403,
            body: &rest,
            stderr: &stderr,
        },
        &serde_json::json!({
            "x-ratelimit-resource":"987654321",
            "x-ratelimit-used":"x-private-header",
            "x-ratelimit-limit":"ghs_fixture_header",
            "x-ratelimit-remaining":"11",
        }),
    );
    assert_eq!(receipt["rate_limit_headers"]["x-ratelimit-remaining"], "11");
    let saved = receipt.to_string();
    let leaked = [
        "fixture-token",
        "fixture-query",
        "relative-url-secret",
        "987654321",
        "x-private-header",
        "echoed-part",
        "ghp_echoed_token",
        "shared-prefix",
        "overlap-tail",
        "opaqueEchoFixture",
        "ghs_fixture_header",
        "fixture_suffix",
        "marker-user",
        "marker-password",
        "marker-query",
    ]
    .into_iter()
    .filter(|secret| saved.contains(secret))
    .collect::<Vec<_>>();
    assert!(
        leaked.is_empty(),
        "receipt leaked alternate secrets: {leaked:?}"
    );
    for field in ["response_body", "refusal_stderr"] {
        assert!(
            receipt[field]
                .as_str()
                .expect("saved text")
                .contains(expected)
        );
    }
    assert!(saved.contains("/limits"));
}

#[test]
fn typed_refusal_scrubs_argument_supplied_as_a_separate_value() {
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let stderr = "GraphQL: API rate limit exceeded for installation ID 170684165. Rejected title fixture-private-title.\n";
    refused_call(
        scratch.path(),
        &[
            "pr",
            "create",
            "-R",
            "acme/widgets",
            "--title",
            "fixture-private-title",
        ],
        &log,
        stderr,
    );
    let found = records(&log);
    assert_eq!(found.len(), 1);
    let stored = found[0].1["refusal_stderr"]
        .as_str()
        .expect("stored diagnostic");
    assert!(
        !stored.contains("fixture-private-title"),
        "receipt leaked separate argument value"
    );
    assert!(stored.contains("installation ID 170684165"));
}

#[test]
fn projected_graphql_errors_keep_the_rate_limit_after_unrelated_errors() {
    let expected = "API rate limit exceeded for installation ID 170684165.";
    let body = serde_json::json!({"errors": [
        {"message":"Invalid rate limit configuration"}, {"message":"Invalid rate limit configuration"},
        {"message":"Invalid rate limit configuration"}, {"message":"Invalid rate limit configuration"},
        {"type":"RATE_LIMITED", "message":expected}
    ]})
    .to_string();
    let receipt = api_refusal_receipt(
        &[
            "api",
            "graphql",
            "-f",
            r#"query={repository(owner:"acme",name:"widgets"){id}}"#,
        ],
        ApiRefusal {
            status: 200,
            body: &body,
            stderr: "",
        },
        &serde_json::json!({}),
    );
    assert_eq!(receipt["refusal"], "graphql");
    assert!(
        receipt["response_body"]
            .as_str()
            .expect("stored JSON")
            .contains(expected),
        "receipt lost the late GraphQL rate limit"
    );
}

#[test]
fn projected_graphql_errors_keep_the_late_secondary_limit_message() {
    let expected = "You have exceeded a secondary rate limit for installation ID 170684165.";
    let unrelated = serde_json::json!({
        "type": "FORBIDDEN",
        "message": "Invalid rate limit configuration."
    });
    let body = serde_json::json!({"errors": [
        unrelated.clone(), unrelated.clone(), unrelated.clone(), unrelated,
        {"message": expected},
    ]})
    .to_string();
    let stderr = format!(
        "gh: Invalid rate limit configuration.\n\
         Invalid rate limit configuration.\n\
         Invalid rate limit configuration.\n\
         Invalid rate limit configuration.\n{expected}\n"
    );
    let receipt = api_refusal_receipt(
        &[
            "api",
            "graphql",
            "-f",
            r#"query={repository(owner:"acme",name:"widgets"){id}}"#,
        ],
        ApiRefusal {
            status: 200,
            body: &body,
            stderr: &stderr,
        },
        &serde_json::json!({}),
    );
    assert_eq!(receipt["refusal"], "secondary");
    let saved = receipt["response_body"].as_str().expect("stored JSON");
    assert!(
        saved.contains(expected),
        "receipt lost the late secondary limit: {saved}"
    );
}

#[test]
fn a_call_github_refused_for_rate_records_the_class_and_status_and_relays_stderr_unchanged() {
    for (args, line, class, status) in REFUSALS {
        // Given: an agent's call that GitHub refused, as gh reports it.
        let scratch = tempfile::tempdir().expect("scratch");
        let log = scratch.path().join("calls");

        // When: knives runs it.
        let output = refused_call(scratch.path(), args, &log, line);

        // Then: gh's output and exit code reach the caller unchanged.
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(output.stdout, b"gh output\n", "{args:?}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), *line, "{args:?}");

        // And: the record names the refusal's class and the status gh named.
        let found = records(&log);
        assert_eq!(found.len(), 1, "{args:?} {found:?}");
        assert_eq!(found[0].1["refusal"], *class, "{args:?} {line}");
        assert_eq!(
            found[0].1["refusal_stderr"],
            if args.starts_with(&["run", "view"]) {
                "failed to get run: HTTP 403: API rate limit exceeded for installation ID 170684165. (https://api.github.com/repos/acme/widgets/actions/runs/5)"
            } else {
                line.lines().last().expect("one diagnostic")
            }
        );
        assert_eq!(
            found[0].1["http_status"],
            status.map_or(serde_json::Value::Null, |s| serde_json::json!(s)),
            "{args:?} {line}"
        );
    }
}

#[test]
fn a_long_typed_diagnostic_keeps_its_prefix_and_leaves_stderr_intact() {
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let prefix = "gh: You have exceeded a secondary rate limit.";
    for (index, padding) in [25000, 4091 - prefix.len(), 4107 - prefix.len()]
        .into_iter()
        .enumerate()
    {
        let diagnostic = format!("{prefix}{} (HTTP 403)\n", " ".repeat(padding));
        let output = refused_call(
            scratch.path(),
            &["pr", "list", "-R", "acme/widgets"],
            &log,
            &diagnostic,
        );
        assert_eq!(output.stderr, diagnostic.as_bytes());
        let found = records(&log);
        assert_eq!(found.len(), index + 1, "{found:?}");
        let (_, record) = found.last().expect("one receipt per call");
        assert_eq!(record["http_status"], 403, "status after {padding} spaces");
        assert_eq!(record["refusal"], "secondary");

        assert_eq!(record["refusal_stderr"], &diagnostic[..4096]);
    }
}

#[test]
fn a_failure_that_is_no_rate_refusal_records_its_status_and_no_refusal() {
    // Given: a call GitHub answered 404, and one whose error echoes a label
    // that holds a refusal's words, with no 403 or 429.
    for (line, status) in [
        ("gh: Not Found (HTTP 404)\n", serde_json::json!(404)),
        (
            "could not add label: 'secondary rate limit' not found\n",
            serde_json::Value::Null,
        ),
    ] {
        let scratch = tempfile::tempdir().expect("scratch");
        let log = scratch.path().join("calls");

        // When: knives runs it.
        refused_call(scratch.path(), &["api", "repos/acme/widgets"], &log, line);

        // Then: the record holds the status and no refusal.
        let found = records(&log);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].1["refusal"], serde_json::Value::Null, "{line}");
        assert_eq!(found[0].1["http_status"], status, "{line}");
    }
}

#[test]
fn a_call_that_succeeded_records_no_refusal_whatever_its_stderr_echoes() {
    // Given: a call that succeeded, whose stderr echoes an issue title that
    // reads as a refusal.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let line =
        "✓ Closed issue acme/widgets#1 (Back off on secondary rate limit (HTTP 429: seen in CI))\n";

    // When: knives runs it.
    let mut command = knives_gh_command(
        scratch.path(),
        &["issue", "close", "1", "-R", "acme/widgets"],
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    );
    fs::write(scratch.path().join("said"), line).expect("write gh's line");
    fs::write(
        scratch.path().join("gh"),
        format!(
            "#!/bin/sh\ncat '{}' >&2\nexit 0\n",
            scratch.path().join("said").display()
        ),
    )
    .expect("write gh");
    let output = command.output().expect("run knives gh");

    // Then: gh's stderr reaches the caller, and the record names no refusal
    // and no status.
    assert_eq!(String::from_utf8_lossy(&output.stderr), line);
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["exit_code"], 0);
    assert_eq!(found[0].1["refusal"], serde_json::Value::Null);
    assert_eq!(found[0].1["http_status"], serde_json::Value::Null);
}

#[test]
fn a_watch_github_refused_records_the_refusal() {
    // Given: an agent's watch on a minted token, which knives runs on a clock.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let line = REFUSALS[1].1;

    // When: GitHub refuses the watch's read.
    let output = refused_call(scratch.path(), WATCH, &log, line);

    // Then: the caller sees gh's line, and the record names the refusal.
    assert_eq!(String::from_utf8_lossy(&output.stderr), line);
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["refusal"], "primary");
    assert_eq!(found[0].1["http_status"], 403);
}

#[test]
fn a_refused_watch_stopped_by_sigterm_keeps_its_refusal_in_the_record() {
    // Given: an agent's watch whose gh reports a refusal, then keeps running.
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("calls");
    let knives = knives_gh_command(
        scratch.path(),
        WATCH,
        &[("KNIVES_GH_CALL_LOG_DIR", &log)],
        &[("OMP_SESSION_ID", SESSION)],
    );
    let started = scratch.path().join("started");
    fs::write(scratch.path().join("refusal"), REFUSALS[2].1).expect("write refusal text");
    fs::write(
        scratch.path().join("gh"),
        format!(
            "#!/bin/sh\ncat '{}' >&2\nsleep 0.5\n: > '{}'\nsleep 3\nexit 7\n",
            scratch.path().join("refusal").display(),
            started.display()
        ),
    )
    .expect("write refused gh");
    let mut child = { knives }
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start knives gh");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !started.exists() {
        assert!(std::time::Instant::now() < deadline, "gh never started");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // When: knives gets SIGTERM, as from a tool's timeout.
    kill("-TERM", &child.id().to_string());
    child.wait().expect("wait for knives");

    // Then: the record the signal wrote names the refusal gh had reported.
    let found = records(&log);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["exit_code"], 143);
    assert_eq!(found[0].1["refusal"], "secondary");
    assert_eq!(found[0].1["http_status"], 403);
}
