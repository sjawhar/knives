//! The git objects a ledger repository is made of: blobs hashed from entry
//! files, the tree written over them, the commit on a machine's ref, and the
//! answers `git` gives when asked to read them back.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, Read as _, Write};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use super::run::{converse, output_error, run, run_with_input};
use super::{GitError, Repository};
use crate::ids::CommitId;

/// A name in a tree being written ([`write_tree`]).
#[derive(Debug)]
struct Node {
    mode: Mode,
    /// What the base tree lists for it; `None` for a directory this commit
    /// adds, which [`write_directory`] writes and so gives its id.
    oid: Option<ObjectId>,
}

/// A tree entry's mode, which fixes its object type: one of the five git
/// writes, the only ones `ls-tree` prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// `100644 blob`: a regular, non-executable file, the one an entry is.
    File,
    /// `100755 blob`.
    Executable,
    /// `120000 blob`.
    Symlink,
    /// `040000 tree`.
    Tree,
    /// `160000 commit`: a submodule.
    Submodule,
}

impl Mode {
    /// The mode `mode` and `kind` spell together, as `ls-tree` prints them;
    /// `None` for any other mode, or a type that mode does not have.
    fn parse(mode: &str, kind: &str) -> Option<Self> {
        let parsed = match mode {
            "100644" => Self::File,
            "100755" => Self::Executable,
            "120000" => Self::Symlink,
            "040000" => Self::Tree,
            "160000" => Self::Submodule,
            _ => return None,
        };
        (parsed.spelled().1 == kind).then_some(parsed)
    }

    /// The mode and type as `mktree` reads them.
    pub(super) const fn spelled(self) -> (&'static str, &'static str) {
        match self {
            Self::File => ("100644", "blob"),
            Self::Executable => ("100755", "blob"),
            Self::Symlink => ("120000", "blob"),
            Self::Tree => ("040000", "tree"),
            Self::Submodule => ("160000", "commit"),
        }
    }

    pub(super) const fn is_blob(self) -> bool {
        matches!(self, Self::File | Self::Executable | Self::Symlink)
    }

    /// The mode a tree object stores in octal digits, as git reads it from
    /// one: its low 16 bits, of which any regular file is [`Self::File`],
    /// or [`Self::Executable`] when its owner may execute it, and any mode
    /// of no other kind is a [`Self::Submodule`]; `None` for no digits or
    /// anything but octal digits. So a mode git did not write reads as the
    /// one `ls-tree` prints for it.
    fn read(digits: &[u8]) -> Option<Self> {
        if digits.is_empty() {
            return None;
        }
        let mut mode = 0_u32;
        for &digit in digits {
            if !(b'0'..=b'7').contains(&digit) {
                return None;
            }
            mode = mode.wrapping_shl(3).wrapping_add(u32::from(digit - b'0'));
        }
        Some(match mode & 0o170_000 & 0xffff {
            0o100_000 if mode & 0o100 != 0 => Self::Executable,
            0o100_000 => Self::File,
            0o120_000 => Self::Symlink,
            0o040_000 => Self::Tree,
            _ => Self::Submodule,
        })
    }
}

/// A git object id in full, SHA-1 or SHA-256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ObjectId(pub(super) String);

impl ObjectId {
    /// `text` when it is a full object id: 40 or 64 hex digits.
    pub(super) fn parse(text: &str) -> Option<Self> {
        (matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| Self(text.to_owned()))
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }
}

/// One item of a tree listed recursively ([`trees_items`]), or one record
/// of `ls-tree` parsed ([`tree_item`]): a path from the root, its mode and
/// its object.
#[derive(Debug)]
pub(super) struct TreeItem {
    pub(super) path: PathBuf,
    pub(super) mode: Mode,
    pub(super) oid: ObjectId,
}

/// Every directory of a tree being written, by path from the root (`""`
/// is the root), with the nodes it holds by name.
type Directories = BTreeMap<PathBuf, BTreeMap<OsString, Node>>;

/// The blob id of each file at `paths` (relative to the root), in the same
/// order, written into the object store when `write` is set.
///
/// `--no-filters`, so a blob is the file's exact bytes whatever
/// `.gitattributes` says, and a peer materialises it byte for byte; a file
/// compared against a peer's blob is hashed the same way, so the same bytes
/// give the same id. Each path is handed to git under the root, so it reads
/// the same file whatever directory git runs in.
pub(super) fn hash_objects<'a>(
    repository: &Repository,
    paths: impl IntoIterator<Item = &'a Path>,
    write: bool,
) -> Result<Vec<ObjectId>, GitError> {
    let mut input = Vec::new();
    let mut count = 0;
    for path in paths {
        push_quoted(&mut input, &repository.work_tree.join(path));
        input.push(b'\n');
        count += 1;
    }
    let mut command = repository.git();
    command.arg("hash-object");
    if write {
        command.arg("-w");
    }
    command.args(["--no-filters", "--stdin-paths"]);
    let answer = run_with_input(&mut command, &input)?;
    let ids = object_ids(&command, &answer)?;
    if ids.len() == count {
        Ok(ids)
    } else {
        Err(output_error(&command, "one blob id per path"))
    }
}

/// `path` C-quoted, the form `--stdin-paths` reads back exactly: otherwise a
/// name holding a newline would end its line early, and one opening with `"`
/// would be unquoted as if it were quoted.
pub(super) fn push_quoted(out: &mut Vec<u8>, path: &Path) {
    out.push(b'"');
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b'"' | b'\\' => out.extend_from_slice(&[b'\\', byte]),
            0..0x20 | 0x7f => out.extend_from_slice(&[
                b'\\',
                b'0' + (byte >> 6),
                b'0' + ((byte >> 3) & 7),
                b'0' + (byte & 7),
            ]),
            _ => out.push(byte),
        }
    }
    out.push(b'"');
}

/// The id of the tree that is `base` plus a blob at each `added` path.
///
/// Only the directories that gain a blob, and their ancestors, are written
/// afresh; every other subtree keeps the id `base` lists, so a commit costs one
/// `mktree` per directory it touches rather than one per directory the ledger
/// has.
pub(super) fn write_tree(
    repository: &Repository,
    base: Vec<TreeItem>,
    added: impl Iterator<Item = (PathBuf, ObjectId)>,
) -> Result<ObjectId, GitError> {
    let mut directories = Directories::new();
    for item in base {
        if let Some((parent, name)) = split(&item.path) {
            directories.entry(parent).or_default().insert(
                name,
                Node {
                    mode: item.mode,
                    oid: Some(item.oid),
                },
            );
        }
    }
    let mut dirty = BTreeSet::from([PathBuf::new()]);
    for (path, oid) in added {
        let Some((mut directory, name)) = split(&path) else {
            continue;
        };
        let blob = Node {
            mode: Mode::File,
            oid: Some(oid),
        };
        let replaced = directories
            .entry(directory.clone())
            .or_default()
            .insert(name, blob);
        if replaced.is_some_and(|node| node.mode == Mode::Tree) {
            return Err(GitError::Shape { path });
        }
        while let Some((parent, name)) = split(&directory) {
            if !dirty.insert(directory.clone()) {
                break;
            }
            let node = directories
                .entry(parent.clone())
                .or_default()
                .entry(name)
                .or_insert(Node {
                    mode: Mode::Tree,
                    oid: None,
                });
            if node.mode != Mode::Tree {
                return Err(GitError::Shape { path: directory });
            }
            directory = parent;
        }
    }
    write_directory(repository, &directories, &dirty, Path::new(""))
}

/// Write `directory`'s tree, writing each subtree in `dirty` first.
fn write_directory(
    repository: &Repository,
    directories: &Directories,
    dirty: &BTreeSet<PathBuf>,
    directory: &Path,
) -> Result<ObjectId, GitError> {
    let mut input = Vec::new();
    for (name, node) in directories.get(directory).into_iter().flatten() {
        let path = directory.join(name);
        let rewritten;
        let oid = match &node.oid {
            Some(oid) if !dirty.contains(&path) => oid,
            _ => {
                rewritten = write_directory(repository, directories, dirty, &path)?;
                &rewritten
            }
        };
        let (mode, kind) = node.mode.spelled();
        for field in [mode, " ", kind, " ", oid.as_str(), "\t"] {
            input.extend_from_slice(field.as_bytes());
        }
        input.extend_from_slice(name.as_bytes());
        input.push(0);
    }
    let mut command = repository.git();
    command.args(["mktree", "-z"]);
    let answer = run_with_input(&mut command, &input)?;
    single_id(&command, &answer)
}

/// `path`'s directory and final name; nothing for the root.
fn split(path: &Path) -> Option<(PathBuf, OsString)> {
    Some((
        path.parent()?.to_path_buf(),
        path.file_name()?.to_os_string(),
    ))
}

/// Commit `tree` as `machine`, a child of `parent` when there is one.
///
/// The machine is author and committer, with an empty email, so a ledger
/// commit neither depends on nor carries the git identity of whoever set up
/// the box: a machine with no `user.name` still commits. It is never signed,
/// so a `commit.gpgSign` meant for the box's own commits cannot stall a sweep
/// on a passphrase or a signing agent.
pub(super) fn commit_tree(
    repository: &Repository,
    machine: &str,
    tree: &ObjectId,
    parent: Option<&CommitId>,
) -> Result<CommitId, GitError> {
    let mut command = repository.git();
    command.args([
        "commit-tree",
        "--no-gpg-sign",
        "-m",
        &format!("{machine}: new ledger entries"),
    ]);
    if let Some(parent) = parent {
        command.args(["-p", parent.as_str()]);
    }
    command.arg(tree.as_str());
    for (variable, value) in [
        ("GIT_AUTHOR_NAME", machine),
        ("GIT_AUTHOR_EMAIL", ""),
        ("GIT_COMMITTER_NAME", machine),
        ("GIT_COMMITTER_EMAIL", ""),
    ] {
        command.env(variable, value);
    }
    let answer = run(&mut command)?;
    single_id(&command, &answer).map(|id| CommitId::new(id.0))
}

/// Every ref `for-each-ref` matches against `patterns`, by full name, with the
/// commit it holds.
///
/// A pattern matches whole components, so `refs/knives/a` never matches
/// `refs/knives/ab`; unlike `rev-parse`, a missing `refs/knives/a` never
/// resolves to a branch that happens to be spelled `refs/knives/a`.
pub(super) fn references(
    repository: &Repository,
    patterns: &[&str],
) -> Result<Vec<(String, CommitId)>, GitError> {
    let mut command = repository.git();
    command
        .args(["for-each-ref", "--format=%(objectname) %(refname)"])
        .args(patterns);
    let answer = run(&mut command)?;
    std::str::from_utf8(&answer)
        .ok()
        .and_then(|text| {
            text.lines()
                .map(|line| {
                    let (id, name) = line.split_once(' ')?;
                    let id = ObjectId::parse(id)?;
                    Some((name.to_owned(), CommitId::new(id.0)))
                })
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| output_error(&command, "an object id and a ref name per line"))
}

/// Every blob and subtree under each of `commits`, by path from its root,
/// one list per commit in the order given, read through one
/// `git cat-file --batch` ([`trees_each`]).
#[cfg(test)]
pub(super) fn trees_items<'c>(
    repository: &Repository,
    commits: impl IntoIterator<Item = &'c CommitId>,
) -> Result<Vec<Vec<TreeItem>>, GitError> {
    let mut listed = Vec::new();
    trees_each(repository, commits, |items| listed.push(items))?;
    Ok(listed)
}

/// Every blob and subtree under each of `commits`, by path from its root,
/// given to `each` one list per commit in the order given, read through one
/// `git cat-file --batch`. Each list reaches `each` before the next commit
/// is read, so a caller that folds them holds one list at a time, not every
/// machine's at once.
///
/// One git command whatever the number of commits: a sweep reads every
/// machine's tree while it holds the ledger's transport lock, and a command
/// for each machine made that hold grow with every machine that ever wrote
/// to the ledger. Each tree is listed as `ls-tree -r -t` run at the root
/// lists it, wherever this process runs: its entries in the order the tree
/// stores them, a subtree before what it holds, each path its directories'
/// names and its own joined by `/`, and each mode as git reads one
/// ([`Mode::read`]). A commit that is not a full object id, a missing
/// commit or subtree, a tree git cannot read, and a tree nested deeper than
/// [`DEEPEST`] fail the whole read, the error naming the object asked and
/// what git answered. git replaces no object here, and from git 2.45, which
/// reads `GIT_NO_LAZY_FETCH`, fetches none it lacks: what the store holds is
/// what is listed. Unlike `ls-tree`, the walk does not read
/// `core.maxTreeDepth`: [`DEEPEST`] is its bound.
pub(super) fn trees_each<'c>(
    repository: &Repository,
    commits: impl IntoIterator<Item = &'c CommitId>,
    mut each: impl FnMut(Vec<TreeItem>),
) -> Result<(), GitError> {
    let commits: Vec<&CommitId> = commits.into_iter().collect();
    if commits.is_empty() {
        return Ok(());
    }
    let mut command = repository.git();
    command
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["cat-file", "--batch"]);
    // Each name is one line of the request: an id that is not one could
    // spell two requests, or none.
    if commits
        .iter()
        .any(|commit| ObjectId::parse(commit.as_str()).is_none())
    {
        return Err(output_error(&command, "a full object id for each commit"));
    }
    converse(
        &mut command,
        "a tree under each commit, each entry `<mode> <name>\\0<id>`",
        |requests, answers| {
            for commit in &commits {
                each(listed(requests, answers, commit)?);
            }
            Ok(())
        },
    )
}

/// Every item under `commit`'s tree, each tree asked of a running
/// `cat-file --batch` ([`trees_items`]); `None` where an answer is not a
/// tree git could have written.
fn listed(
    requests: &mut dyn Write,
    answers: &mut dyn BufRead,
    commit: &CommitId,
) -> Result<Vec<TreeItem>, String> {
    let mut items = Vec::new();
    let (tree, root) = asked_tree(requests, answers, &format!("{}^{{tree}}", commit.as_str()))?;
    // A shorter id names an object all the same, an abbreviation git
    // resolves: only one as long as its tree's is a full id of this store.
    if tree.as_str().len() != commit.as_str().len() {
        return Err(format!(
            "{}: not a full object id in this repository's object format",
            commit.as_str()
        ));
    }
    // Each tree being listed, the innermost last: its path, and its entries
    // not listed yet.
    let mut open = vec![(Vec::new(), root.into_iter())];
    while let Some((directory, entries)) = open.last_mut() {
        let Some(entry) = entries.next() else {
            open.pop();
            continue;
        };
        let mut path = directory.clone();
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(&entry.name);
        if entry.mode == Mode::Tree {
            if open.len() >= DEEPEST {
                return Err(format!(
                    "{}: a tree nested deeper than {DEEPEST} trees",
                    commit.as_str()
                ));
            }
            let (_, held) = asked_tree(requests, answers, entry.oid.as_str())?;
            open.push((path.clone(), held.into_iter()));
        }
        items.push(TreeItem {
            path: PathBuf::from(OsString::from_vec(path)),
            mode: entry.mode,
            oid: entry.oid,
        });
    }
    Ok(items)
}

/// [`asked_tree`] of `answer`, a `cat-file --batch` reply, for `name`.
#[cfg(test)]
pub(super) fn asked_tree_for_test(answer: &[u8], name: &str) -> Result<usize, String> {
    let mut requests = Vec::new();
    asked_tree(&mut requests, &mut std::io::Cursor::new(answer), name)
        .map(|(_, entries)| entries.len())
}

/// The most trees one listing nests, its root included. A ledger's tree is
/// three deep (`<owner>/<repository>/<entry>`); the bound ends a listing
/// that would otherwise never end.
const DEEPEST: usize = 4096;

/// One entry of a tree object, as git stores it.
struct Entry {
    name: Vec<u8>,
    mode: Mode,
    oid: ObjectId,
}

/// The entries of the tree `name` (an object name `cat-file` reads) names,
/// asked of a running `cat-file --batch`, with the tree's id. The error
/// names `name` and what git answered where its answer is not a tree, or
/// not one git could have written.
fn asked_tree(
    requests: &mut dyn Write,
    answers: &mut dyn BufRead,
    name: &str,
) -> Result<(ObjectId, Vec<Entry>), String> {
    let unread = |what: &str| format!("{name}: {what}");
    requests
        .write_all(format!("{name}\n").as_bytes())
        .map_err(|error| unread(&format!("could not ask: {error}")))?;
    let mut header = Vec::new();
    answers
        .read_until(b'\n', &mut header)
        .map_err(|error| unread(&format!("could not read the answer: {error}")))?;
    let said = String::from_utf8_lossy(&header).trim_end().to_owned();
    let not_a_tree = || unread(&format!("git answered `{said}`, not a tree"));
    let header = std::str::from_utf8(header.strip_suffix(b"\n").ok_or_else(not_a_tree)?)
        .map_err(|_| not_a_tree())?;
    let mut fields = header.split(' ');
    let (Some(id), Some("tree"), Some(size), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(not_a_tree());
    };
    let id = ObjectId::parse(id).ok_or_else(not_a_tree)?;
    let size: u64 = size.parse().map_err(|_| not_a_tree())?;
    // Read as it arrives, never allocated from the header first: a header
    // that claims more than git sends ends this read, not this process.
    let mut body = Vec::new();
    (&mut *answers)
        .take(size)
        .read_to_end(&mut body)
        .map_err(|error| unread(&format!("could not read the tree: {error}")))?;
    let mut newline = [0];
    if u64::try_from(body.len()).ok() != Some(size)
        || answers.read_exact(&mut newline).is_err()
        || newline != *b"\n"
    {
        return Err(unread(&format!(
            "the tree git began, `{said}`, ended short"
        )));
    }
    let entries = tree_entries(&body, id.as_str().len() / 2).ok_or_else(|| {
        unread(&format!(
            "tree {} is not one git could have written",
            id.as_str()
        ))
    })?;
    Ok((id, entries))
}

/// The entries of a tree object's `body`, each `<mode> <name>\0<id>` with
/// an id of `id_bytes` raw bytes: `None` for a mode that is not octal
/// digits, an empty name, or an entry cut short, the entries git refuses
/// to read.
fn tree_entries(mut body: &[u8], id_bytes: usize) -> Option<Vec<Entry>> {
    let mut entries = Vec::new();
    while !body.is_empty() {
        let space = body.iter().position(|&byte| byte == b' ')?;
        let (mode, rest) = body.split_at_checked(space)?;
        let rest = rest.get(1..)?;
        let nul = rest.iter().position(|&byte| byte == 0)?;
        let (name, rest) = rest.split_at_checked(nul)?;
        let (id, rest) = rest.get(1..)?.split_at_checked(id_bytes)?;
        if name.is_empty() {
            return None;
        }
        entries.push(Entry {
            name: name.to_vec(),
            mode: Mode::read(mode)?,
            oid: ObjectId(hex(id)),
        });
        body = rest;
    }
    Some(entries)
}

/// `bytes` in lowercase hexadecimal, two digits a byte, as git spells an
/// object id.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// One `ls-tree -z` record, `<mode> <type> <id>\t<path>`, parsed: `None`
/// for a mode git does not write, a type that mode does not have, or an id
/// that is not one.
pub(super) fn tree_item(record: &[u8]) -> Option<TreeItem> {
    let tab = record.iter().position(|&byte| byte == b'\t')?;
    let (header, path) = record.split_at_checked(tab)?;
    let path = path.get(1..).filter(|path| !path.is_empty())?;
    let mut fields = std::str::from_utf8(header).ok()?.split(' ');
    let mode = Mode::parse(fields.next()?, fields.next()?)?;
    let oid = ObjectId::parse(fields.next()?)?;
    if fields.next().is_some() {
        return None;
    }
    Some(TreeItem {
        path: PathBuf::from(OsStr::from_bytes(path)),
        mode,
        oid,
    })
}

/// Whether `path` has the one shape a ledger entry reader accepts:
/// `<owner>/<repository>/<file>`, the owner and the repository each a
/// directory a fork can be kept under ([`crate::ledger::is_ledger_component`]).
fn entry_path(path: &Path) -> bool {
    let mut components = path.components();
    let directory = |component: Option<Component<'_>>| match component {
        Some(Component::Normal(name)) => name
            .to_str()
            .is_some_and(crate::ledger::is_ledger_component),
        _ => false,
    };
    directory(components.next())
        && directory(components.next())
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
}

/// Refuse a tree item that is not an entry file as [`commit_pending`]
/// writes one: a `100644` blob at `<owner>/<repository>/<file>`, its
/// directories ones a fork can be kept under and its file named as
/// [`crate::ledger::is_entry_file_name`] says. A name no knives writes,
/// one holding a terminal control sequence among them, never reaches this
/// machine's ledger.
pub(super) fn check_entry(commit: &CommitId, item: &TreeItem) -> Result<(), GitError> {
    let detail = if item.mode != Mode::File {
        Some("not a regular, non-executable file")
    } else if !entry_path(&item.path) {
        Some("not exactly <owner>/<repository>/<file>.md")
    } else if !item
        .path
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(crate::ledger::is_entry_file_name)
    {
        Some("not named as knives names an entry, YYYYMMDDTHHMMSS.nnnnnnnnnZ-xxxx.md")
    } else {
        None
    };
    detail.map_or(Ok(()), |detail| {
        Err(GitError::NotAnEntry {
            commit: commit.clone(),
            path: item.path.clone(),
            detail,
        })
    })
}

/// The bodies of a `cat-file --batch` answer, in order; nothing when an
/// object is missing or is not a blob, or the answer is cut short.
pub(super) fn batch_blobs(mut rest: &[u8]) -> Option<Vec<&[u8]>> {
    let mut blobs = Vec::new();
    while !rest.is_empty() {
        let newline = rest.iter().position(|&byte| byte == b'\n')?;
        let (header, body) = rest.split_at_checked(newline)?;
        let mut fields = std::str::from_utf8(header).ok()?.split(' ');
        let (_, kind, size) = (fields.next()?, fields.next()?, fields.next()?);
        if kind != "blob" || fields.next().is_some() {
            return None;
        }
        let (blob, after) = body.get(1..)?.split_at_checked(size.parse().ok()?)?;
        rest = after.strip_prefix(b"\n")?;
        blobs.push(blob);
    }
    Some(blobs)
}

/// Object ids, one per line.
fn object_ids(command: &Command, answer: &[u8]) -> Result<Vec<ObjectId>, GitError> {
    std::str::from_utf8(answer)
        .ok()
        .and_then(|text| {
            text.lines()
                .map(ObjectId::parse)
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| output_error(command, "one object id per line"))
}

/// The one object id `command` printed.
fn single_id(command: &Command, answer: &[u8]) -> Result<ObjectId, GitError> {
    let mut ids = object_ids(command, answer)?;
    match (ids.pop(), ids.is_empty()) {
        (Some(id), true) => Ok(id),
        _ => Err(output_error(command, "exactly one object id")),
    }
}
