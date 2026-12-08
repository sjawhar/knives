#![allow(
    clippy::too_many_lines,
    reason = "capture all related local-only observations as one before/after state"
)]

//! Evidence collection around the existing lab's real process calls.
//! No fixture topology or production behavior is implemented here.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

thread_local! {
    static CASE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static HELD: RefCell<BTreeMap<u32, Pending>> = const { RefCell::new(BTreeMap::new()) };
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static BINARIES: LazyLock<Mutex<BTreeMap<PathBuf, Value>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

pub fn sha256(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(text, "{byte:02x}").expect("write to a String");
    }
    text
}

/// A case owns its capture scope, not the process environment. Parallel cases
/// can therefore use different binaries, configurations and output directories.
pub fn case<R>(name: &str, run: impl FnOnce() -> R) -> R {
    struct Restore(Option<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CASE.with(|case| *case.borrow_mut() = self.0.take());
        }
    }
    let temporary = std::env::var_os("KNIVES_TEST_CAPTURE_DIR")
        .is_none()
        .then(|| {
            tempfile::Builder::new()
                .prefix("knives-historical-capture-")
                .tempdir()
                .expect("create case capture directory")
        });
    let root = std::env::var_os("KNIVES_TEST_CAPTURE_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            temporary
                .as_ref()
                .map(|directory| directory.path().to_owned())
        })
        .expect("capture root")
        .join(name);
    std::fs::create_dir_all(&root).expect("create case captures");
    let _restore = Restore(CASE.with(|case| case.replace(Some(root))));
    run()
}

fn command_env(command: &Command, key: &str) -> Option<PathBuf> {
    command
        .get_envs()
        .find(|(name, _)| *name == key)
        .and_then(|(_, value)| value)
        .map(PathBuf::from)
}

fn git(cwd: &Path, home: &Path, args: &[&str], reads: &mut Vec<Value>) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .output()
        .map_err(|error| error.to_string())?;
    let binary = binary_identity(Path::new("git"), cwd, home)?;
    reads.push(json!({
        "argv": std::iter::once("git").chain(args.iter().copied()).collect::<Vec<_>>(),
        "cwd": cwd,
        "binary": binary,
        "exit": output.status.code(),
        "stdout": String::from_utf8_lossy(&output.stdout),
        "stderr": String::from_utf8_lossy(&output.stderr),
    }));
    if !output.status.success() {
        return Err(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| error.to_string())
}

fn local_destination(value: &str) -> bool {
    Path::new(value.strip_prefix("file://").unwrap_or(value)).is_absolute()
}

fn configuration_urls(value: &toml::Value, urls: &mut Vec<String>) {
    match value {
        toml::Value::String(value) if value.contains("://") || value.starts_with("git@") => {
            urls.push(value.clone());
        }
        toml::Value::Array(values) => {
            for value in values {
                configuration_urls(value, urls);
            }
        }
        toml::Value::Table(table) => {
            for value in table.values() {
                configuration_urls(value, urls);
            }
        }
        _ => {}
    }
}

fn event_files(root: &Path, into: &mut BTreeMap<PathBuf, Value>) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(root).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.file_name().is_some_and(|name| name == ".git") {
            continue;
        }
        if path.is_dir() {
            event_files(&path, into)?;
        } else if path.extension().is_some_and(|extension| extension == "md") {
            let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
            let source = std::str::from_utf8(&bytes).map_err(|error| error.to_string())?;
            let frontmatter = source
                .strip_prefix("+++\n")
                .and_then(|source| source.split_once("\n+++"))
                .map(|(frontmatter, _)| frontmatter.parse::<toml::Value>())
                .transpose()
                .map_err(|error| error.to_string())?;
            into.insert(
                path,
                json!({
                    "sha256": sha256(&bytes),
                    "bytes": bytes.len(),
                    "source": source,
                    "frontmatter": frontmatter,
                }),
            );
        }
    }
    Ok(())
}

fn snapshot(cwd: &Path, config: &Path, home: &Path) -> Result<Value, String> {
    let mut reads = Vec::new();
    let registry_source =
        std::fs::read_to_string(config.join("repos.toml")).map_err(|error| error.to_string())?;
    let registry: toml::Value = registry_source
        .parse::<toml::Value>()
        .map_err(|error| error.to_string())?;
    let mut urls = Vec::new();
    configuration_urls(&registry, &mut urls);
    if let Some(url) = urls.iter().find(|url| !local_destination(url)) {
        return Err(format!("nonlocal rehearsal configuration URL: {url}"));
    }
    let mut repositories = Vec::new();
    for repository in [cwd.to_owned(), config.join("ledger")] {
        if !repository.join(".git").exists() {
            continue;
        }
        let configuration = git(
            &repository,
            home,
            &["config", "--list", "--show-origin"],
            &mut reads,
        )?;
        if configuration.contains(".promisor=true")
            || configuration.contains("extensions.partialclone=")
        {
            return Err(
                "rehearsal requires complete local objects, not lazy acquisition".to_owned(),
            );
        }
        let remotes = git(&repository, home, &["remote"], &mut reads)?;
        let mut destinations = Vec::new();
        for remote in remotes.lines() {
            for args in [
                vec!["remote", "get-url", "--all", remote],
                vec!["remote", "get-url", "--push", "--all", remote],
            ] {
                let resolved = git(&repository, home, &args, &mut reads)?;
                for destination in resolved.lines() {
                    if !local_destination(destination) {
                        return Err(format!("nonlocal rehearsal remote URL: {destination}"));
                    }
                    let refs = git(&repository, home, &["ls-remote", destination], &mut reads)?;
                    destinations.push(json!({"url": destination, "refs": refs, "sha256": sha256(refs.as_bytes())}));
                }
            }
        }
        let refs = git(
            &repository,
            home,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
            &mut reads,
        )?;
        repositories.push(json!({"path": repository, "configuration_and_rewrites": configuration, "destinations": destinations, "refs": refs}));
    }
    let bookmarks = Command::new("jj")
        .args(["bookmark", "list", "--all-remotes", "--ignore-working-copy"])
        .current_dir(cwd)
        .env("HOME", home)
        .output()
        .map_err(|error| error.to_string())?;
    let jj_binary = binary_identity(Path::new("jj"), cwd, home)?;
    reads.push(json!({
        "argv": ["jj", "bookmark", "list", "--all-remotes", "--ignore-working-copy"],
        "cwd": cwd, "exit": bookmarks.status.code(),
        "binary": jj_binary,
        "stdout": String::from_utf8_lossy(&bookmarks.stdout),
        "stderr": String::from_utf8_lossy(&bookmarks.stderr),
    }));
    // Missing-object scenarios can make a content-rendering bookmark command
    // fail. Keep its real status and streams instead of preventing the knives
    // refusal. The ref maps and operation identity need no missing tree/blob.
    let operation = Command::new("jj")
        .args([
            "op",
            "log",
            "--no-graph",
            "--limit",
            "1",
            "-T",
            "id",
            "--ignore-working-copy",
        ])
        .current_dir(cwd)
        .env("HOME", home)
        .output()
        .map_err(|error| error.to_string())?;
    reads.push(json!({
        "argv": ["jj", "op", "log", "--no-graph", "--limit", "1", "-T", "id", "--ignore-working-copy"],
        "cwd": cwd, "exit": operation.status.code(),
        "binary": jj_binary,
        "stdout": String::from_utf8_lossy(&operation.stdout),
        "stderr": String::from_utf8_lossy(&operation.stderr),
    }));
    if !operation.status.success() {
        return Err(format!(
            "cannot observe rehearsal operation: {}",
            String::from_utf8_lossy(&operation.stderr)
        ));
    }
    let mut entries = BTreeMap::new();
    event_files(&config.join("ledger"), &mut entries)?;
    Ok(
        json!({"registry_source": registry_source, "configuration_urls": urls, "repositories": repositories, "entries": entries, "reads": reads}),
    )
}

fn binary_identity(binary: &Path, cwd: &Path, home: &Path) -> Result<Value, String> {
    let binary = if binary.is_absolute() || binary.components().count() > 1 {
        binary.to_owned()
    } else {
        super::on_path(binary.to_str().ok_or("non-UTF-8 executable name")?)
    };
    let binary = binary.canonicalize().map_err(|error| error.to_string())?;
    let mut binaries = BINARIES.lock().map_err(|error| error.to_string())?;
    if let Some(identity) = binaries.get(&binary) {
        return Ok(identity.clone());
    }
    let bytes = std::fs::read(&binary).map_err(|error| error.to_string())?;
    let version = Command::new(&binary)
        .arg("--version")
        .current_dir(cwd)
        .env("HOME", home)
        .output()
        .map_err(|error| error.to_string())?;
    if !version.status.success() {
        return Err(format!("cannot identify binary {}", binary.display()));
    }
    let identity = json!({
        "path": binary, "sha256": sha256(&bytes),
        "version_argv": [binary.to_string_lossy().as_ref(), "--version"],
        "version_cwd": cwd, "version_exit": version.status.code(),
        "version_stdout": String::from_utf8_lossy(&version.stdout),
        "version_stderr": String::from_utf8_lossy(&version.stderr),
    });
    binaries.insert(binary, identity.clone());
    Ok(identity)
}

#[derive(Debug)]
pub struct Pending {
    directory: PathBuf,
    cwd: PathBuf,
    config: PathBuf,
    home: PathBuf,
    invocation: Value,
}

pub fn begin(command: &Command) -> Result<Option<Pending>, String> {
    let root = CASE.with(|case| case.borrow().clone());
    let Some(root) = root else { return Ok(None) };
    let directory = root.join(format!("call-{:06}", NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir(&directory).map_err(|error| error.to_string())?;
    let cwd = command
        .get_current_dir()
        .ok_or("captured command needs an explicit cwd")?
        .to_owned();
    let config = command_env(command, "KNIVES_CONFIG_HOME")
        .ok_or("captured command needs a configuration root")?;
    let home = command_env(command, "HOME").ok_or("captured command needs a HOME")?;
    let argv: Vec<_> = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    let before = match snapshot(&cwd, &config, &home) {
        Ok(before) => before,
        Err(error) => {
            std::fs::write(
                directory.join("refused-before-start.json"),
                serde_json::to_vec_pretty(
                    &json!({"argv": argv, "cwd": cwd, "started": false, "cause": error}),
                )
                .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            return Err(error);
        }
    };
    let binary = binary_identity(Path::new(command.get_program()), &cwd, &home)?;
    Ok(Some(Pending {
        directory,
        cwd: cwd.clone(),
        config,
        home: home.clone(),
        invocation: json!({"argv": argv, "cwd": cwd, "HOME": home, "binary": binary, "before": before}),
    }))
}

pub fn finish(pending: Option<Pending>, output: &Output) -> Result<(), String> {
    let Some(mut pending) = pending else {
        return Ok(());
    };
    std::fs::write(pending.directory.join("stdout"), &output.stdout)
        .map_err(|error| error.to_string())?;
    std::fs::write(pending.directory.join("stderr"), &output.stderr)
        .map_err(|error| error.to_string())?;
    let after = snapshot(&pending.cwd, &pending.config, &pending.home);
    pending.invocation["exit"] = json!(output.status.code());
    pending.invocation["direct_status"] = json!(output.status.to_string());
    pending.invocation["after"] = json!(after);
    std::fs::write(
        pending.directory.join("invocation.json"),
        serde_json::to_vec_pretty(&pending.invocation).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    after.map(|_| ())
}

pub fn output(command: &mut Command) -> Result<Output, String> {
    let pending = begin(command)?;
    let output = command.output().map_err(|error| error.to_string())?;
    finish(pending, &output)?;
    Ok(output)
}

/// Preserve independent Git/jj/parser inputs without recursively snapshotting
/// the metadata reads used by the knives invocation's own before/after capture.
pub fn tool_output(command: &mut Command) -> Result<Output, String> {
    let root = CASE.with(|case| case.borrow().clone());
    let output = command.output().map_err(|error| error.to_string())?;
    if let Some(root) = root {
        let directory = root.join(format!("tool-{:06}", NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&directory).map_err(|error| error.to_string())?;
        let cwd = command
            .get_current_dir()
            .map(Path::to_owned)
            .map_or_else(std::env::current_dir, Ok)
            .map_err(|error| error.to_string())?;
        let home = command_env(command, "HOME")
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .ok_or("metadata command needs a HOME")?;
        let binary = binary_identity(Path::new(command.get_program()), &cwd, &home)?;
        let argv: Vec<_> = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        std::fs::write(directory.join("stdout"), &output.stdout)
            .map_err(|error| error.to_string())?;
        std::fs::write(directory.join("stderr"), &output.stderr)
            .map_err(|error| error.to_string())?;
        std::fs::write(
            directory.join("invocation.json"),
            serde_json::to_vec_pretty(&json!({
                "argv": argv, "cwd": cwd, "binary": binary, "exit": output.status.code(),
                "direct_status": output.status.to_string(), "role": "independent metadata",
            }))
            .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(output)
}

pub fn holding(pid: u32, pending: Option<Pending>) {
    if let Some(pending) = pending {
        HELD.with(|held| assert!(held.borrow_mut().insert(pid, pending).is_none()));
    }
}

pub fn held_output(pid: u32, output: &Output) {
    let pending = HELD.with(|held| held.borrow_mut().remove(&pid));
    finish(pending, output).expect("capture the held command");
}
