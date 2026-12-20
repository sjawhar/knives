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
        .env("PATH", path);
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
    let mut child = start_watch(
        scratch.path(),
        &log,
        &["api", "rate_limit"],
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
        &["api", "rate_limit"],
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
