#![allow(
    clippy::too_many_lines,
    reason = "capture all related local-only observations as one before/after state"
)]

//! Evidence collection around the existing lab's real process calls.
//! No fixture topology or production behavior is implemented here.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

thread_local! {
    static CASE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static HELD: RefCell<BTreeMap<u32, Pending>> = const { RefCell::new(BTreeMap::new()) };
    /// Fixture directories kept past their own drop until their capture case
    /// ends ([`retained`]). Kept per thread, as `CASE` is, so that cases of
    /// one name on two threads never remove each other's.
    static RETAINED: RefCell<Vec<Retained>> = const { RefCell::new(Vec::new()) };
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static BINARIES: LazyLock<Mutex<BTreeMap<PathBuf, Value>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// A fixture directory [`retained`] keeps: where it is, what made it, and
/// the capture case whose end records and removes it.
#[derive(Debug)]
struct Retained {
    root: PathBuf,
    owner: &'static str,
    case: Option<PathBuf>,
}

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
/// binaries, configurations and output directories. When a case ends, each
/// fixture directory [`retained`] in it is recorded and removed.
pub fn case<R>(name: &str, run: impl FnOnce() -> R) -> R {
    struct Restore(Option<PathBuf>, PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            CASE.with(|case| *case.borrow_mut() = self.0.take());
            remove_retained(&self.1);
        }
    }
    let mut temporary = None;
    let root = CASE
        .with(|case| case.borrow().as_ref().map(|root| root.join(name)))
        .unwrap_or_else(|| {
            process_root().map_or_else(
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
                |root| root.join(name),
            )
        });
    std::fs::create_dir_all(&root).expect("create case captures");
    let _restore = Restore(CASE.with(|case| case.replace(Some(root.clone()))), root);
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
    if !config_answered(&rewrites) {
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
    let _recorded = RecordBeforeRemoval(shadow.path(), "url-guard");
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

/// Each object in a git directory's store and alternates, with its type.
const OBJECTS: [&str; 3] = [
    "cat-file",
    "--batch-all-objects",
    "--batch-check=%(objectname) %(objecttype)",
];
/// The objects named on standard input, headers and bodies.
const BATCH: [&str; 2] = ["cat-file", "--batch"];
/// Each ref with the object it holds.
const REFS: [&str; 2] = ["for-each-ref", "--format=%(objectname) %(refname)"];
/// The configuration a record keeps: the machine a ledger commits as, and
/// each remote's URL.
const CONFIGURATION: [&str; 4] = [
    "config",
    "--local",
    "--get-regexp",
    r"^(knives\.machine|remote\..*\.url)$",
];

/// Records the directory it names, just before the [`tempfile::TempDir`]
/// declared before it removes that directory ([`record_before_removal`]).
#[derive(Debug)]
struct RecordBeforeRemoval<'a>(&'a Path, &'static str);

impl Drop for RecordBeforeRemoval<'_> {
    fn drop(&mut self) {
        record_before_removal(self.0, self.1);
    }
}

/// This process's part of the persistent capture path: independent nextest
/// processes share `KNIVES_TEST_CAPTURE_DIR`, each in its own `process-<pid>`.
fn process_root() -> Option<PathBuf> {
    std::env::var_os("KNIVES_TEST_CAPTURE_DIR")
        .map(|root| PathBuf::from(root).join(format!("process-{}", std::process::id())))
}

/// Where this process keeps its repository records: a journal of each
/// fixture directory [`retained`] keeps and each record taken, and one file
/// per record. Records are kept only on the persistent capture path.
fn records_root() -> Option<PathBuf> {
    process_root().map(|root| root.join("repository-records"))
}

/// Keep the fixture directory `temp` until the capture case it is made in
/// ends, then record each git directory in it and remove it
/// ([`remove_retained`]); its own drop removes nothing. One made outside any
/// case stays for the batch's final repository scan. Without
/// `KNIVES_TEST_CAPTURE_DIR` this is `temp` unchanged.
pub fn retained(mut temp: tempfile::TempDir, owner: &'static str) -> tempfile::TempDir {
    let Some(records) = records_root() else {
        return temp;
    };
    temp.disable_cleanup(true);
    let root = temp.path().to_owned();
    let case = CASE.with(|case| case.borrow().clone());
    let line = json!({"event": "retained", "root": root, "owner": owner, "case": case});
    if let Err(error) = journal(&records, &line) {
        panic!("cannot journal fixture {}: {error}", root.display());
    }
    RETAINED.with_borrow_mut(|retained| retained.push(Retained { root, owner, case }));
    temp
}

/// Record, then remove, each fixture directory retained in the capture case
/// `case`, newest first, as their own drops would have removed them. One
/// whose record is incomplete stays for the batch's final repository scan.
fn remove_retained(case: &Path) {
    let Some(records) = records_root() else {
        return;
    };
    let ended: Vec<Retained> = RETAINED.with_borrow_mut(|retained| {
        retained
            .extract_if(.., |entry| entry.case.as_deref() == Some(case))
            .collect()
    });
    for entry in ended.into_iter().rev() {
        let outcome = match record(&records, &entry.root, entry.owner, Some(case)) {
            Ok(true) => std::fs::remove_dir_all(&entry.root).map_err(|error| error.to_string()),
            Ok(false) => Err("incomplete record, kept for the final scan".to_owned()),
            Err(error) => Err(error),
        };
        let line = match outcome {
            Ok(()) => json!({"event": "removed", "root": entry.root}),
            Err(reason) => json!({"event": "kept", "root": entry.root, "cause": reason}),
        };
        if let Err(error) = journal(&records, &line) {
            let root = entry.root.display();
            fatal(&format!("cannot journal {root}: {error}"));
        }
    }
}

/// Record each git directory at or below `root` before fixture code itself
/// removes `root`, or objects in it.
pub fn record_before_removal(root: &Path, owner: &str) {
    let Some(records) = records_root() else {
        return;
    };
    let case = CASE.with(|case| case.borrow().clone());
    if let Err(error) = record(&records, root, owner, case.as_deref()) {
        fatal(&format!("cannot record {}: {error}", root.display()));
    }
}

/// Panic with `message`; only print it while a panic already unwinds.
fn fatal(message: &str) {
    if std::thread::panicking() {
        eprintln!("{message}");
    } else {
        panic!("{message}");
    }
}

/// Append `line` to the journal in `records`.
fn journal(records: &Path, line: &Value) -> Result<(), String> {
    use std::io::Write as _;

    std::fs::create_dir_all(records).map_err(|error| error.to_string())?;
    let mut bytes = serde_json::to_vec(line).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(records.join("journal.jsonl"))
        .and_then(|mut file| file.write_all(&bytes))
        .map_err(|error| error.to_string())
}

/// Write one record of each git directory at or below `root`, read now, in
/// `records`, and journal it there: whether every read succeeded. An error
/// is a record or a journal line that could not be written.
fn record(records: &Path, root: &Path, owner: &str, case: Option<&Path>) -> Result<bool, String> {
    let mut errors = Vec::new();
    let mut directories = Vec::new();
    if let Err(error) = git_directories(root, &mut directories) {
        errors.push(error);
    }
    let repositories: Vec<Value> = directories
        .iter()
        .map(PathBuf::as_path)
        .map(repository)
        .collect();
    let complete = errors.is_empty() && repositories.iter().all(read_complete);
    let path = records.join(format!("{:06}.json", NEXT.fetch_add(1, Ordering::Relaxed)));
    let document = json!({
        "schema": "knives-test-repository-record/1", "pid": std::process::id(),
        "root": root, "owner": owner, "case": case, "complete": complete,
        "errors": errors, "repositories": repositories,
    });
    let bytes = serde_json::to_vec(&document).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(records).map_err(|error| error.to_string())?;
    std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
    let line = json!({
        "event": "recorded", "root": root, "owner": owner, "record": path,
        "complete": complete,
    });
    journal(records, &line)?;
    Ok(complete)
}

/// Whether a repository's record holds no read error.
fn read_complete(read: &Value) -> bool {
    read["errors"].as_array().is_some_and(Vec::is_empty)
}

/// Every git directory at or below `path`, links not followed: a directory
/// with a `HEAD` file and an `objects` directory, as a bare repository, a
/// `.git` directory and jj's own git store each are.
fn git_directories(path: &Path, into: &mut Vec<PathBuf>) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("{}: {error}", path.display());
    if !std::fs::symlink_metadata(path).map_err(failed)?.is_dir() {
        return Ok(());
    }
    let objects = path.join("objects");
    let git_directory = path.join("HEAD").is_file() && objects.is_dir();
    if git_directory {
        into.push(path.to_owned());
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(path).map_err(failed)? {
        entries.push(entry.map_err(failed)?.path());
    }
    entries.sort();
    for entry in entries {
        if !git_directory || entry != objects {
            git_directories(&entry, into)?;
        }
    }
    Ok(())
}

/// One git directory as it is now: each object in its store and alternates,
/// the identities its commits and tags carry, its refs, and the machine and
/// remotes its own configuration names.
fn repository(git_dir: &Path) -> Value {
    let mut errors = Vec::new();
    let objects = lines(&read_git(git_dir, &OBJECTS, b"", &mut errors));
    let mut wanted = String::new();
    for object in &objects {
        let (id, kind) = object.split_once(' ').unwrap_or((object.as_str(), ""));
        if matches!(kind, "commit" | "tag") {
            wanted.push_str(id);
            wanted.push('\n');
        }
    }
    let identities = if wanted.is_empty() {
        Vec::new()
    } else {
        let batch = read_git(git_dir, &BATCH, wanted.as_bytes(), &mut errors);
        parse_identities(&batch).unwrap_or_else(|error| {
            errors.push(format!("{}: {error}", git_dir.display()));
            Vec::new()
        })
    };
    if identities.len() != wanted.lines().count() {
        errors.push(format!("{}: unread commit or tag", git_dir.display()));
    }
    let refs = lines(&read_git(git_dir, &REFS, b"", &mut errors));
    let config = configuration(git_dir).unwrap_or_else(|error| {
        errors.push(error);
        Vec::new()
    });
    json!({
        "git_dir": git_dir, "objects": objects, "identities": identities,
        "refs": refs, "config": lines(&config), "errors": errors,
    })
}

/// The machine and remotes `git_dir`'s own configuration names.
fn configuration(git_dir: &Path) -> Result<Vec<u8>, String> {
    let output = record_git(git_dir, &CONFIGURATION, b"")?;
    if config_answered(&output) {
        Ok(output.stdout)
    } else {
        Err(format!("{}: {}", git_dir.display(), output.status))
    }
}

/// Whether a `git config` query answered: exit 0, or exit 1 saying nothing,
/// git's answer that no entry matches.
fn config_answered(output: &Output) -> bool {
    output.status.success()
        || (output.status.code() == Some(1) && output.stdout.is_empty() && output.stderr.is_empty())
}

/// [`record_git`]'s standard output where git exits 0; otherwise nothing,
/// and why in `errors`.
fn read_git(git_dir: &Path, args: &[&str], input: &[u8], errors: &mut Vec<String>) -> Vec<u8> {
    match record_git(git_dir, args, input) {
        Ok(output) if output.status.success() => output.stdout,
        Ok(output) => {
            let directory = git_dir.display();
            let status = output.status;
            let stderr = String::from_utf8_lossy(&output.stderr);
            errors.push(format!("{directory}: git {args:?}: {status}: {stderr}"));
            Vec::new()
        }
        Err(error) => {
            errors.push(error);
            Vec::new()
        }
    }
}

/// Run `git --git-dir <git_dir> <args>` with `input` on its standard input.
fn record_git(git_dir: &Path, args: &[&str], input: &[u8]) -> Result<Output, String> {
    use std::io::Write as _;

    let failed = |error: std::io::Error| format!("git {args:?} in {}: {error}", git_dir.display());
    let mut command = Command::new("git");
    command.arg("--git-dir").arg(git_dir).args(args);
    if input.is_empty() {
        return command.output().map_err(failed);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let mut stdin = child.stdin.take().ok_or("git has no standard input")?;
    let (written, output) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input));
        let output = child.wait_with_output();
        (writer.join(), output)
    });
    let written = written.map_err(|_| "input writer panicked".to_owned())?;
    let output = output.map_err(failed)?;
    // A git that failed has usually closed its standard input too: its own
    // status and stderr, which `read_git` records, say why, not the broken
    // pipe (the order of `src/ledger_git/run.rs`).
    if output.status.success() {
        written.map_err(failed)?;
    }
    Ok(output)
}

/// Each object `git cat-file --batch` printed in `batch`, a commit or a tag:
/// its author, committer or tagger, and its subject.
fn parse_identities(mut batch: &[u8]) -> Result<Vec<Value>, String> {
    let mut found = Vec::new();
    while let Some(end) = batch.iter().position(|byte| *byte == b'\n') {
        let meta = String::from_utf8_lossy(&batch[..end]).into_owned();
        let fields: Vec<&str> = meta.split(' ').collect();
        let [object, kind, size] = fields.as_slice() else {
            return Err(format!("unexpected cat-file header {meta}"));
        };
        let size = size.parse::<usize>().map_err(|error| error.to_string())?;
        let start = end + 1;
        let body = batch.get(start..start + size).ok_or("truncated object")?;
        if batch.get(start + size) != Some(&b'\n') {
            return Err(format!("unterminated object {object}"));
        }
        let text = String::from_utf8_lossy(body).into_owned();
        let (headers, message) = text.split_once("\n\n").unwrap_or((text.as_str(), ""));
        let subject = message.lines().next().unwrap_or_default();
        let mut identity = json!({"object": object, "type": kind, "subject": subject});
        for line in headers.lines() {
            for role in ["author ", "committer ", "tagger "] {
                if let Some(value) = line.strip_prefix(role) {
                    identity[role.trim_end()] = person(value);
                }
            }
        }
        found.push(identity);
        batch = &batch[start + size + 1..];
    }
    if batch.is_empty() {
        Ok(found)
    } else {
        Err("unterminated cat-file output".to_owned())
    }
}

/// The name and email in `value`, an identity line's `name <email> time zone`.
fn person(value: &str) -> Value {
    match (value.find('<'), value.rfind('>')) {
        (Some(open), Some(close)) if open < close => {
            let (name, email) = (value[..open].trim_end(), &value[open + 1..close]);
            json!({"name": name, "email": email, "raw": value})
        }
        _ => json!({"raw": value}),
    }
}

/// `bytes` as lines of text.
fn lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::to_owned)
        .collect()
}
