//! `knives register`: add a checkout's entry to the registry.
//!
//! The agent that works in a fork registers it. An entry grants fork commands
//! and the managed notice, never guidance (`[trust]` decides that), so adding
//! one needs no person. The entry goes into the file the registry is made
//! from: the registry itself, or the one file a render makes it from. A
//! checkout whose `upstream` the registry already lists is named rather than
//! re-described, because the entry is the identity and one upstream cannot be
//! two entries; one whose `origin` is an entry's under another `upstream` is
//! refused with both spellings, since a second entry would make one fork two.

use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context as _;

use crate::bind::{self, Unbound};
use crate::cli::Exit;
use crate::config::{self, ConfigError, Registry, RepoEntry, default_config_path};
use crate::hook::resolve::guidance_name;
use crate::ids::RepoName;
use crate::ledger::{inline_human_text, problem_human_text};
use crate::lock::LockWait;
use crate::remote_url::{remote_host, repository_name, same_remote, url_owner};

/// What `register` decided about a directory, so the caller renders rather
/// than re-deriving.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::large_enum_variant,
    reason = "decided once per invocation; the snippet's entry is the payload"
)]
pub enum Outcome {
    /// The checkout's `upstream` is already an entry's.
    AlreadyRegistered { name: RepoName },
    /// A checkout the registry does not list: the entry to add for it, the
    /// checkout it describes, and what looks miswired in its remotes.
    Unregistered {
        name: String,
        entry: RepoEntry,
        root: PathBuf,
        warnings: Vec<String>,
    },
    /// Not a repository, a `.jj` with no `.git` (not colocated), a git clone
    /// with no jj store (the hook binds those; fork verbs do not), or a checkout
    /// missing a role: the refusal line.
    Refused(String),
}

/// Decide for the checkout `path` is inside.
///
/// `path` may be any directory inside the checkout: [`bind::verb_checkout`]
/// finds the colocated checkout, a workspace's through git. Only remotes
/// already named for a role are adopted. Guessing which arbitrary remote is
/// the upstream is a coin flip, and a wrong upstream makes every landed check
/// answer about the wrong repository.
///
/// # Errors
///
/// Returns an error when the checkout's remotes cannot be read, in git's words.
pub fn outcome_for(path: &Path, registry: &Registry) -> anyhow::Result<Outcome> {
    let root = match bind::verb_checkout(path) {
        Ok(root) => root,
        Err(Unbound::NotInsideARepository) => {
            return Ok(Outcome::Refused(format!(
                "{} is not a repository",
                path.display()
            )));
        }
        Err(unbound) => return Ok(Outcome::Refused(unbound.message(registry))),
    };
    Ok(decide(&root, &bind::remotes(&root)?, registry))
}

fn decide(root: &Path, remotes: &BTreeMap<String, String>, registry: &Registry) -> Outcome {
    let upstream = remotes.get("upstream");
    let origin = remotes.get("origin");
    let (Some(upstream), Some(origin)) = (upstream, origin) else {
        let found: Vec<&str> = remotes.keys().map(String::as_str).collect();
        let absent: Vec<&str> = [("upstream", upstream), ("origin", origin)]
            .iter()
            .filter(|(_, value)| value.is_none())
            .map(|(role, _)| *role)
            .collect();
        return Outcome::Refused(format!(
            "{} has remotes [{}] but no remote named {}; rename a remote to its role, or add one",
            root.display(),
            found.join(", "),
            absent.join(" or ")
        ));
    };
    if let Some((name, _)) = bind::entry_for(registry, upstream) {
        return Outcome::AlreadyRegistered { name };
    }
    Outcome::Unregistered {
        name: guidance_name(root),
        entry: RepoEntry {
            release: remotes.get("release").cloned(),
            ..RepoEntry::new(upstream, origin)
        },
        root: root.to_owned(),
        warnings: miswiring_warnings(remotes),
    }
}

/// An untracked remote that looks like another fork of upstream: the wiring
/// that produced months of misleading unpushed findings on six real forks,
/// with `origin` pointing at an org copy while the personal fork sat as an ad
/// hoc remote.
fn miswiring_warnings(remotes: &BTreeMap<String, String>) -> Vec<String> {
    let (Some(upstream), Some(origin)) = (remotes.get("upstream"), remotes.get("origin")) else {
        return Vec::new();
    };
    let (Some(upstream_name), Some(upstream_owner), Some(origin_owner)) = (
        repository_name(upstream),
        url_owner(upstream),
        url_owner(origin),
    ) else {
        return Vec::new();
    };
    let upstream_host = remote_host(upstream);

    remotes
        .iter()
        .filter_map(|(name, url)| {
            if matches!(name.as_str(), "upstream" | "origin" | "release") {
                return None;
            }
            let (Some(name_of_remote), Some(owner)) = (repository_name(url), url_owner(url))
            else {
                return None;
            };
            if !name_of_remote.eq_ignore_ascii_case(upstream_name)
                || owner.eq_ignore_ascii_case(upstream_owner)
                || owner.eq_ignore_ascii_case(origin_owner)
            {
                return None;
            }
            if let (Some(host), Some(upstream_host)) = (remote_host(url), upstream_host)
                && !host.eq_ignore_ascii_case(upstream_host)
            {
                return None;
            }
            Some(format!(
                "origin is {origin}; untracked remote {name} looks like another fork of upstream ({url}). knives treats origin as YOUR fork — the one your branches push to and your PR heads live on. If {name} is that fork, rename remotes so it is origin."
            ))
        })
        .collect()
}

/// The `[repos.<name>]` header as the registry file spells it. TOML quotes a
/// table key otherwise than a string value, which may take a triple-quoted
/// form no header allows, so the header comes from serializing an entry under
/// `name` whose fields are plain strings, which nothing else can fail. Should
/// it fail anyway, the key is written as a TOML basic string: the registry
/// refuses a key with a control character, so escaping `\` and `"` is enough.
pub(crate) fn table_header(name: &str) -> String {
    snippet(name, &RepoEntry::new("", ""))
        .ok()
        .and_then(|text| text.lines().next().map(str::to_owned))
        .unwrap_or_else(|| {
            format!(
                "[repos.\"{}\"]",
                name.replace('\\', "\\\\").replace('"', "\\\"")
            )
        })
}

/// Serializes one repository entry as registry TOML.
///
/// # Errors
///
/// Returns an error when a field cannot be represented in TOML.
pub fn snippet(name: &str, entry: &RepoEntry) -> Result<String, toml::ser::Error> {
    let registry = Registry {
        repos: BTreeMap::from([(name.to_owned(), entry.clone())]),
        ..Registry::default()
    };
    toml::to_string_pretty(&registry)
}

/// Adds the checkout's entry to the file the registry is made from and prints
/// it, or prints the name a registered checkout already has. `name` replaces
/// the key [`guidance_name`] gives the checkout.
///
/// Most of what is printed here was written by someone else. A warning quotes
/// the remote names and URLs of the checkout's git config
/// ([`miswiring_warnings`]); the lines under the entry name paths from the
/// environment and from a record this process did not write ([`rendering`]),
/// and a key taken from a directory's name or `--name`. Each goes out through
/// [`inline_human_text`], which keeps it the one line it is built as. A
/// refusal names the directory, its remotes and, when git could not be read,
/// git's own wrapped answer, and a registry error quotes the file: those go
/// out through [`problem_human_text`], which folds their lines into one. The
/// name of an already registered checkout is the registry's key, which the
/// registry refuses to load with a control character in it
/// ([`crate::ledger::is_ledger_component`]), so it goes out as it is.
///
/// The entry stays raw: it is the TOML written to the file, and TOML is the
/// reader that escapes it — `toml` writes a control character in a string as
/// `\u001B`, never as a byte a terminal acts on.
///
/// # Errors
///
/// Returns errors from reading the checkout's remotes, serializing the entry,
/// taking the lock, or reading or writing the file.
pub fn run(
    target: Option<PathBuf>,
    name: Option<String>,
    registry: &Registry,
) -> anyhow::Result<Exit> {
    let path = match target {
        Some(given) => given,
        None => std::env::current_dir()?,
    };
    let (name, entry, root, warnings) = match outcome_for(&path, registry)? {
        Outcome::AlreadyRegistered { name } => {
            println!("already registered as {name}");
            return Ok(Exit::Ok);
        }
        Outcome::Refused(line) => {
            say_problem(&line);
            return Ok(Exit::Usage);
        }
        Outcome::Unregistered {
            name: directory,
            entry,
            root,
            warnings,
        } => (name.unwrap_or(directory), entry, root, warnings),
    };
    for warning in &warnings {
        say(&format!("  warning: {warning}"));
    }
    let candidate = Candidate {
        root: &root,
        name: &name,
        entry: &entry,
        text: &snippet(&name, &entry)?,
    };
    let registry_path = default_config_path();
    let provenance = rendering(&registry_path);
    let destination = match &provenance {
        Rendering::None => Destination {
            registry: &registry_path,
            file: &registry_path,
            rendered: false,
        },
        Rendering::From(source) => Destination {
            registry: &registry_path,
            file: source,
            rendered: true,
        },
        Rendering::Unknown(record) => {
            print!("{}", candidate.text);
            let shown_registry = registry_path.display();
            say(&format!(
                "wrote nothing: {shown_registry} is rendered from another file, and knives could \
                 not read one existing source file from {}, the render's record beside it; add \
                 the entry above at the end of the file the render reads (the tool that renders \
                 {shown_registry} names it), and commit it where it lives: an entry written into \
                 {shown_registry} does not last",
                record.display()
            ));
            return Ok(Exit::Incomplete);
        }
    };
    let added = add(&destination, &candidate)?;
    Ok(report(&destination, &candidate, &added))
}

/// One line of [`run`]'s that holds text from outside this process, escaped.
fn say(line: &str) {
    eprintln!("{}", inline_human_text(line));
}

/// A refusal of [`run`]'s whose text may span lines (git's, or a registry
/// error quoting the file), folded into one.
fn say_problem(line: &str) {
    eprintln!("{}", problem_human_text(line));
}

/// The entry [`run`] adds: its key, the entry, its TOML `text` (the key's
/// `[repos.<name>]` header first, quoted as TOML quotes it), and the checkout
/// it describes.
#[derive(Debug)]
struct Candidate<'a> {
    root: &'a Path,
    name: &'a str,
    entry: &'a RepoEntry,
    text: &'a str,
}

impl Candidate<'_> {
    /// The entry's `[repos.<name>]` header, as the file holds it.
    fn header(&self) -> &str {
        self.text.lines().next().unwrap_or_default()
    }
}

/// Where the entry goes: `file` is `registry` itself, or, `rendered`, the
/// one file a render makes `registry` from ([`rendering`]).
#[derive(Debug)]
struct Destination<'a> {
    registry: &'a Path,
    file: &'a Path,
    rendered: bool,
}

/// Print what [`add`] came to.
fn report(destination: &Destination<'_>, candidate: &Candidate<'_>, added: &Added) -> Exit {
    let (file, registry) = (destination.file.display(), destination.registry.display());
    let header = candidate.header();
    // A rendered source is read as the registry it becomes, so a registry error
    // names the registry while its line is the source's.
    let read_as = if destination.rendered {
        format!(" (read as {registry}, which is rendered from it)")
    } else {
        String::new()
    };
    let commit = if destination.rendered {
        format!("; commit {file} where it lives, by that repository's rules")
    } else {
        String::new()
    };
    match added {
        Added::Wrote => {
            print!("{}", candidate.text);
            if destination.rendered {
                say(&format!(
                    "wrote {header} into {file}: {registry} is rendered from it, so knives reads \
                     the entry after the next render that succeeds{commit}"
                ));
            } else {
                say(&format!(
                    "wrote {header} into {file}; hooks reload the registry on every event, so \
                     it takes effect on the next tool call"
                ));
            }
            eprintln!(
                "  convention: origin = your fork (push target, PR heads); upstream = the maintainer's repo (fetch only)"
            );
            Exit::Ok
        }
        Added::AlreadyThere(existing) => {
            println!("already registered as {existing}");
            if destination.rendered {
                say(&format!(
                    "{file} has it, and {registry} is rendered from that file, so knives reads \
                     the entry after the next render that succeeds"
                ));
            }
            Exit::Ok
        }
        Added::Disagrees {
            fork,
            header: fork_header,
            upstream,
        } => {
            let (root, remote) = (candidate.root.display(), &candidate.entry.upstream);
            // The command is one a reader pastes: each path or URL is one shell word.
            let command = format!(
                "git -C {} remote set-url upstream {}",
                crate::ledger::shell_word(&root.to_string()),
                crate::ledger::shell_word(upstream)
            );
            say(&format!(
                "wrote nothing: {root} has {fork}'s origin, but its upstream remote is {remote} \
                 and {file} says {fork}'s upstream is {upstream}; a second entry would make one \
                 fork two. Correct the side that is wrong: run `{command}`, or set upstream = \
                 \"{remote}\" under {fork_header} in \
                 {file}{commit}"
            ));
            Exit::Usage
        }
        Added::NameTaken { upstream } => {
            say(&format!(
                "wrote nothing: {file} already has {header}, for upstream {upstream}; run this \
                 register command again with --name <a name no entry has>"
            ));
            Exit::Usage
        }
        Added::Unloadable(error) => {
            say_problem(&format!(
                "wrote nothing: {file}{read_as} does not load as a registry: {error}"
            ));
            Exit::Incomplete
        }
        Added::Refused(error) => {
            say_problem(&format!(
                "wrote nothing: {file}{read_as} would not load as a registry with {header} \
                 added: {error}"
            ));
            Exit::Usage
        }
    }
}

/// What adding an entry to the registry's file came to.
#[derive(Debug)]
enum Added {
    /// The file now holds the entry.
    Wrote,
    /// The file already has an entry for this upstream, under this name: one
    /// a render has not put in the registry yet, or one another register
    /// wrote after this one read the registry.
    AlreadyThere(RepoName),
    /// The file has an entry, `fork` (its `[repos.<fork>]` header as TOML
    /// quotes it), whose `origin` is the checkout's, for this other `upstream`.
    Disagrees {
        fork: String,
        header: String,
        upstream: String,
    },
    /// The file has an entry of this name, for this other upstream.
    NameTaken { upstream: String },
    /// The file, as it is, does not load as a registry.
    Unloadable(ConfigError),
    /// The file would not load as a registry with the entry.
    Refused(ConfigError),
}

/// Add the candidate's entry at the end of the destination's file.
///
/// The file is read, checked and written under an advisory lock on the
/// directory that holds it ([`lock_directory`]), so registers that write one
/// file never write over each other's entry, whatever registry each reads,
/// and no lock file appears beside a file another repository tracks. Under
/// that lock, the file as it is now decides: an entry for the same upstream
/// or the same origin, or the same name, is found there even when the
/// registry has not been rendered from it yet. The file keeps its text,
/// comments and layout included, and the entry follows it after one blank
/// line. The new text must load as the registry, every check of
/// [`config::load`] included, before anything is written: a rendered source
/// is read as the registry it becomes, with that registry's private overlay
/// and relative paths.
fn add(destination: &Destination<'_>, candidate: &Candidate<'_>) -> anyhow::Result<Added> {
    let real = real_path(destination.file)?;
    let directory = lock_directory(&real)?;
    let old = match std::fs::read_to_string(&real) {
        Ok(old) => old,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).with_context(|| format!("reading {}", real.display())),
    };
    let current = match config::parse(&old, destination.registry) {
        Ok(current) => current,
        Err(error) => return Ok(Added::Unloadable(error)),
    };
    let entry = candidate.entry;
    if let Some((existing, _)) = bind::entry_for(&current, &entry.upstream) {
        return Ok(Added::AlreadyThere(existing));
    }
    if let Some((fork, found)) = current
        .repos
        .iter()
        .find(|(_, found)| same_remote(&found.origin, &entry.origin))
    {
        return Ok(Added::Disagrees {
            fork: fork.clone(),
            header: snippet(fork, found)?
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned(),
            upstream: found.upstream.clone(),
        });
    }
    if let Some(taken) = current.repos.get(candidate.name) {
        return Ok(Added::NameTaken {
            upstream: taken.upstream.clone(),
        });
    }
    let mut new = old;
    if !new.is_empty() {
        if !new.ends_with('\n') {
            new.push('\n');
        }
        new.push('\n');
    }
    new.push_str(candidate.text);
    if let Err(error) = config::parse(&new, destination.registry) {
        return Ok(Added::Refused(error));
    }
    replace(&real, &new, &directory)?;
    Ok(Added::Wrote)
}

/// Where `file` really is: a symlinked file is written where the link
/// points, and the link stays. A path with nothing at it is a new file. A
/// link whose file is gone is refused: writing at the link's path would put a
/// file in its place and cut what it joins.
fn real_path(file: &Path) -> anyhow::Result<PathBuf> {
    match std::fs::canonicalize(file) {
        Ok(real) => Ok(real),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(file)
                    .is_err_and(|absent| absent.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(file.to_owned())
        }
        Err(error) => Err(error).with_context(|| format!("resolving {}", file.display())),
    }
}

/// Take the advisory lock (`flock`) on the directory that holds `file`,
/// making the directory if it is not there. The open handle holds it, so the
/// kernel lets it go however this process ends. A holder keeps it for one
/// read and one write of the file, so a waiter gives up after
/// [`LockWait::CLAIM`]'s deadline rather than hanging behind a holder that
/// hung.
fn lock_directory(file: &Path) -> anyhow::Result<File> {
    let parent = file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let directory = File::open(parent).with_context(|| format!("opening {}", parent.display()))?;
    let started = Instant::now();
    loop {
        match directory.try_lock() {
            Ok(()) => return Ok(directory),
            Err(TryLockError::WouldBlock) if started.elapsed() < LockWait::CLAIM.deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(TryLockError::WouldBlock) => anyhow::bail!(
                "wrote nothing: another knives register held the lock on {} for {}s; run this \
                 register command again",
                parent.display(),
                LockWait::CLAIM.deadline.as_secs()
            ),
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("locking {}", parent.display()));
            }
        }
    }
}

/// Write `text` to `real` whole: to a temporary file beside it, synced, then
/// renamed over it, and the rename synced through `directory`, the locked
/// handle on the directory that holds it. A reader sees the old file or the
/// new one and never part of one. The new file keeps the old one's
/// permission bits, set before any text is written, so the text is never
/// readable more widely than the file it replaces; a first file gets what
/// any new file gets there, `0666` under the umask.
fn replace(real: &Path, text: &str, directory: &File) -> anyhow::Result<()> {
    let written = || format!("writing {}", real.display());
    let kept = match std::fs::metadata(real) {
        Ok(metadata) => Some(metadata.permissions()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(written),
    };
    let parent = real
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // A replacement starts as the temporary file's own 0600 and takes the old
    // file's bits before the text goes in.
    let mut builder = tempfile::Builder::new();
    if kept.is_none() {
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut temp = builder
        .tempfile_in(parent)
        .with_context(|| format!("creating a temporary file in {}", parent.display()))?;
    if let Some(permissions) = kept {
        temp.as_file()
            .set_permissions(permissions)
            .with_context(written)?;
    }
    temp.write_all(text.as_bytes()).with_context(written)?;
    temp.as_file().sync_all().with_context(written)?;
    temp.persist(real)
        .map_err(|error| error.error)
        .with_context(written)?;
    directory.sync_all().with_context(written)
}

/// Whether the registry is written by a render from another file, and from
/// which, as the record a render keeps beside it says.
#[derive(Debug, PartialEq, Eq)]
enum Rendering {
    /// No record: the registry is the file an entry goes into.
    None,
    /// The record names one existing file by its absolute path.
    From(PathBuf),
    /// A record is there, at this path, but names no one existing source:
    /// it has no `source` line, a relative one, one whose file is gone, two
    /// or more, it is not text, or it cannot be read. The registry is still
    /// rendered, so an entry written into it would not last either.
    Unknown(PathBuf),
}

/// Read the record a render keeps beside `registry`:
/// `<registry>.source-sha256`, whose line `source <path>` holds the absolute
/// path of the file the registry is rendered from. An entry written into a
/// rendered registry does not survive the render (it is replaced, or the
/// render refuses to run until it is moved), so [`run`] writes the source.
///
/// A relative path would be read against the caller's directory, not the
/// render's, and a path whose file does not exist (a source since moved, or
/// a name the record could not hold on one line) is not a place to write.
fn rendering(registry: &Path) -> Rendering {
    let mut record = registry.as_os_str().to_owned();
    record.push(".source-sha256");
    let record = PathBuf::from(record);
    let bytes = match std::fs::read(&record) {
        Ok(bytes) => bytes,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(&record)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Rendering::None;
        }
        // Unreadable (permissions, a directory at its path): a record is there, so the
        // registry is rendered whatever it says.
        Err(_) => return Rendering::Unknown(record),
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Rendering::Unknown(record);
    };
    let mut named = text
        .lines()
        .filter_map(|line| line.strip_prefix("source "))
        .map(PathBuf::from);
    match (named.next(), named.next()) {
        (Some(source), None) if source.is_absolute() && source.is_file() => Rendering::From(source),
        _ => Rendering::Unknown(record),
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]

    use std::collections::BTreeMap;
    use std::path::Path;

    use super::{Outcome, decide, outcome_for, snippet};
    use crate::config::{Registry, RepoEntry};
    use crate::ids::RepoName;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt as _;

    #[test]
    fn a_replaced_file_is_a_new_file_and_a_reader_of_the_old_one_keeps_it_whole() {
        // A rename, not a write in place: a reader that opened the file before the write
        // still reads all of the old text, and the path names the new text.
        use std::io::Read as _;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("repos.toml");
        std::fs::write(&file, "# old\n").unwrap();
        let mut reader = std::fs::File::open(&file).unwrap();
        let directory = super::lock_directory(&file).unwrap();
        super::replace(&file, "# new\n", &directory).unwrap();
        let mut old = String::new();
        reader.read_to_string(&mut old).unwrap();
        assert_eq!(old, "# old\n");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "# new\n");
    }

    fn remotes(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn registry_with(name: &str, upstream: &str) -> Registry {
        Registry {
            repos: BTreeMap::from([(
                name.to_owned(),
                RepoEntry::new(upstream, "https://forge.invalid/ours/tool"),
            )]),
            ..Registry::default()
        }
    }

    fn snippet_warnings(outcome: Outcome) -> Vec<String> {
        let Outcome::Unregistered { warnings, .. } = outcome else {
            panic!("expected a snippet, was {outcome:?}")
        };
        warnings
    }

    #[test]
    fn only_remotes_named_for_a_role_are_adopted() {
        // Given: a repo with an extra remote that is nobody's role
        let found = remotes(&[
            ("origin", "o"),
            ("upstream", "u"),
            ("someone-elses-fork", "x"),
        ]);
        // When: register decides
        let outcome = decide(Path::new("/tmp/a-repo"), &found, &Registry::default());
        // Then: the stray remote is ignored rather than guessed at
        let Outcome::Unregistered {
            name,
            entry,
            warnings,
            ..
        } = outcome
        else {
            panic!("expected a snippet")
        };
        assert_eq!(name, "a-repo");
        assert_eq!(entry.upstream, "u");
        assert_eq!(entry.origin, "o");
        assert_eq!(entry.release, None);
        assert!(warnings.is_empty(), "was: {warnings:?}");
    }

    #[test]
    fn a_split_release_remote_is_adopted_when_present() {
        let found = remotes(&[("origin", "o"), ("upstream", "u"), ("release", "r")]);
        let Outcome::Unregistered {
            entry, warnings, ..
        } = decide(Path::new("/tmp/a"), &found, &Registry::default())
        else {
            panic!("expected a snippet")
        };
        assert_eq!(entry.release.as_deref(), Some("r"));
        assert!(warnings.is_empty(), "was: {warnings:?}");
    }

    #[test]
    fn a_checkout_whose_upstream_is_an_entry_is_already_registered_whatever_the_spelling() {
        let registry = registry_with("tool", "https://forge.invalid/maintainer/tool");
        let found = remotes(&[
            ("origin", "https://forge.invalid/someone/tool.git"),
            ("upstream", "git@forge.invalid:maintainer/tool.git"),
        ]);
        assert_eq!(
            decide(Path::new("/tmp/elsewhere"), &found, &registry),
            Outcome::AlreadyRegistered {
                name: RepoName::new("tool")
            }
        );
    }

    #[test]
    fn an_untracked_second_fork_of_upstream_is_flagged_as_a_possible_miswiring() {
        // Given: origin pointing at an org copy while a personal fork of the same
        // repository sits as an ad hoc remote — the exact wiring that produced
        // months of misleading unpushed findings on six real forks
        let found = remotes(&[
            ("origin", "https://forge.invalid/org-copy/tool.git"),
            ("upstream", "https://forge.invalid/maintainer/tool.git"),
            ("mine", "https://forge.invalid/someone/tool.git"),
        ]);
        let warnings = snippet_warnings(decide(
            Path::new("/tmp/tool/default"),
            &found,
            &Registry::default(),
        ));
        assert_eq!(warnings.len(), 1, "was: {warnings:?}");
        assert!(warnings[0].contains("mine"), "was: {warnings:?}");
    }

    #[test]
    fn a_remote_for_a_different_repository_is_not_a_miswiring() {
        let found = remotes(&[
            ("origin", "https://forge.invalid/someone/tool.git"),
            ("upstream", "https://forge.invalid/maintainer/tool.git"),
            ("other", "https://forge.invalid/someone/unrelated.git"),
        ]);
        let warnings = snippet_warnings(decide(Path::new("/tmp/t"), &found, &Registry::default()));
        assert!(warnings.is_empty(), "was: {warnings:?}");
    }

    #[test]
    fn a_case_variant_of_upstream_is_not_a_miswiring() {
        let found = remotes(&[
            ("origin", "https://forge.invalid/ours/work.git"),
            ("upstream", "https://forge.invalid/ACME/work.git"),
            ("acme", "https://forge.invalid/acme/work.git"),
        ]);
        let warnings = snippet_warnings(decide(Path::new("/tmp/t"), &found, &Registry::default()));
        assert!(warnings.is_empty(), "was: {warnings:?}");
    }

    #[test]
    fn a_case_variant_of_upstream_slug_warns_for_a_third_owner() {
        let found = remotes(&[
            ("origin", "https://forge.invalid/ours/work.git"),
            ("upstream", "https://forge.invalid/ACME/work.git"),
            ("third", "https://forge.invalid/someone/WORK.git"),
        ]);
        let warnings = snippet_warnings(decide(Path::new("/tmp/t"), &found, &Registry::default()));
        assert_eq!(warnings.len(), 1, "was: {warnings:?}");
    }

    #[test]
    fn an_owner_matching_origin_or_upstream_is_not_a_miswiring() {
        for (name, url) in [
            ("same-as-origin", "https://forge.invalid/ours/work.git"),
            ("same-as-upstream", "https://forge.invalid/ACME/work.git"),
            ("release", "https://forge.invalid/someone/work.git"),
        ] {
            let found = remotes(&[
                ("origin", "https://forge.invalid/ours/work.git"),
                ("upstream", "https://forge.invalid/ACME/work.git"),
                (name, url),
            ]);
            let warnings =
                snippet_warnings(decide(Path::new("/tmp/t"), &found, &Registry::default()));
            assert!(warnings.is_empty(), "{name}: {warnings:?}");
        }
    }

    #[test]
    fn a_cross_forge_remote_is_not_a_miswiring() {
        let found = remotes(&[
            ("origin", "https://github.example/ours/work.git"),
            ("upstream", "https://github.example/ACME/work.git"),
            ("other-forge", "https://gitlab.example/someone/work.git"),
        ]);
        let warnings = snippet_warnings(decide(Path::new("/tmp/t"), &found, &Registry::default()));
        assert!(warnings.is_empty(), "was: {warnings:?}");
    }

    #[test]
    fn an_unparseable_host_keeps_a_possible_miswiring_warning() {
        let found = remotes(&[
            ("origin", "https:///ours/work.git"),
            ("upstream", "https:///ACME/work.git"),
            ("third", "https://forge.invalid/someone/work.git"),
        ]);
        let warnings = snippet_warnings(decide(Path::new("/tmp/t"), &found, &Registry::default()));
        assert_eq!(warnings.len(), 1, "was: {warnings:?}");
    }

    #[test]
    fn every_refusal_names_the_directory_and_what_is_missing() {
        assert_eq!(
            decide(
                Path::new("/tmp/a-repo"),
                &remotes(&[("origin", "o")]),
                &Registry::default(),
            ),
            Outcome::Refused(
                "/tmp/a-repo has remotes [origin] but no remote named upstream; rename a remote \
                 to its role, or add one"
                    .to_owned()
            )
        );
        let nowhere = tempfile::tempdir().expect("directory");
        assert_eq!(
            outcome_for(nowhere.path(), &Registry::default()).expect("decided"),
            Outcome::Refused(format!("{} is not a repository", nowhere.path().display()))
        );
        let clone = tempfile::tempdir().expect("directory");
        std::fs::create_dir(clone.path().join(".git")).expect(".git");
        assert_eq!(
            outcome_for(clone.path(), &Registry::default()).expect("decided"),
            Outcome::Refused(format!(
                "{} is a git clone, not a jj checkout; fork commands need jj",
                clone.path().canonicalize().expect("canonical").display()
            ))
        );
    }

    #[test]
    fn the_snippet_is_valid_toml_that_round_trips_into_a_registry_entry() {
        // The snippet is what the command writes into the registry; one that
        // does not parse back into the same entry would register another fork.
        let entry = RepoEntry {
            base: Some("integration".to_owned()),
            release: Some("https://forge.invalid/someone/tool-releases.git".to_owned()),
            release_branch: Some("release".to_owned()),
            test_count_command: Some("cargo test -- --list | wc -l".to_owned()),
            consumers: vec!["acme/consumer".to_owned()],
            workspaces: Some(std::path::PathBuf::from("~/.worktrees/tool")),
            ..RepoEntry::new(
                "https://forge.invalid/maintainer/tool.git",
                "https://forge.invalid/someone/tool.git",
            )
        };
        let text = snippet("tool", &entry).expect("snippet serializes");
        assert!(text.starts_with("[repos.tool]"), "was: {text}");
        let parsed: Registry = toml::from_str(&text).expect("snippet parses");
        assert_eq!(parsed.repos["tool"], entry);
    }

    #[cfg(unix)]
    #[test]
    fn the_snippet_returns_an_error_for_a_non_utf8_workspaces_directory() {
        let entry = RepoEntry {
            workspaces: Some(std::path::PathBuf::from(std::ffi::OsString::from_vec(
                vec![0xff],
            ))),
            ..RepoEntry::new(
                "https://forge.invalid/maintainer/tool.git",
                "https://forge.invalid/someone/tool.git",
            )
        };

        assert!(snippet("tool", &entry).is_err());
    }
}
