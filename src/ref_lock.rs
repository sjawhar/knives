use std::borrow::Cow;
use std::collections::HashMap;
use std::error::Error;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Parse Git's local ref diagnostics independently of the caller's locale.
pub(super) fn git_messages_in_english(command: &mut Command) {
    command
        .env_remove("LC_ALL")
        .env_remove("LANGUAGE")
        .env("LC_MESSAGES", "C");
}

/// Resolve the common Git directory of a known local repository, not a
/// directory named by the error. Packed and loose refs live there even in a
/// linked worktree.
pub(super) fn common_dir(command: &mut Command) -> Option<PathBuf> {
    let mut output = command
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    if output.stdout.pop() != Some(b'\n') {
        return None;
    }
    let path = PathBuf::from(String::from_utf8(output.stdout).ok()?);
    path.is_absolute().then_some(path)
}

/// Stderr is evidence only for local commands that do not run a transport.
pub(super) fn from_stderr(
    stderr: &str,
    common: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    // A fatal Git protocol error prints remote bytes verbatim, including
    // newlines. Its continuation can look like a local error instead of
    // carrying the usual `remote: ` sideband prefix.
    if stderr.lines().any(|line| {
        line.trim_start_matches([' ', '\t'])
            .starts_with("fatal: remote error:")
    }) {
        return None;
    }

    let mut paths = stderr.lines().filter_map(|line| {
        git_lock_path(line).or_else(|| {
            let line = line.trim_start_matches([' ', '\t']);
            let cause = line.strip_prefix("Caused by: ").or_else(|| {
                let (number, cause) = line.split_once(": ")?;
                number.parse::<usize>().ok().map(|_| cause)
            })?;
            native_lock_path(cause)
        })
    });
    let first = paths.next()?;
    let common = common()?.canonicalize().ok()?;
    std::iter::once(first)
        .chain(paths)
        .find_map(|path| observed_lock(&common, path))
}

pub(super) fn append_from_stderr(stderr: &mut String, common: impl FnOnce() -> Option<PathBuf>) {
    if let Some(lock) = from_stderr(stderr, common) {
        append_advice(stderr, &lock);
    }
}

/// A private, per-attempt stream of Git's own events, not transport stderr.
pub(super) struct FetchTrace(tempfile::NamedTempFile);

impl FetchTrace {
    pub(super) fn new() -> Option<Self> {
        tempfile::NamedTempFile::new().ok().map(Self)
    }

    pub(super) fn capture(&self, command: &mut Command) {
        command
            .env("GIT_TRACE2_EVENT", self.0.path())
            .env("GIT_TRACE2_EVENT_BRIEF", "1")
            .env_remove("GIT_TRACE2_PARENT_SID");
    }

    pub(super) fn obstruction(
        &self,
        common: impl FnOnce() -> Option<PathBuf>,
        refspecs: &[&str],
    ) -> Option<PathBuf> {
        let trace = std::fs::read_to_string(self.0.path()).ok()?;
        trace_obstruction(&trace, common, refspecs)
    }

    pub(super) fn jj_fetch_obstruction(
        &self,
        stderr: &str,
        common: impl FnOnce() -> Option<PathBuf>,
    ) -> Option<PathBuf> {
        let trace = std::fs::read_to_string(self.0.path()).ok()?;
        if let Some(path) = jj_import_lock_path(stderr)
            && successful_git_fetches(&trace).is_some()
        {
            let common = common()?.canonicalize().ok()?;
            let lock = observed_lock(&common, path)?;
            return (lock == common.join("packed-refs.lock")).then_some(lock);
        }
        trace_obstruction(&trace, common, &[])
    }
}

fn trace_obstruction(
    trace: &str,
    common: impl FnOnce() -> Option<PathBuf>,
    refspecs: &[&str],
) -> Option<PathBuf> {
    let mut resolve = Some(common);
    let mut git_dir = None;
    for event in trace.lines().filter_map(fetch_trace_error) {
        let Some((reported, reference)) = event.location(refspecs) else {
            continue;
        };
        if git_dir.is_none() {
            let query = resolve.take()?;
            git_dir = Some(query()?.canonicalize().ok()?);
        }
        let common = git_dir.as_deref()?;
        let lock = reference.map_or_else(
            || observed_lock(common, reported),
            |reference| exact_ref_lock(common, reference, Some(reported)),
        );
        if lock.is_some() {
            return lock;
        }
    }
    None
}

#[derive(serde::Deserialize)]
struct FetchEvent<'a> {
    event: &'a str,
    sid: &'a str,
    fmt: Option<&'a str>,
    #[serde(borrow)]
    msg: Option<Cow<'a, str>>,
    name: Option<&'a str>,
    code: Option<i32>,
}

fn fetch_trace_error(line: &str) -> Option<FetchEvent<'_>> {
    let event: FetchEvent<'_> = serde_json::from_str(line).ok()?;
    // Git gives child processes a derived SID. Only inspect the local
    // top-level Git command's errors, never the transport's own events.
    (event.event == "error" && event.is_root()).then_some(event)
}

impl FetchEvent<'_> {
    fn is_root(&self) -> bool {
        !self.sid.is_empty() && !self.sid.contains('/')
    }

    fn location(&self, refspecs: &[&str]) -> Option<(&str, Option<&str>)> {
        let message = self.msg.as_deref()?.lines().next()?;
        match self.fmt? {
            "could not delete reference %s: %s"
            | "could not delete references: %s"
            | "fetching ref %s failed: %s" => Some((git_ref_path(message)?, None)),
            // Older Git's s_update_ref flattens its backend error into `%s`.
            // Require its exact lock failure and a destination of this fetch.
            "%s" => {
                let (reference, path) = message
                    .strip_prefix("cannot lock ref '")?
                    .split_once("': Unable to create '")?;
                let path = path.strip_suffix("': File exists.")?;
                (valid_local_ref(reference) && writes_ref(refspecs, reference))
                    .then_some((path, Some(reference)))
            }
            _ => None,
        }
    }
}

#[derive(Default)]
struct Invocation {
    started: bool,
    fetched: bool,
    exited: bool,
}

/// In the import failure path, Git finished before the Jujutsu backend
/// wrote its keep refs. Require every observed root invocation to finish,
/// and at least one of those invocations to actually be a fetch.
fn successful_git_fetches(trace: &str) -> Option<()> {
    let mut invocations = HashMap::<_, Invocation>::new();
    for line in trace.lines() {
        let event: FetchEvent<'_> = serde_json::from_str(line).ok()?;
        if !event.is_root() {
            continue;
        }
        let invocation = invocations.entry(event.sid).or_default();
        match event.event {
            "start" if !invocation.started => invocation.started = true,
            "cmd_name" if event.name == Some("fetch") => {
                if !invocation.started || invocation.exited {
                    return None;
                }
                invocation.fetched = true;
            }
            "exit" if event.code == Some(0) && invocation.started && !invocation.exited => {
                invocation.exited = true;
            }
            "start" | "exit" | "signal" => return None,
            "atexit" if event.code != Some(0) || !invocation.exited => return None,
            _ => {}
        }
    }
    (invocations.values().all(|invocation| invocation.exited)
        && invocations.values().any(|invocation| invocation.fetched))
    .then_some(())
}

fn jj_fetch_error_body(stderr: &str) -> Option<&str> {
    // The CLI writes its own status line before starting any transport.
    let mut remaining = if stderr.starts_with("Fetching from Git remotes: ") {
        stderr.split_once('\n')?.1
    } else {
        stderr
    };
    // Jujutsu prefixes each transport progress record and preserves its CR
    // or LF terminator. Stop at the first record we do not recognize.
    while remaining.starts_with("remote: ") || remaining.starts_with("git: ") {
        let end = remaining.get(remaining.find(['\r', '\n'])?..)?;
        remaining = end
            .strip_prefix("\r\n")
            .or_else(|| end.strip_prefix(['\r', '\n']))?;
    }
    Some(remaining)
}

fn jj_import_lock_path(stderr: &str) -> Option<&str> {
    let mut lines = jj_fetch_error_body(stderr)?.lines();
    if lines.next()? != "Error: Failed to import refs from underlying Git repo"
        || lines.next()? != "Caused by:"
    {
        return None;
    }
    let ancestor = lines.next()?.trim_start_matches([' ', '\t']);
    if !ancestor.starts_with("1: Ancestor of Git ref ")
        || !ancestor.ends_with(" is missing")
        || lines.next()?.trim_start_matches([' ', '\t']) != "2: Could not lock packed refs"
    {
        return None;
    }
    native_lock_path(
        lines
            .next()?
            .trim_start_matches([' ', '\t'])
            .strip_prefix("3: ")?,
    )
}

fn valid_local_ref(reference: &str) -> bool {
    reference.starts_with("refs/")
        && reference
            .split('/')
            .all(|part| !part.is_empty() && crate::ids::ref_segment_flaw(part).is_none())
}

fn writes_ref(refspecs: &[&str], reference: &str) -> bool {
    refspecs.iter().any(|refspec| {
        let Some((_, destination)) = refspec.split_once(':') else {
            return false;
        };
        destination.strip_suffix('*').map_or_else(
            || reference == destination,
            |prefix| {
                reference
                    .strip_prefix(prefix)
                    .is_some_and(|tail| !tail.is_empty())
            },
        )
    })
}

fn exact_ref_lock(common: &Path, reference: &str, reported: Option<&str>) -> Option<PathBuf> {
    let mut expected = common.join(reference);
    expected.as_mut_os_string().push(".lock");
    let reported = match reported {
        Some(path) => path,
        None => expected.to_str()?,
    };
    let lock = observed_lock(common, reported)?;
    (lock == expected).then_some(lock)
}

/// Jujutsu reduces rejected Git fetch updates to their local ref names.
/// Accept the top-level error after known fetch status lines, never a nested error.
pub(super) fn from_jj_fetch_rejection(
    stderr: &str,
    common: impl FnOnce() -> Option<PathBuf>,
) -> Vec<PathBuf> {
    let Some(references) = jj_fetch_error_body(stderr)
        .and_then(|body| body.strip_prefix("Error: Failed to update refs: "))
    else {
        return Vec::new();
    };
    let references = references.split(", ");
    if !references.clone().all(valid_local_ref) {
        return Vec::new();
    }
    let Some(common) = common().and_then(|path| path.canonicalize().ok()) else {
        return Vec::new();
    };
    references
        .filter_map(|reference| exact_ref_lock(&common, reference, None))
        .collect()
}

pub(super) fn from_native(
    error: &(dyn Error + 'static),
    common: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    let mut cause = Some(error);
    while let Some(error) = cause {
        let message = error.to_string();
        if let Some(path) = native_lock_path(&message) {
            return observed_lock(&common()?.canonicalize().ok()?, path);
        }
        cause = error.source();
    }
    None
}

fn git_lock_path(line: &str) -> Option<&str> {
    let message = line
        .strip_prefix("fatal: ")
        .or_else(|| line.strip_prefix("error: "))?;
    git_ref_path(message)
}

fn git_ref_path(message: &str) -> Option<&str> {
    if let Some(path) = message.strip_prefix("unable to create file ") {
        return packed_temporary_path(path);
    }
    let path_and_cause = if let Some(path) = message.strip_prefix("Unable to create '") {
        path
    } else if message.starts_with("update_ref failed for ref '")
        || message.starts_with("cannot lock ref '")
        || message.starts_with("could not delete reference ")
        || message.starts_with("could not delete references: ")
        || message.starts_with("fetching ref ")
    {
        if let Some((_, path)) = message.split_once(": Unable to create '") {
            path
        } else {
            let (_, path) = message.split_once(": unable to create file ")?;
            return packed_temporary_path(path);
        }
    } else {
        return None;
    };
    path_and_cause
        .strip_suffix("': File exists.")
        .or_else(|| path_and_cause.strip_suffix("': File exists"))
}

fn packed_temporary_path(path_and_cause: &str) -> Option<&str> {
    let path = path_and_cause.strip_suffix(": File exists")?;
    (Path::new(path).file_name()? == "packed-refs.new").then_some(path)
}

// This Gitoxide message is specific to AlreadyExists. The outer "Could not
// lock packed refs" also covers permission and other I/O errors.
fn native_lock_path(message: &str) -> Option<&str> {
    let message = message.strip_prefix("The lock for resource ")?;
    let (resource, remainder, lock_separator, suffix) =
        if let Some(message) = message.strip_prefix('"') {
            let (resource, remainder) = message.split_once("\" could not be obtained ")?;
            (
                resource,
                remainder,
                " attempt(s). The lockfile at \"",
                "\" might need manual deletion.",
            )
        } else {
            let (resource, remainder) = message
                .strip_prefix('\'')?
                .split_once("' could not be obtained ")?;
            (
                resource,
                remainder,
                " attempt(s). The lockfile at '",
                "' might need manual deletion.",
            )
        };
    let (_, lock) = remainder.split_once(lock_separator)?;
    let lock = lock.strip_suffix(suffix)?;
    (lock.strip_suffix(".lock")? == resource).then_some(lock)
}

#[cfg(test)]
#[test]
fn handles_gitoxide_path_quoting_without_weakening_lock_validation() {
    for quotes in ['\'', '"'] {
        let message = format!(
            "The lock for resource {quotes}/repo/packed-refs{quotes} could not be obtained \
             after 1.00s after 15 attempt(s). The lockfile at {quotes}/repo/packed-refs.lock{quotes} \
             might need manual deletion."
        );
        assert_eq!(native_lock_path(&message), Some("/repo/packed-refs.lock"));
        assert_eq!(
            native_lock_path(&message.replace("/repo/packed-refs.lock", "/other/packed-refs.lock")),
            None
        );
    }
    assert_eq!(native_lock_path("Could not lock packed refs"), None);
}

fn observed_lock(common: &Path, reported: &str) -> Option<PathBuf> {
    if reported.contains(|c: char| c.is_control() || c == '\u{fffd}') {
        return None;
    }
    let reported = Path::new(reported);
    if !reported.is_absolute() {
        return None;
    }
    // Canonicalize only the parent. A symlink in place of the lock is not
    // evidence of a regular ref lock, even if its referent exists.
    let path = reported
        .parent()?
        .canonicalize()
        .ok()?
        .join(reported.file_name()?);
    let relative = path.strip_prefix(common).ok()?;
    let is_ref_file = relative == Path::new("packed-refs.new")
        || relative == Path::new("packed-refs.lock")
        || relative.starts_with("refs/")
            && relative
                .extension()
                .is_some_and(|extension| extension == "lock");
    if !is_ref_file {
        return None;
    }
    regular_file(path)
}

/// Check the literal packed lock before a workspace write can leave a partial
/// destination. The caller supplies the local repository's common directory.
pub(super) fn local_packed_refs_lock(common: &Path) -> Option<PathBuf> {
    regular_file(common.canonicalize().ok()?.join("packed-refs.lock"))
}

fn regular_file(path: PathBuf) -> Option<PathBuf> {
    std::fs::symlink_metadata(&path)
        .ok()?
        .is_file()
        .then_some(path)
}

pub(super) fn append_advice(detail: &mut String, lock: &Path) {
    let _ = write!(detail, "\n{}", Advice(lock));
}

pub(super) struct Advice<'a>(pub(super) &'a Path);

impl fmt::Display for Advice<'_> {
    #[allow(
        clippy::unnecessary_debug_formatting,
        reason = "debug formatting quotes paths with spaces and escapes control characters"
    )]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let temporary = self
            .0
            .file_name()
            .is_some_and(|name| name == "packed-refs.new");
        let kind = if temporary {
            "Git temporary ref file"
        } else {
            "Git ref lock"
        };
        write!(
            f,
            "{kind}: {:?}. Remove this file only if no Git or Jujutsu process uses this repository, \
             including any linked Git worktree or Jujutsu workspace that shares it.",
            self.0
        )?;
        if temporary {
            f.write_str(" Do not remove packed-refs.")?;
        }
        f.write_str(" Retry the command.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(
        clippy::expect_used,
        reason = "a fixture that cannot proceed is a test failure"
    )]
    fn recovery_advice_requires_an_existing_local_ref_lock() {
        let scratch = tempfile::tempdir().expect("scratch directory");
        let scratch = scratch
            .path()
            .canonicalize()
            .expect("absolute scratch path");
        let common = scratch.join("git dir");
        std::fs::create_dir_all(common.join("refs/heads")).expect("ref directory");
        let local = common.join("refs/heads/branch.lock");
        std::fs::write(&local, "").expect("local lock");
        let outside = scratch.join("packed-refs.lock");
        std::fs::write(&outside, "").expect("outside lock");
        let non_ref = common.join("index.lock");
        std::fs::write(&non_ref, "").expect("non-ref lock");
        let symlink = common.join("refs/heads/symlink.lock");
        std::os::unix::fs::symlink(&local, &symlink).expect("symlink in place of lock");
        let control = common.join("refs/heads/control\u{1b}.lock");
        std::fs::write(&control, "").expect("file whose name has a control character");

        let detect = |path: &Path, cause: &str| {
            from_stderr(
                &format!("fatal: Unable to create '{}': {cause}.", path.display()),
                || Some(common.clone()),
            )
        };

        assert_eq!(detect(&local, "File exists").as_ref(), Some(&local));
        assert_eq!(detect(&local, "Permission denied"), None);
        for path in [
            common.join("refs/heads/missing.lock"),
            common.join("../packed-refs.lock"),
            non_ref,
            symlink,
            control,
        ] {
            assert_eq!(detect(&path, "File exists"), None, "{path:?}");
        }
    }

    #[test]
    #[allow(
        clippy::expect_used,
        reason = "a fixture that cannot proceed is a test failure"
    )]
    fn packed_lock_is_named_for_git_pruning_and_indented_jujutsu_causes() {
        let scratch = tempfile::tempdir().expect("scratch directory");
        let common = scratch
            .path()
            .canonicalize()
            .expect("absolute scratch path");
        let lock = common.join("packed-refs.lock");
        std::fs::write(&lock, "").expect("packed ref lock");
        let worktree = common.join("worktrees/linked");
        std::fs::create_dir_all(&worktree).expect("linked worktree path");
        let packed = worktree.join("../../packed-refs");

        for stderr in [
            format!(
                "error: could not delete reference refs/knives-remotes/origin/gone: \
                 Unable to create '{}': File exists.",
                lock.display()
            ),
            format!(
                "Internal error: Failed to load the repo\nCaused by:\n  1: Could not lock packed refs\n\
                 \t2: The lock for resource '{packed}' could not be obtained after 1.00s \
                 after 16 attempt(s). The lockfile at '{packed}.lock' might need manual deletion.",
                packed = packed.display()
            ),
        ] {
            assert_eq!(
                from_stderr(&stderr, || Some(common.clone())).as_ref(),
                Some(&lock),
                "{stderr}"
            );
        }
    }

    #[test]
    #[allow(
        clippy::expect_used,
        reason = "a fixture that cannot proceed is a test failure"
    )]
    fn packed_refs_temporary_file_is_distinct_from_the_authoritative_refs_file() {
        let scratch = tempfile::tempdir().expect("scratch directory");
        let common = scratch
            .path()
            .canonicalize()
            .expect("absolute scratch path");
        let temporary = common.join("packed-refs.new");
        let authoritative = common.join("packed-refs");
        std::fs::write(&temporary, b"uncommitted refs\n").expect("plant Git's temporary file");
        std::fs::write(&authoritative, b"packed refs\n").expect("plant Git's authoritative file");
        let detect = |path: &Path, cause: &str| {
            from_stderr(
                &format!(
                    "error: could not delete reference refs/knives-remotes/origin/gone: \
                     unable to create file {}: {cause}",
                    path.display()
                ),
                || Some(common.clone()),
            )
        };

        let reported = detect(&temporary, "File exists").expect("name Git's temporary file");
        assert_eq!(reported, temporary);
        assert_eq!(
            from_stderr(
                &format!(
                    "fatal: unable to create file {}: File exists",
                    temporary.display()
                ),
                || Some(common.clone())
            )
            .as_ref(),
            Some(&temporary)
        );
        assert_eq!(detect(&authoritative, "File exists"), None);
        assert_eq!(detect(&temporary, "Permission denied"), None);
        let advice = Advice(&reported).to_string();
        assert!(advice.contains("temporary ref file"), "{advice}");
        assert!(
            advice.contains("only if no Git or Jujutsu process uses"),
            "{advice}"
        );
        assert!(advice.contains("Do not remove packed-refs."), "{advice}");
    }

    #[test]
    fn trace_evidence_requires_the_local_ref_writer_format_and_session() {
        let event = |sid: &str, fmt: &str| {
            serde_json::json!({
                "event": "error",
                "sid": sid,
                "fmt": fmt,
                "msg": "could not delete reference refs/heads/gone: \
                        unable to create file /repo/.git/packed-refs.new: File exists",
            })
            .to_string()
        };
        let prune = "could not delete reference %s: %s";
        let path = |sid, fmt| {
            fetch_trace_error(&event(sid, fmt))?
                .location(&[])
                .map(|(path, _)| path.to_owned())
        };
        assert_eq!(
            path("local", prune).as_deref(),
            Some("/repo/.git/packed-refs.new")
        );
        assert_eq!(path("local/child", prune), None);
        assert_eq!(path("local", "remote error: %s"), None);
        assert_eq!(path("local", "%s"), None);
    }

    #[test]
    #[allow(
        clippy::expect_used,
        reason = "a fixture that cannot proceed is a test failure"
    )]
    fn generic_fetch_events_require_the_exact_lock_of_a_fetch_destination() {
        let scratch = tempfile::tempdir().expect("scratch directory");
        let common = scratch
            .path()
            .canonicalize()
            .expect("absolute scratch path");
        let reference = "refs/knives-remotes/origin/beta";
        let lock = common.join(format!("{reference}.lock"));
        std::fs::create_dir_all(lock.parent().expect("ref directory"))
            .expect("create ref directory");
        std::fs::write(&lock, "").expect("plant the tracking lock");
        let other = lock.with_file_name("other.lock");
        std::fs::write(&other, "").expect("plant a different lock");
        let trace = FetchTrace::new().expect("private trace");
        let detect = |refspecs: &[&str], reported: &Path| {
            let event = serde_json::json!({
                "event": "error",
                "sid": "local",
                "fmt": "%s",
                "msg": format!(
                    "cannot lock ref '{reference}': Unable to create '{}': File exists.\n\n\
                     Another git process seems to be running in this repository.",
                    reported.display()
                ),
            });
            std::fs::write(trace.0.path(), event.to_string()).expect("write local Git event");
            trace.obstruction(|| Some(common.clone()), refspecs)
        };
        let wildcard = "refs/knives/*:refs/knives-remotes/origin/*";
        let exact = "refs/knives/beta:refs/knives-remotes/origin/beta";
        assert_eq!(detect(&[wildcard], &lock).as_ref(), Some(&lock));
        assert_eq!(detect(&[exact], &lock).as_ref(), Some(&lock));
        assert_eq!(detect(&[], &lock), None);
        assert_eq!(
            detect(&["refs/knives/*:refs/knives-remotes/other/*"], &lock),
            None
        );
        assert_eq!(detect(&[wildcard], &other), None);
    }

    #[test]
    #[allow(
        clippy::expect_used,
        reason = "a fixture that cannot proceed is a test failure"
    )]
    fn native_import_evidence_requires_the_jujutsu_error_and_every_git_exit() {
        let scratch = tempfile::tempdir().expect("scratch directory");
        let common = scratch
            .path()
            .canonicalize()
            .expect("absolute scratch path");
        let packed = common.join("packed-refs");
        let lock = common.join("packed-refs.lock");
        std::fs::write(&lock, "").expect("plant the packed lock");
        let trace = FetchTrace::new().expect("private trace");
        let native = format!(
            "Error: Failed to import refs from underlying Git repo\n\
             Caused by:\n\
             1: Ancestor of Git ref main@upstream is missing\n\
             2: Could not lock packed refs\n\
             3: The lock for resource '{packed}' could not be obtained after 1.00s \
             after 15 attempt(s). The lockfile at '{packed}.lock' might need manual deletion.",
            packed = packed.display()
        );
        let start = concat!(
            "{\"event\":\"start\",\"sid\":\"fetch\"}\n",
            "{\"event\":\"cmd_name\",\"sid\":\"fetch\",\"name\":\"fetch\"}\n"
        );
        let success = format!("{start}{{\"event\":\"exit\",\"sid\":\"fetch\",\"code\":0}}\n");
        let failed = format!("{start}{{\"event\":\"exit\",\"sid\":\"fetch\",\"code\":1}}\n");
        let unfinished = format!("{success}{{\"event\":\"start\",\"sid\":\"second\"}}\n");
        let forwarded =
            format!("Error: Git process failed: External git program failed:\n{native}");
        let progress = "remote: Counting objects: 3, done.        \n\
                        git: From the upstream repository        \n";
        let after_progress = format!("{progress}{native}");
        let after_carriage_return = format!("remote: Resolving deltas: 100%\r{native}");
        let after_status = format!("Fetching from Git remotes: origin, upstream\n{after_progress}");
        let unrecognized = format!("{progress}unrecognized transport continuation\n{native}");
        let remote_only = format!("remote: {}", native.replace('\n', "\nremote: "));
        let detect = |events: &str, stderr: &str| {
            std::fs::write(trace.0.path(), events).expect("write local Git events");
            trace.jj_fetch_obstruction(stderr, || Some(common.clone()))
        };
        assert_eq!(detect(&success, &native).as_ref(), Some(&lock));
        assert_eq!(detect(&success, &after_progress).as_ref(), Some(&lock));
        assert_eq!(detect(&success, &after_status).as_ref(), Some(&lock));
        assert_eq!(
            detect(&success, &after_carriage_return).as_ref(),
            Some(&lock)
        );
        assert_eq!(detect(&failed, &after_progress), None);
        assert_eq!(detect(&failed, &after_status), None);
        assert_eq!(detect(&success, &unrecognized), None);
        assert_eq!(detect(&success, &remote_only), None);
        assert_eq!(detect("", &native), None);
        assert_eq!(detect(&failed, &native), None);
        assert_eq!(detect(&unfinished, &native), None);
        assert_eq!(detect(&success, &forwarded), None);
        assert_eq!(detect(&success, &native.replace("2: ", "4: ")), None);
    }

    #[test]
    #[allow(
        clippy::expect_used,
        reason = "a fixture that cannot proceed is a test failure"
    )]
    fn a_jujutsu_rejection_names_only_existing_exact_ref_locks() {
        let scratch = tempfile::tempdir().expect("scratch directory");
        let common = scratch
            .path()
            .canonicalize()
            .expect("absolute scratch path");
        let upstream = common.join("refs/remotes/upstream");
        std::fs::create_dir_all(&upstream).expect("remote-tracking ref directory");
        let main = upstream.join("main.lock");
        let topic = upstream.join("topic.lock");
        for lock in [&main, &topic, &upstream.join("unreported.lock")] {
            std::fs::write(lock, "").expect("plant a lock");
        }
        std::os::unix::fs::symlink(&upstream, common.join("refs/remotes/alias"))
            .expect("alias a ref directory");
        let detect = |stderr| from_jj_fetch_rejection(stderr, || Some(common.clone()));

        assert_eq!(
            detect(
                "Error: Failed to update refs: refs/remotes/upstream/main, \
                 refs/remotes/upstream/missing, refs/remotes/alias/main, refs/remotes/upstream/topic"
            ),
            [main.clone(), topic]
        );
        assert_eq!(
            detect(
                "Fetching from Git remotes: origin, upstream\n\
                 git: From the upstream repository\n\
                 Error: Failed to update refs: refs/remotes/upstream/main"
            ),
            [main]
        );
        assert_eq!(
            detect(
                "Error: Git process failed: External git program failed:\n\
                 fatal: remote error: fixture refusal\n\
                 Error: Failed to update refs: refs/remotes/upstream/main"
            ),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            detect(
                "Fetching from Git remotes: origin, upstream\n\
                 Error: Git process failed: External git program failed:\n\
                 fatal: remote error: fixture refusal\n\
                 Error: Failed to update refs: refs/remotes/upstream/main"
            ),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            detect("Error: Failed to update refs: refs/remotes/alias/../upstream/main"),
            Vec::<PathBuf>::new()
        );
    }
}
