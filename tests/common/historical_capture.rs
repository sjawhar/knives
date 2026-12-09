#![allow(
    clippy::too_many_lines,
    reason = "capture all related local-only observations as one before/after state"
)]

//! Evidence collection around the existing lab's real process calls.
//! No fixture topology or production behavior is implemented here.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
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

pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    use std::fmt::Write as _;
    use std::io::Read as _;

    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    let mut text = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(text, "{byte:02x}").expect("write to a String");
    }
    Ok(text)
}

/// A case owns its capture scope, not the process environment. Independent
/// nextest processes partition a shared capture root by PID, and nested cases
/// extend their enclosing scope. Parallel cases can therefore use different
/// binaries, configurations and output directories.
pub fn case<R>(name: &str, run: impl FnOnce() -> R) -> R {
    struct Restore(Option<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CASE.with(|case| *case.borrow_mut() = self.0.take());
        }
    }
    let mut temporary = None;
    let root = CASE
        .with(|case| case.borrow().as_ref().map(|root| root.join(name)))
        .unwrap_or_else(|| {
            std::env::var_os("KNIVES_TEST_CAPTURE_DIR").map_or_else(
                || {
                    temporary
                        .insert(
                            tempfile::Builder::new()
                                .prefix("knives-historical-capture-")
                                .tempdir()
                                .expect("create case capture directory"),
                        )
                        .path()
                        .join(name)
                },
                |root| {
                    PathBuf::from(root)
                        .join(format!("process-{}", std::process::id()))
                        .join(name)
                },
            )
        });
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

fn git_output(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    reads: &mut Vec<Value>,
) -> Result<Output, String> {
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
    Ok(output)
}

fn git(cwd: &Path, home: &Path, args: &[&str], reads: &mut Vec<Value>) -> Result<String, String> {
    let output = git_output(cwd, home, args, reads)?;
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
            for (key, value) in table {
                if matches!(key.as_str(), "upstream" | "origin" | "release")
                    && let toml::Value::String(url) = value
                {
                    // Local paths can be redirected by URL rewrites too.
                    urls.push(url.clone());
                } else {
                    configuration_urls(value, urls);
                }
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
                .map(|(frontmatter, _)| toml::from_str::<toml::Value>(frontmatter))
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
    let registry: toml::Value =
        toml::from_str(&registry_source).map_err(|error| error.to_string())?;
    let mut urls = Vec::new();
    configuration_urls(&registry, &mut urls);
    let rewrites = git_output(
        cwd,
        home,
        &[
            "config",
            "--null",
            "--get-regexp",
            "^url[.].*[.](insteadof|pushinsteadof)$",
        ],
        &mut reads,
    )?;
    // Only this query uses exit 1 to mean no matching configuration entries.
    if !(rewrites.status.success()
        || (rewrites.status.code() == Some(1)
            && rewrites.stdout.is_empty()
            && rewrites.stderr.is_empty()))
    {
        return Err(format!(
            "cannot read rehearsal URL rewrites ({}): {}",
            rewrites.status,
            String::from_utf8_lossy(&rewrites.stderr)
        ));
    }
    let rules = std::str::from_utf8(&rewrites.stdout).map_err(|error| error.to_string())?;
    if !rules.is_empty() && !rules.ends_with('\0') {
        return Err("unterminated rehearsal URL rewrite record".to_owned());
    }
    // Only this owned metadata repository is configured. Keep the actual cwd
    // and HOME, and let Git apply its own fetch/push rewrite rules.
    let shadow = tempfile::Builder::new()
        .prefix("knives-url-guard-")
        .tempdir_in(config)
        .map_err(|error| error.to_string())?;
    let shadow_path = shadow.path().to_str().ok_or("non-UTF-8 URL guard path")?;
    git(
        cwd,
        home,
        &["init", "--bare", "--quiet", shadow_path],
        &mut reads,
    )?;
    for record in rules.split_terminator('\0') {
        let (key, value) = record
            .split_once('\n')
            .ok_or("malformed rehearsal URL rewrite record")?;
        git(
            cwd,
            home,
            &["--git-dir", shadow_path, "config", "--add", key, value],
            &mut reads,
        )?;
    }
    let mut configured_destinations = Vec::new();
    for (index, url) in urls.iter().enumerate() {
        let action = if index == 0 { "add" } else { "set-url" };
        git(
            cwd,
            home,
            &["--git-dir", shadow_path, "remote", action, "guard", url],
            &mut reads,
        )?;
        for push in [false, true] {
            let mut args = vec!["--git-dir", shadow_path, "remote", "get-url", "--all"];
            if push {
                args.push("--push");
            }
            args.push("guard");
            let resolved = git(cwd, home, &args, &mut reads)?;
            if resolved.lines().next().is_none()
                || resolved
                    .lines()
                    .any(|destination| !local_destination(destination))
            {
                return Err(format!(
                    "nonlocal rehearsal configuration URL: {url} resolves to {resolved}"
                ));
            }
            configured_destinations.push(json!({"url": url, "push": push, "resolved": resolved}));
        }
    }
    let mut git_directories = vec![cwd.join(".git"), config.join("ledger/.git")];
    let joined = config.join("ledger-repositories");
    match std::fs::read_dir(&joined) {
        Ok(entries) => {
            let mut directories = entries
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| error.to_string())?;
            directories.sort();
            for directory in &directories {
                if !std::fs::metadata(directory)
                    .map_err(|error| error.to_string())?
                    .is_dir()
                {
                    return Err(format!(
                        "rehearsal ledger destination is not a git directory: {}",
                        directory.display()
                    ));
                }
            }
            git_directories.extend(directories);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    let mut repositories = Vec::new();
    let mut reached_ledgers = BTreeSet::new();
    for repository in git_directories {
        if !repository.try_exists().map_err(|error| error.to_string())? {
            continue;
        }
        let git_dir = repository
            .to_str()
            .ok_or("non-UTF-8 rehearsal git directory")?;
        let mut read = |args: &[&str]| {
            let mut scoped = vec!["--git-dir", git_dir];
            scoped.extend_from_slice(args);
            git(cwd, home, &scoped, &mut reads)
        };
        let configuration = read(&["config", "--list", "--show-origin"])?;
        if configuration.contains(".promisor=true")
            || configuration.contains("extensions.partialclone=")
        {
            return Err(
                "rehearsal requires complete local objects, not lazy acquisition".to_owned(),
            );
        }
        let remotes = read(&["remote"])?;
        let mut destinations = Vec::new();
        for remote in remotes.lines() {
            if remote == "origin" && repository != cwd.join(".git") {
                let origin = read(&["config", "--get", "remote.origin.url"])?;
                if let Some(slug) = knives::remote_url::remote_slug(origin.trim()) {
                    reached_ledgers.insert(slug.to_ascii_lowercase());
                }
            }
            for args in [
                vec!["remote", "get-url", "--all", remote],
                vec!["remote", "get-url", "--push", "--all", remote],
            ] {
                let resolved = read(&args)?;
                for destination in resolved.lines() {
                    if !local_destination(destination) {
                        return Err(format!("nonlocal rehearsal remote URL: {destination}"));
                    }
                    // ls-remote receives this URL, not the remote name, so
                    // validate its own rewrite expansion before reading refs.
                    let effective = read(&["ls-remote", "--get-url", destination])?;
                    if !local_destination(effective.trim()) {
                        return Err(format!("nonlocal rehearsal remote URL: {effective}"));
                    }
                    let refs = read(&["ls-remote", destination])?;
                    destinations.push(json!({"url": destination, "effective_fetch_url": effective.trim(), "refs": refs, "sha256": sha256(refs.as_bytes())}));
                }
            }
        }
        let refs = read(&["for-each-ref", "--format=%(refname) %(objectname)"])?;
        repositories.push(json!({"path": repository, "configuration_and_rewrites": configuration, "destinations": destinations, "refs": refs}));
    }
    if let Some(repos) = registry.get("repos").and_then(toml::Value::as_table) {
        for entry in repos.values() {
            if let Some(ledger) = entry.get("ledger").and_then(toml::Value::as_str)
                && !reached_ledgers.contains(&ledger.trim_end_matches(".git").to_ascii_lowercase())
            {
                return Err(format!(
                    "unjoined rehearsal ledger: {ledger}; configure its local git directory \
                     before starting knives"
                ));
            }
        }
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
        json!({"registry_source": registry_source, "configuration_urls": urls, "configuration_rewrite_bytes": &rewrites.stdout, "configuration_destinations": configured_destinations, "repositories": repositories, "entries": entries, "reads": reads}),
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
    let digest = file_sha256(&binary).map_err(|error| error.to_string())?;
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
        "path": binary, "sha256": digest,
        "version_argv": [binary.to_string_lossy().as_ref(), "--version"],
        "version_cwd": cwd, "version_exit": version.status.code(),
        "version_stdout": String::from_utf8_lossy(&version.stdout),
        "version_stderr": String::from_utf8_lossy(&version.stderr),
    });
    binaries.insert(binary, identity.clone());
    drop(binaries);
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
