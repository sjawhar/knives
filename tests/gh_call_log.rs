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
use std::os::unix::fs::PermissionsExt as _;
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
    command.output().expect("run knives gh")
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
    assert_eq!(record["token"], "minted");
    assert_eq!(record["exit_code"], 7);
    let host = record["box"].as_str().expect("box");
    assert!(!host.is_empty());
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
