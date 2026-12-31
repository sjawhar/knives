//! Ledger entries between machines, through git, without git's index or a
//! checkout.
//!
//! The ledger root, one `<owner>/<name>` directory per fork, is the working
//! tree of one or more git repositories that git never stages into, checks
//! out, or rewrites. Each [`Repository`] carries the forks it names and no
//! others: an entry is about one fork, and the fork decides which remote may
//! see it. Each machine commits the entries it wrote to its own ref,
//! `refs/knives/<machine>`; a fetch copies every machine's ref to
//! `refs/knives-remotes/<remote>/<machine>`; materialising writes the entries
//! the directory lacks.
//!
//! Only plumbing runs here. A repository has one `.git/index` and one lock on
//! it, so staging entries with `git add` makes concurrent writers contend for
//! that lock and fail on it, when the ledger is one file per entry precisely so
//! that no two writers share anything. `hash-object`, `mktree`, `commit-tree`
//! and `update-ref` write objects and one ref, never an index, and so never
//! consult an exclude file either: which entries a repository carries is its
//! fork list and nothing else. A machine moves only its own ref, and only
//! forward, so its push is a fast-forward nothing else contends for, and
//! nothing is ever rebased.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::ids::{CommitId, UpstreamName};
use crate::ref_lock;

mod claims;
mod run;
mod tree;

#[cfg(test)]
pub(crate) use claims::stored_entry;
pub use claims::{
    ClaimError, ClaimPush, ClaimPushed, ClaimRecord, ClaimRef, ClaimSeen, HeldClaim, Refusal,
    push_claim, read_claim, restore_machine_ref, write_claim,
};

pub(crate) use run::run;
use run::{invocation, output_error, publication_transcript, run_with_input, succeeded, transport};
use tree::{
    Mode, ObjectId, TreeItem, batch_blobs, check_entry, commit_tree, hash_objects, references,
    trees_each, write_tree,
};

/// Each machine's own ref: `refs/knives/<machine>`.
const OWN: &str = "refs/knives/";
/// Where a fetch leaves every machine's ref: `refs/knives-remotes/<remote>/<machine>`.
const FETCHED: &str = "refs/knives-remotes/";
/// The longest, in bytes, a ref this machine pushes to a ledger's remote may
/// be, all of it: its own ref and each claim ref. GitHub, where a ledger's
/// repository is kept, refuses every longer ref ("refs longer than 255 bytes
/// are not allowed"), so a push of one would fail on every try. A ref's last
/// component, a strict part of it, is then shorter than the 255 bytes a file
/// name may hold, as its loose ref's file must be.
const MAX_REF: usize = 255;

/// One machine's ref as a fetch found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineRef {
    pub machine: String,
    pub commit: CommitId,
}

/// What [`materialise`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Materialised {
    /// Entries written into the root.
    pub written: usize,
    /// Entries the refs carry that the root lacks, in a fork this repository
    /// does not carry, by that fork's `<owner>/<name>` directory: what other
    /// machines sent that nothing here reads.
    pub skipped: BTreeMap<String, usize>,
    /// Entries the refs carry that the root lacks, in a fork this repository
    /// carries, that do not parse as an entry, and so were not written.
    pub unreadable: Vec<Unreadable>,
    /// Paths in a fork this repository carries whose contents the refs, or
    /// the refs and the file already here, do not agree on, and so where
    /// nothing was written.
    pub conflicts: Vec<Conflict>,
}

impl Materialised {
    /// Each entry the refs carry in a fork this repository carries that
    /// this pull did not write, with its path under the root, as a problem
    /// to report: one that does not parse, and one whose contents disagree.
    pub fn unwritten(&self) -> impl Iterator<Item = (&Path, String)> {
        self.unreadable
            .iter()
            .map(|unreadable| (unreadable.path.as_path(), unreadable.to_string()))
            .chain(
                self.conflicts
                    .iter()
                    .map(|conflict| (conflict.path.as_path(), conflict.to_string())),
            )
    }
}

/// A path [`materialise`] wrote nothing at because what is there does not
/// agree: two machines' refs carry different blobs at it, or a ref carries a
/// blob the file already here does not hash to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// Where under the ledger root it is.
    pub path: PathBuf,
    /// Every machine whose ref carries the path, whatever it holds there.
    pub machines: Vec<String>,
    /// Whether this machine has a file at the path, which is left as it is.
    pub present: bool,
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut sources: Vec<String> = Vec::new();
        if self.present {
            sources.push("the file here".to_owned());
        }
        sources.extend(
            self.machines
                .iter()
                .map(|machine| format!("{OWN}{machine}")),
        );
        let sources = match sources.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => sources.concat(),
        };
        write!(
            f,
            "{} differs between {sources}, so a pull writes nothing there{}; every pull \
             checks it again",
            crate::ledger::inline_human_text(&self.path.display().to_string()),
            if self.present {
                " and leaves the file here as it is"
            } else {
                ""
            }
        )
    }
}

/// A peer's entry [`materialise`] did not write because it does not parse
/// ([`crate::ledger::parse_bytes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    /// The machine whose ref carries it.
    pub machine: String,
    /// Where under the ledger root it would go.
    pub path: PathBuf,
    /// Why it does not parse.
    pub detail: String,
}

/// Named with its detail escaped ([`crate::ledger::inline_human_text`]): the
/// detail is what the parser said, which quotes the peer's own bytes, and
/// every report that pulls carries it, whoever renders it.
impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "machine {}'s ref carries {}, which this knives cannot read: {}. It is not written \
             here, since every read of that fork would fail on it; every pull checks it again",
            self.machine,
            crate::ledger::inline_human_text(&self.path.display().to_string()),
            crate::ledger::inline_human_text(&self.detail)
        )
    }
}

/// One git repository over the ledger root, and the forks it carries.
///
/// Its git directory is named outright rather than discovered from the
/// working tree, so a second repository over the same root (a git directory
/// elsewhere whose working tree is that root) is reached exactly as the first
/// is. Entries are committed from, and materialised into, only the
/// directories of the forks it names; a repository naming no fork carries
/// nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    git_dir: PathBuf,
    work_tree: PathBuf,
    forks: BTreeSet<UpstreamName>,
}

impl Repository {
    /// The repository at `git_dir` over the ledger root `work_tree`, carrying
    /// `forks`. A fork name that is not exactly two directory names in the
    /// root, `<owner>/<name>`, is refused: it would reach entries outside
    /// that fork's directory, or inside another fork's.
    ///
    /// Nothing is written: a ledger root that does not exist yet is one
    /// with no entries, and a pull creates each directory it writes into.
    pub fn new(
        git_dir: &Path,
        work_tree: &Path,
        forks: impl IntoIterator<Item = UpstreamName>,
    ) -> Result<Self, GitError> {
        let absolute = |path: &Path| {
            std::path::absolute(path).map_err(|source| GitError::Read {
                path: path.to_owned(),
                source,
            })
        };
        let forks = forks
            .into_iter()
            .map(fork_directory)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            git_dir: absolute(git_dir)?,
            work_tree: absolute(work_tree)?,
            forks,
        })
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub fn work_tree(&self) -> &Path {
        &self.work_tree
    }

    pub const fn forks(&self) -> &BTreeSet<UpstreamName> {
        &self.forks
    }

    /// Whether the entry at `path`, relative to the root and already checked
    /// by [`check_entry`], lies below the `<owner>/<name>` directory of a fork
    /// this repository carries. `strip_prefix` matches whole components, so
    /// `acme/tool` never matches `acme/toolkit/…`.
    fn carries_entry(&self, path: &Path) -> bool {
        self.forks.iter().any(|fork| {
            path.strip_prefix(fork.as_str())
                .is_ok_and(|rest| rest.components().next().is_some())
        })
    }

    /// `path`, made absolute, relative to the ledger root; `None` for a
    /// path outside the root, or one that cannot be made absolute.
    pub fn relative(&self, path: &Path) -> Option<PathBuf> {
        std::path::absolute(path)
            .ok()?
            .strip_prefix(&self.work_tree)
            .ok()
            .map(Path::to_path_buf)
    }

    /// `git` on this repository.
    ///
    /// `--git-dir` and `--work-tree` leave nothing to discovery, and
    /// [`crate::bind::git_command`] scrubs an inherited `GIT_DIR` and its
    /// companions. The configuration the environment carries as
    /// `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>` and `GIT_CONFIG_VALUE_<n>` is
    /// kept: it is how a session routes git to the identity it acts as (an
    /// `include.path` of credential and URL rules), and without it a fetch or
    /// push falls back to whatever credential the user's own configuration
    /// names, acting on the forge as that user. No terminal prompt: a ledger
    /// command has nobody to answer one, whether it is a write sending its
    /// entries as it exits or a pull a report is waiting on, and a credential
    /// prompt would hold the ledger's lock until someone noticed.
    fn git(&self) -> Command {
        let mut command = crate::bind::git_command();
        with_session_config(&mut command);
        command
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.work_tree)
            .env("GIT_TERMINAL_PROMPT", "0");
        command
    }

    fn git_ref_writer(&self) -> Command {
        let mut command = self.git();
        ref_lock::git_messages_in_english(&mut command);
        command
    }

    fn diagnose_ref_write(&self, mut error: GitError) -> GitError {
        if let GitError::Failed { stderr, .. } = &mut error {
            ref_lock::append_from_stderr(stderr, || ref_lock::common_dir(&mut self.git()));
        }
        error
    }

    fn fetch_refs(&self, args: &[&str], refspecs: &[&str]) -> Result<Vec<u8>, GitError> {
        let mut command = self.git_ref_writer();
        let trace = ref_lock::FetchTrace::new();
        if let Some(trace) = &trace {
            trace.capture(&mut command);
        }
        transport(command.args(args).args(refspecs)).map_err(|mut error| {
            if let GitError::Failed { stderr, .. } = &mut error
                && let Some(lock) = trace.as_ref().and_then(|trace| {
                    trace.obstruction(|| ref_lock::common_dir(&mut self.git()), refspecs)
                })
            {
                ref_lock::append_advice(stderr, &lock);
            }
            error
        })
    }
}

/// Restore only the numbered git configuration that the session supplied.
/// Both ledger transport and release publication must use that identity.
fn with_session_config(command: &mut Command) {
    for (name, value) in std::env::vars_os() {
        if carries_session_config(name.as_encoded_bytes()) {
            command.env(name, value);
        }
    }
}

/// Whether the environment variable `name` is part of the configuration a
/// session hands git as `GIT_CONFIG_COUNT` and its numbered pairs.
fn carries_session_config(name: &[u8]) -> bool {
    let numbered = |prefix: &[u8]| {
        name.strip_prefix(prefix)
            .is_some_and(|index| !index.is_empty() && index.iter().all(u8::is_ascii_digit))
    };
    name == b"GIT_CONFIG_COUNT" || numbered(b"GIT_CONFIG_KEY_") || numbered(b"GIT_CONFIG_VALUE_")
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error(
        "refusing {role} name {name:?}: it must be one git ref name component, with no `/` and no leading `-`"
    )]
    Name { role: &'static str, name: String },
    #[error(
        "refusing machine name {name:?}: its ref, refs/knives/<machine>, would be {bytes} bytes, \
         more than the {} a ref may be on the ledger's remote",
        MAX_REF
    )]
    MachineRefTooLong { name: String, bytes: usize },
    #[error(
        "refusing fork name {name:?}: it must be two directory names in the ledger root, \
         <owner>/<name>, neither of them .git"
    )]
    Fork { name: String },
    #[error("running {invocation}: {source}")]
    Run {
        invocation: String,
        source: std::io::Error,
    },
    #[error(
        "{invocation} was ended after {}s: the Git operation did not finish",
        deadline.as_secs()
    )]
    Deadline {
        invocation: String,
        deadline: Duration,
    },
    #[error("{invocation} failed: {stderr}")]
    Failed { invocation: String, stderr: String },
    #[error(
        "git rejected this machine's ref {machine} on {remote} as non-fast-forward: {} \
         ({invocation} failed: {stderr})",
        machine_collision_remedy(git_dir)
    )]
    MachineNameCollision {
        machine: String,
        remote: String,
        git_dir: PathBuf,
        invocation: String,
        stderr: String,
    },
    #[error("{invocation} did not answer with {expected}")]
    Output {
        invocation: String,
        expected: &'static str,
    },
    /// A git conversation ([`run::converse`]) answered a request with what
    /// it could not read: the request and the answer, in `detail`.
    #[error("{invocation} did not answer with {expected}: {detail}")]
    Answer {
        invocation: String,
        expected: &'static str,
        detail: String,
    },
    #[error("reading {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("writing {path}: {source}")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("commit {commit} carries {path:?}, which is not a ledger entry: {detail}")]
    NotAnEntry {
        commit: CommitId,
        path: PathBuf,
        detail: &'static str,
    },
    #[error("{path:?} is a file on disk and a directory in this machine's ref, or the reverse")]
    Shape { path: PathBuf },
    #[error(
        "refusing to write as {machine}: {remote} has its ref but this checkout never committed as it, so {}",
        machine_collision_remedy(git_dir)
    )]
    NotOwn {
        machine: String,
        remote: String,
        git_dir: PathBuf,
    },
}

/// What to do when this machine's ref through `git_dir` is refused as
/// another writer's: by git ([`GitError::MachineNameCollision`]), or by
/// knives before any push ([`GitError::NotOwn`]). Either way the remote
/// holds a history this checkout did not commit, so another machine may be
/// committing under the same name.
pub(crate) fn machine_collision_remedy(git_dir: &Path) -> String {
    format!(
        "another machine may be committing under the same name; give each machine a unique \
         knives.machine with `git --git-dir={} config knives.machine <unique-name>`",
        git_dir.display()
    )
}

/// Commit what `pending` found as `machine` to `refs/knives/<machine>`, as
/// a child of the commit that ref holds now.
///
/// That is every entry in the forks `repository` carries that neither this
/// machine's ref nor a fetched copy of a ref on the ledger's remote carries
/// yet, less any the caller [`Pending::forget`]s in between.
///
/// An entry is a regular file named as one
/// ([`crate::ledger::is_entry_file_name`]) directly inside a carried fork's
/// `<owner>/<repository>/` directory, the files
/// [`crate::ledger::Ledger::read`] reads. No other fork's directory is
/// read, however the root is shared.
/// "Carried" counts `refs/knives/<machine>` and every ref under
/// `refs/knives-remotes/`, so an entry materialised from a peer is not
/// committed again as this machine's own. No other ref under `refs/knives/`
/// counts: it is this checkout's history under a name it no longer commits
/// as, which nothing pushes any more, so an entry only it carries is
/// committed under the current name ([`pending`]). `Ok(None)` when nothing is
/// new, and the ref is then untouched.
///
/// The ref moves by compare-and-swap against the value [`pending`] read, so
/// a second writer for the same machine racing this one fails loudly rather
/// than lose the other's commit.
pub fn commit_pending(
    repository: &Repository,
    machine: &str,
    pending: Pending,
) -> Result<Option<CommitId>, GitError> {
    let Pending {
        reference,
        previous,
        base,
        added,
    } = pending;
    if added.is_empty() {
        return Ok(None);
    }
    let blobs = hash_objects(repository, added.iter().map(PathBuf::as_path), true)?;
    let tree = write_tree(repository, base, added.into_iter().zip(blobs))?;
    let commit = commit_tree(repository, machine, &tree, previous.as_ref())?;
    run(repository.git_ref_writer().args([
        "update-ref",
        &reference,
        commit.as_str(),
        previous.as_ref().map_or("", CommitId::as_str),
    ]))
    .map_err(|error| repository.diagnose_ref_write(error))?;
    Ok(Some(commit))
}

/// Whether [`commit_pending`] would commit anything now. It only reads, so
/// it can run while another process holds the ledger's lock and commits.
pub fn has_new_entries(repository: &Repository, machine: &str) -> Result<bool, GitError> {
    Ok(!pending(repository, machine)?.added.is_empty())
}

/// What a commit as one machine would start from and add.
#[derive(Debug)]
pub struct Pending {
    reference: String,
    previous: Option<CommitId>,
    base: Vec<TreeItem>,
    added: BTreeSet<PathBuf>,
}

impl Pending {
    /// Every entry, relative to the root, that neither this machine's ref
    /// nor a fetched copy carries yet ([`pending`]): what this machine wrote
    /// that it has not committed under its name and the ledger's remote was
    /// not seen holding.
    pub const fn added(&self) -> &BTreeSet<PathBuf> {
        &self.added
    }

    /// What this machine's ref holds before the commit, the commit's
    /// parent: `None` when this checkout never committed as the machine.
    pub const fn previous(&self) -> Option<&CommitId> {
        self.previous.as_ref()
    }

    /// Leave out an entry that is no longer on disk.
    pub fn forget(&mut self, path: &Path) {
        let _ = self.added.remove(path);
    }
}

/// What a commit as `machine` would start from and add ([`commit_pending`]).
///
/// A remote that has `machine`'s ref when this checkout has none means the
/// name is another machine's, or this checkout was recreated; either way a
/// commit here would start a second history that the push then rejects, so
/// the call refuses with [`GitError::NotOwn`] instead, as [`push`] does.
///
/// An entry counts as carried, and is not added, when this machine's own
/// ref carries it, or when a copy of some machine's ref that a [`fetch`] or
/// this machine's [`push`] left under `refs/knives-remotes/<remote>/` does:
/// what the ledger's remote was last seen holding. So an entry materialised
/// from a peer is never committed again as this machine's own. No other ref
/// under `refs/knives/` counts. Only this machine writes there ([`push`]),
/// so another name's ref here is this machine's own history under a name it
/// no longer commits as: `knives.machine` changed, as the refusal of a push
/// whose name another machine also commits under says to change it. Nothing
/// pushes that ref any more, so an entry in it that no fetched copy carries
/// has not reached the ledger, and is committed again under the current name.
pub fn pending(repository: &Repository, machine: &str) -> Result<Pending, GitError> {
    let reference = own_ref(machine)?;
    let refs = references(repository, &[&reference, FETCHED])?;
    let previous = refs
        .iter()
        .find(|(name, _)| *name == reference)
        .map(|(_, commit)| commit.clone());
    if previous.is_none()
        && let Some(remote) = refs.iter().find_map(|(name, _)| {
            let (remote, fetched) = name.strip_prefix(FETCHED)?.split_once('/')?;
            (fetched == machine).then(|| remote.to_owned())
        })
    {
        return Err(GitError::NotOwn {
            machine: machine.to_owned(),
            remote,
            git_dir: repository.git_dir().to_owned(),
        });
    }
    // This machine's own tree is listed once, first, whichever ref names
    // its commit: in steady state the fetched copy of its ref does too.
    let others = refs
        .iter()
        .filter(|(name, commit)| *name != reference && previous.as_ref() != Some(commit))
        .map(|(_, commit)| commit);
    let mut base = Vec::new();
    let mut own = previous.is_some();
    let mut carried: BTreeSet<PathBuf> = BTreeSet::new();
    trees_each(repository, previous.iter().chain(others), |items| {
        carried.extend(
            items
                .iter()
                .filter(|item| item.mode.is_blob())
                .map(|item| item.path.clone()),
        );
        if std::mem::take(&mut own) {
            base = items;
        }
    })?;
    let mut added = local_entries(repository)?;
    added.retain(|path| !carried.contains(path));
    Ok(Pending {
        reference,
        previous,
        base,
        added,
    })
}

/// Fetch every machine's ref from `remote` into `refs/knives-remotes/<remote>/`
/// and report each by machine name.
///
/// `remote` is a configured remote's name, because it names the namespace the
/// copies live in. The refspec is not forced: a machine only ever moves its own
/// ref forward, so a copy that would move backward means some writer rewrote
/// history, and the fetch fails rather than follow it. git still takes every
/// other machine's ref, so after a failed fetch [`fetched`] holds each copy
/// it could update, and the refused one as an earlier fetch left it. Not
/// `--quiet`: what git prints on its way to failing is the one place it names
/// the ref it refused. `--prune` drops the copy of a ref the remote no longer
/// has, so the report is the remote's refs now.
///
/// Ref-lock failures are not retried here. Every production caller holds the
/// git directory's `knives-transport.lock`, so another knives ledger fetch
/// cannot race this one. A retry would also hold that lock for another
/// 60-second transport deadline, which every command waiting on it waits out.
pub fn fetch(repository: &Repository, remote: &str) -> Result<Vec<MachineRef>, GitError> {
    let remote = ref_component("remote", remote)?;
    repository.fetch_refs(
        &[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--prune",
            remote,
        ],
        &[&format!("{OWN}*:{FETCHED}{remote}/*")],
    )?;
    fetched(repository, remote)
}

/// Every machine's ref as this repository's copy from `remote` holds it now,
/// by machine name: what the last [`fetch`] took, or this machine's own
/// [`push`] sent.
pub fn fetched(repository: &Repository, remote: &str) -> Result<Vec<MachineRef>, GitError> {
    let remote = ref_component("remote", remote)?;
    let namespace = format!("{FETCHED}{remote}/");
    Ok(references(repository, &[&namespace])?
        .into_iter()
        .filter_map(|(name, commit)| {
            Some(MachineRef {
                machine: name.strip_prefix(&namespace)?.to_owned(),
                commit,
            })
        })
        .collect())
}

/// Push `refs/knives/<machine>` to `remote` when it is new there; whether it was.
///
/// The ref goes to the same name on `remote`, and nothing else, when it
/// holds a commit `remote` was not last seen holding, by a [`fetch`] or by
/// this machine's own push.
///
/// This is the one place a ref leaves the machine, so it is where "a machine
/// writes only its own ref" holds. The refspec is spelled from the machine name
/// alone and never forced, and a name that could spell any other ref (a glob,
/// a second refspec, a nested path) is refused before git runs. Only
/// [`commit_pending`], or a join taking up this machine's own ref from the
/// remote ([`take_up_own_ref`]), writes under `refs/knives/`, so
/// `refs/knives/<machine>` exists here only if this checkout committed as that
/// machine, or took up what an earlier checkout of it committed. A machine
/// `remote` has but this checkout has no ref of is a peer, and pushing it is
/// refused; a machine neither side has has nothing to send, and neither does
/// one `remote` was last seen holding at this commit, which is what a sweep
/// with nothing new to commit finds. git rejecting the push means some other
/// writer moved this machine's ref on `remote`.
///
/// Once `remote` has taken the commit, it is recorded as `remote`'s copy,
/// where [`fetch`] leaves copies, so the next call knows it was sent without
/// asking the remote again.
pub fn push(repository: &Repository, remote: &str, machine: &str) -> Result<bool, GitError> {
    let reference = own_ref(machine)?;
    let remote = ref_component("remote", remote)?;
    let fetched = format!("{FETCHED}{remote}/{machine}");
    let found = references(repository, &[&reference, &fetched])?;
    let at = |wanted: &str| {
        found
            .iter()
            .find(|(name, _)| name == wanted)
            .map(|(_, commit)| commit)
    };
    let Some(commit) = at(&reference) else {
        return if at(&fetched).is_some() {
            Err(GitError::NotOwn {
                machine: machine.to_owned(),
                remote: remote.to_owned(),
                git_dir: repository.git_dir().to_owned(),
            })
        } else {
            Ok(false)
        };
    };
    if at(&fetched) == Some(commit) {
        return Ok(false);
    }
    match transport(repository.git().args([
        "push",
        "--quiet",
        "--no-follow-tags",
        remote,
        &format!("{reference}:{reference}"),
    ])) {
        Ok(_) => {}
        Err(GitError::Failed { invocation, stderr })
            if push_was_rejected_as_non_fast_forward(&stderr) =>
        {
            return Err(GitError::MachineNameCollision {
                machine: machine.to_owned(),
                remote: remote.to_owned(),
                git_dir: repository.git_dir().to_owned(),
                invocation,
                stderr,
            });
        }
        Err(error) => return Err(error),
    }
    record_sent(repository, remote, machine, commit)?;
    Ok(true)
}

/// Record `commit` as `remote`'s copy of `machine`'s ref, where [`fetch`]
/// leaves copies: what a push `remote` took leaves, so the next call knows
/// it was sent without asking the remote again.
fn record_sent(
    repository: &Repository,
    remote: &str,
    machine: &str,
    commit: &CommitId,
) -> Result<(), GitError> {
    run(repository.git_ref_writer().args([
        "update-ref",
        &format!("{FETCHED}{remote}/{machine}"),
        commit.as_str(),
    ]))
    .map_err(|error| repository.diagnose_ref_write(error))?;
    Ok(())
}

/// Push `reference` of the checkout at `directory` to the same name on
/// `remote`, never forced: how a recording command publishes each release
/// write it records ([`crate::ledger_retention::Publication::push`]).
/// `Ok` once `remote` holds the ref at the commit it names here, also where
/// it held it already, as git answers `Everything up-to-date`; otherwise
/// what git said, in its own words, or that the push was ended.
///
/// The push runs as a ledger push runs, with no terminal prompt, and with
/// the configuration a session hands git ([`carries_session_config`]), so it
/// acts on the forge as the session does, but bounded in time by a deadline
/// of its own ([`publication_transcript`]): it carries every commit of the
/// write that `remote` lacks, and the user's pre-push hooks run inside it.
/// It runs in the checkout (`git -C`), with none of the variables that
/// would point git at another repository ([`crate::bind::git`]). The push
/// carries the commit's ancestors that `remote` lacks, so the write's
/// parents reach it with the write.
pub(crate) fn push_ref(directory: &Path, remote: &str, reference: &str) -> Result<(), String> {
    let mut command = crate::bind::git(directory);
    with_session_config(&mut command);
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["push", "--no-follow-tags", remote])
        .arg(format!("{reference}:{reference}"));
    let transcript = publication_transcript(&mut command).map_err(|error| error.to_string())?;
    match transcript.status {
        Some(status) if status.success() => Ok(()),
        Some(status) => {
            let said = transcript.said();
            Err(if said.is_empty() {
                format!("git exited with {status} and said nothing")
            } else {
                said
            })
        }
        None => Err(transcript.account(&command)),
    }
}

/// The commit `remote` holds `reference` at now, read as [`push_ref`] runs
/// git (`git -C <directory> ls-remote -- <remote> <reference>`), or `None`
/// where it holds no such ref; otherwise what git said, in its own words, or
/// that the read was ended. `ls-remote` also lists each ref whose name
/// merely ends in `reference`, so only the line that names exactly
/// `reference` counts.
pub(crate) fn remote_ref(
    directory: &Path,
    remote: &str,
    reference: &str,
) -> Result<Option<String>, String> {
    let mut command = crate::bind::git(directory);
    with_session_config(&mut command);
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["ls-remote", "--", remote, reference]);
    let transcript = publication_transcript(&mut command).map_err(|error| error.to_string())?;
    match transcript.status {
        Some(status) if status.success() => Ok(String::from_utf8_lossy(&transcript.stdout)
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find(|(_, name)| *name == reference)
            .map(|(commit, _)| commit.to_owned())),
        Some(_) => Err(transcript.said()),
        None => Err(transcript.account(&command)),
    }
}

/// Where git fetches `remote` of the checkout at `directory` from, and every
/// URL it pushes `remote` to, each as git expands it with `insteadOf` and
/// `pushInsteadOf`: `git remote get-url <remote>`, the URL a fetch reads,
/// and `git remote get-url --push --all <remote>`, the URLs [`push_ref`]
/// writes to.
///
/// git runs as [`push_ref`] runs it, in the checkout with the configuration
/// a session hands git ([`with_session_config`]) and no terminal prompt, so
/// the URL rules that expand the push expand these too. What git said
/// where it cannot read them, as in a checkout with no remote of that name.
pub(crate) fn remote_urls(directory: &Path, remote: &str) -> Result<RemoteUrls, GitError> {
    let read = |options: &[&str]| -> Result<String, GitError> {
        let mut command = crate::bind::git(directory);
        with_session_config(&mut command);
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["remote", "get-url"])
            .args(options)
            .arg(remote);
        let stdout = run(&mut command)?;
        let said = String::from_utf8_lossy(&stdout).trim().to_owned();
        if said.is_empty() {
            return Err(output_error(&command, "a URL"));
        }
        Ok(said)
    };
    let fetch = read(&[])?;
    let pushes = read(&["--push", "--all"])?;
    Ok(RemoteUrls {
        fetch,
        push: pushes.lines().map(str::to_owned).collect(),
    })
}

/// Where git fetches a remote from and pushes it to ([`remote_urls`]).
#[derive(Debug)]
pub(crate) struct RemoteUrls {
    /// The URL a fetch of the remote reads: its first `url`.
    pub(crate) fetch: String,
    /// Every URL a push to the remote writes, as
    /// `git remote get-url --push --all` prints them. At least one.
    pub(crate) push: Vec<String>,
}

/// Take up `machine`'s ref from `remote` into `repository`, a git directory
/// that has committed nothing yet, when `remote` has it.
///
/// A machine whose git directory is made again, its disk lost or its config
/// home deleted, comes back under the same name, and `remote` still holds
/// the history it committed there. With no `refs/knives/<machine>` here,
/// [`pending`] and [`push`] would refuse that name as another machine's, and
/// nothing it wrote could be sent. So the ref is fetched, unforced, both to
/// `refs/knives/<machine>` and to `remote`'s copy of it, where [`fetch`]
/// leaves copies: the next commit is a child of that history, as the git
/// directory that wrote it would have made, and the copy says `remote`
/// already holds it. A git directory that has committed nothing loses nothing
/// by it.
///
/// `remote` is asked first for exactly that ref ([`remote_has_machine_ref`]),
/// and one that has none leaves `repository` as it is. A remote that cannot
/// be asked, or a fetch that fails, is an error, so a caller making the git
/// directory can make nothing rather than one that refuses its own ref later.
pub fn take_up_own_ref(
    repository: &Repository,
    remote: &str,
    machine: &str,
) -> Result<(), GitError> {
    let Some((reference, remote)) = held_machine_ref(repository, remote, machine)? else {
        return Ok(());
    };
    repository.fetch_refs(
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            remote,
        ],
        &[
            &format!("{reference}:{reference}"),
            &format!("{reference}:{FETCHED}{remote}/{machine}"),
        ],
    )?;
    Ok(())
}

/// Whether `remote` holds `machine`'s ref, `refs/knives/<machine>`, asked for
/// exactly that ref and nothing fetched.
///
/// What a git directory being made asks before it commits as `machine`: a
/// name the remote holds already committed there, from this machine's own
/// earlier git directory ([`take_up_own_ref`]) or from another's.
pub fn remote_has_machine_ref(
    repository: &Repository,
    remote: &str,
    machine: &str,
) -> Result<bool, GitError> {
    Ok(held_machine_ref(repository, remote, machine)?.is_some())
}

/// `machine`'s ref, `refs/knives/<machine>`, and `remote`, each as git
/// takes it, where `remote` holds that ref; `None` where it does not.
fn held_machine_ref<'r>(
    repository: &Repository,
    remote: &'r str,
    machine: &str,
) -> Result<Option<(String, &'r str)>, GitError> {
    let reference = own_ref(machine)?;
    let remote = ref_component("remote", remote)?;
    let held =
        claims::remote_refs(repository, remote, &[reference.as_str()])?.contains_key(&reference);
    Ok(held.then_some((reference, remote)))
}

/// Whether `git push` rejected its only ref because the remote had already
/// moved it since this machine last fetched, or another push created it first.
///
/// git words a lost create race differently by version: 2.43 marks the ref
/// `(failed to update ref)` under the remote's `cannot lock ref '<ref>':
/// reference already exists`, and newer versions mark it `(reference already
/// exists)` itself. Any other `[remote rejected]` reason, such as a declining
/// hook or a stale lock file, is a plain failure.
fn push_was_rejected_as_non_fast_forward(stderr: &str) -> bool {
    let lost_create_race = (stderr.contains("reference already exists")
        && (stderr.contains("failed to update ref") || stderr.contains("cannot lock ref")))
        || (stderr.contains("[remote rejected]") && stderr.contains("(reference already exists)"));
    stderr.contains("non-fast-forward") || stderr.contains("(fetch first)") || lost_create_race
}

/// Every entry in the forks `repository` carries that `remote` lacks.
///
/// That is every entry written here that no copy of `remote`'s refs carries,
/// committed or not. The copies are what the last [`fetch`] or this machine's
/// own [`push`] saw, so the answer is as current as the last pull.
pub fn unsent(repository: &Repository, remote: &str) -> Result<BTreeSet<PathBuf>, GitError> {
    let remote = ref_component("remote", remote)?;
    let namespace = format!("{FETCHED}{remote}/");
    let refs = references(repository, &[&namespace])?;
    let mut sent: BTreeSet<PathBuf> = BTreeSet::new();
    trees_each(repository, refs.iter().map(|(_, commit)| commit), |items| {
        sent.extend(
            items
                .into_iter()
                .filter(|item| item.mode.is_blob())
                .map(|item| item.path),
        );
    })?;
    let mut local = local_entries(repository)?;
    local.retain(|path| !sent.contains(path));
    Ok(local)
}

/// The git directory `git_dir` is, as an absolute path, with a gitfile followed.
///
/// A ledger root's `.git` is a file naming the real directory when the root
/// is a linked worktree or was made with `git init --separate-git-dir`. git
/// reads through a gitfile wherever `--git-dir` names one; a file of knives'
/// own belongs in the directory it names.
pub fn absolute_git_dir(git_dir: &Path) -> Result<PathBuf, GitError> {
    use std::os::unix::ffi::OsStringExt as _;
    let mut command = crate::bind::git_command();
    command
        .arg("--git-dir")
        .arg(git_dir)
        .args(["rev-parse", "--absolute-git-dir"]);
    let mut answer = run(&mut command)?;
    if answer.last() == Some(&b'\n') {
        answer.pop();
    }
    if answer.is_empty() {
        return Err(output_error(&command, "a git directory"));
    }
    Ok(PathBuf::from(OsString::from_vec(answer)))
}

/// Every key of the repository at `git_dir`'s own config that `pattern`, a
/// `git config --get-regexp` pattern, matches.
///
/// Lowercased as git prints it (a remote's name excepted), with its value, in
/// file order: a key set twice appears twice. A key with no value at all
/// reads as empty. Values are as written: a `url.<base>.insteadOf` rewrites
/// where git fetches, never what a remote's `url` says it is.
pub fn local_config(git_dir: &Path, pattern: &str) -> Result<Vec<(String, String)>, GitError> {
    let mut command = crate::bind::git_command();
    command.arg("--git-dir").arg(git_dir).args([
        "config",
        "--local",
        "-z",
        "--get-regexp",
        pattern,
    ]);
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|source| GitError::Run {
            invocation: invocation(&command),
            source,
        })?;
    // `--get-regexp` exits 1, printing nothing, when no key matches.
    if output.status.code() == Some(1) && output.stdout.is_empty() {
        return Ok(Vec::new());
    }
    let answer = succeeded(&command, output)?;
    answer
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let text = std::str::from_utf8(record)
                .map_err(|_| output_error(&command, "UTF-8 `<key>\\n<value>` records"))?;
            let (key, value) = text.split_once('\n').unwrap_or((text, ""));
            Ok((key.to_owned(), value.to_owned()))
        })
        .collect()
}

/// Each blob the machines' trees carry, by path: where a fork directory of
/// this ledger root carries the path, each machine's blob at it; where none
/// does, the path alone. Each machine's list is folded in as it arrives
/// ([`trees_each`]); the first entry that fails its check fails the whole
/// read once git has answered.
fn carried_by<'r>(
    repository: &Repository,
    refs: &'r [MachineRef],
) -> Result<(Carriers<'r>, BTreeSet<PathBuf>), GitError> {
    let mut carried: BTreeMap<PathBuf, Vec<(ObjectId, &str)>> = BTreeMap::new();
    let mut uncarried = BTreeSet::new();
    let mut failed = None;
    let mut listing_of = refs.iter();
    trees_each(
        repository,
        refs.iter().map(|machine_ref| &machine_ref.commit),
        |items| {
            let Some(machine_ref) = listing_of.next() else {
                return;
            };
            if failed.is_some() {
                return;
            }
            for item in items {
                if item.mode == Mode::Tree {
                    continue;
                }
                if let Err(error) = check_entry(&machine_ref.commit, &item) {
                    failed = Some(error);
                    return;
                }
                if repository.carries_entry(&item.path) {
                    carried
                        .entry(item.path)
                        .or_default()
                        .push((item.oid, machine_ref.machine.as_str()));
                } else {
                    uncarried.insert(item.path);
                }
            }
        },
    )?;
    if let Some(error) = failed {
        return Err(error);
    }
    Ok((carried, uncarried))
}

/// The machines whose trees carry a path, each with its blob there.
type Carriers<'r> = BTreeMap<PathBuf, Vec<(ObjectId, &'r str)>>;

/// Write every entry `refs` carry, in a fork `repository` carries, that the
/// ledger root lacks, that every ref carrying it agrees on, and that parses.
///
/// Each entry is written whole to a temporary name and renamed into place,
/// never over a file already there; see [`write_entry`]. A tree item that is
/// not an entry file, or whose path would leave the root or enter a `.git`,
/// fails the whole call before anything is written, whichever fork it names:
/// `mktree` accepts names like `..` and `.git`, so a peer's ref must be
/// checked before it reaches the filesystem. An entry in a fork this
/// repository does not carry is left out, and counted in
/// [`Materialised::skipped`]: it came through a remote that fork does not
/// belong to here, and written into the shared root it would be committed
/// again by the repository that does carry the fork. That is what two
/// machines whose registries send one fork to different repositories do,
/// and the count is how this machine says so.
///
/// Each entry is parsed as a local read parses it
/// ([`crate::ledger::parse_bytes`]) before it is written, and one that does
/// not parse is left out and named in [`Materialised::unreadable`]: written,
/// it would fail every read of its fork here, and a committed entry is never
/// rewritten, so deleting it would only have the next pull write it back.
/// Left out, it is checked again at every pull, so a knives that can read it
/// writes it then.
///
/// Two refs carrying different blobs at one path, or a ref whose blob at a
/// path differs from what is already there, write nothing at that path, and
/// it is named with every machine whose ref carries it in
/// [`Materialised::conflicts`]: otherwise whichever blob came first would
/// win by the order the refs are listed in, and a file already there is
/// never replaced. A regular file there is compared by the blob id git gives
/// its exact bytes; anything else there differs from every blob. Two refs
/// carrying one blob at a path carry one entry.
pub fn materialise(repository: &Repository, refs: &[MachineRef]) -> Result<Materialised, GitError> {
    let (carried, uncarried) = carried_by(repository, refs)?;
    let mut done = Materialised::default();
    for path in uncarried {
        if occupant(repository, &path)? != Occupant::Nothing {
            continue;
        }
        // Rebuilt from its components, so a peer's tree that spells a `.`
        // inside the path counts it under the fork directory it names.
        let fork: PathBuf = path.parent().into_iter().flatten().collect();
        *done.skipped.entry(fork.display().to_string()).or_default() += 1;
    }
    let mut missing: BTreeMap<PathBuf, (ObjectId, &str)> = BTreeMap::new();
    let mut here: Vec<(PathBuf, ObjectId, Vec<String>)> = Vec::new();
    for (path, carriers) in carried {
        let Some((oid, machine)) = carriers.first() else {
            continue;
        };
        let agreed = carriers.iter().all(|(other, _)| other == oid);
        match (agreed, occupant(repository, &path)?) {
            (true, Occupant::Nothing) => {
                missing.insert(path, (oid.clone(), *machine));
            }
            (true, Occupant::File) => here.push((path, oid.clone(), machines(&carriers))),
            (_, occupant) => done.conflicts.push(Conflict {
                path,
                machines: machines(&carriers),
                present: occupant != Occupant::Nothing,
            }),
        }
    }
    if !here.is_empty() {
        let ids = hash_objects(
            repository,
            here.iter().map(|(path, _, _)| path.as_path()),
            false,
        )?;
        for ((path, oid, machines), id) in here.into_iter().zip(ids) {
            if id != oid {
                done.conflicts.push(Conflict {
                    path,
                    machines,
                    present: true,
                });
            }
        }
    }
    if missing.is_empty() {
        return Ok(done);
    }
    let mut input = Vec::new();
    for (oid, _) in missing.values() {
        input.extend_from_slice(oid.as_str().as_bytes());
        input.push(b'\n');
    }
    let mut command = repository.git();
    command.args(["cat-file", "--batch"]);
    let answer = run_with_input(&mut command, &input)?;
    let blobs = batch_blobs(&answer)
        .filter(|blobs| blobs.len() == missing.len())
        .ok_or_else(|| output_error(&command, "each requested blob, in order"))?;
    for ((relative, (_, machine)), content) in missing.iter().zip(blobs) {
        let path = repository.work_tree.join(relative);
        if let Err(error) = crate::ledger::parse_bytes(&path, content) {
            done.unreadable.push(Unreadable {
                machine: (*machine).to_owned(),
                path: relative.clone(),
                detail: error.to_string(),
            });
            continue;
        }
        if write_entry(&path, content)? {
            done.written += 1;
        }
    }
    Ok(done)
}

/// The machines whose refs carry a path, in the order the refs are listed.
fn machines(carriers: &[(ObjectId, &str)]) -> Vec<String> {
    carriers
        .iter()
        .map(|(_, machine)| (*machine).to_owned())
        .collect()
}

/// What is at an entry's path in the ledger root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Occupant {
    Nothing,
    /// A regular file, which may hold the very entry a ref carries.
    File,
    /// A directory, a symlink or anything else: never an entry.
    Other,
}

/// What is at `relative` under `repository`'s root, a symlink not followed.
fn occupant(repository: &Repository, relative: &Path) -> Result<Occupant, GitError> {
    let path = repository.work_tree.join(relative);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => Ok(Occupant::File),
        Ok(_) => Ok(Occupant::Other),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Occupant::Nothing),
        Err(source) => Err(GitError::Read { path, source }),
    }
}

/// `refs/knives/<machine>`, for a machine name [`machine_component`] takes.
fn own_ref(machine: &str) -> Result<String, GitError> {
    Ok(format!("{OWN}{}", machine_component(machine)?))
}

/// `machine` when it spells exactly one component of this machine's ref,
/// `refs/knives/<machine>`, and that ref is no more than [`MAX_REF`] bytes:
/// a longer one could never be pushed.
pub(crate) fn machine_component(machine: &str) -> Result<&str, GitError> {
    let machine = ref_component("machine", machine)?;
    let bytes = OWN.len() + machine.len();
    if bytes > MAX_REF {
        return Err(GitError::MachineRefTooLong {
            name: machine.to_owned(),
            bytes,
        });
    }
    Ok(machine)
}

/// `name` when it can stand as exactly one component of a ref name.
///
/// A machine's ref and a remote's fetched namespace are spelled from these, so
/// a name that is not one component addresses some other ref: `*` or a `:` in
/// a refspec reaches a peer's ref, and a `/` nests under one. A leading `-` is
/// refused so a remote cannot read as an option to `git`. A `.lock` suffix is
/// refused in any case, because a loose ref on a case-insensitive filesystem
/// would collide with git's lock file for it.
pub(crate) fn ref_component<'a>(role: &'static str, name: &'a str) -> Result<&'a str, GitError> {
    let malformed = name.is_empty()
        || name == "@"
        || name.starts_with(['.', '-'])
        || name.ends_with('.')
        || Path::new(name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("lock"))
        || name.contains("..")
        || name.contains("@{")
        || name
            .chars()
            .any(|character| character.is_ascii_control() || " ~^:?*[\\/".contains(character));
    if malformed {
        Err(GitError::Name {
            role,
            name: name.to_owned(),
        })
    } else {
        Ok(name)
    }
}

/// `fork` when it names exactly two directories in the ledger root,
/// `<owner>/<name>` as [`crate::config::RepoEntry::upstream_name`] spells a
/// fork's repository ([`crate::ledger::is_fork_directory`]), neither of them
/// `.`, `..` or a `.git`.
///
/// A fork whose upstream is a filesystem path is kept under its one-component
/// registry key, and names no repository a destination could share, so a
/// name of one component is refused here as surely as one of three.
fn fork_directory(fork: UpstreamName) -> Result<UpstreamName, GitError> {
    if crate::ledger::is_fork_directory(fork.as_str()) {
        Ok(fork)
    } else {
        Err(GitError::Fork {
            name: fork.to_string(),
        })
    }
}

/// Every regular file named as an entry
/// ([`crate::ledger::is_entry_file_name`]) directly inside each fork
/// `repository` carries, relative to the root: what
/// [`crate::ledger::Ledger::read`] reads, and nothing it reports as
/// misnamed. A fork with no directory yet has no entries.
fn local_entries(repository: &Repository) -> Result<BTreeSet<PathBuf>, GitError> {
    let mut found = BTreeSet::new();
    for fork in repository.forks() {
        let relative = Path::new(fork.as_str());
        let directory = repository.work_tree.join(relative);
        let unreadable = |source| GitError::Read {
            path: directory.clone(),
            source,
        };
        let listing = match std::fs::read_dir(&directory) {
            Ok(listing) => listing,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => return Err(unreadable(source)),
        };
        for dirent in listing {
            let dirent = dirent.map_err(unreadable)?;
            let name = dirent.file_name();
            if name.to_str().is_some_and(crate::ledger::is_entry_file_name)
                && dirent.file_type().map_err(unreadable)?.is_file()
            {
                found.insert(relative.join(name));
            }
        }
    }
    Ok(found)
}

/// Make `content` visible at `path` whole or not at all, never replacing a
/// file already there; whether this call wrote it.
///
/// The bytes go to a temporary file in the same directory, and only
/// `persist_noclobber` makes the entry's name appear, as
/// [`crate::ledger::Ledger::append`] does: a reader can run at any moment and
/// treats a file it cannot parse as a broken ledger, so a half-written entry
/// would fail an unrelated command. An entry is written once and never
/// rewritten, so a file that appeared at the name in the meantime is that same
/// entry, and is left alone.
fn write_entry(path: &Path, content: &[u8]) -> Result<bool, GitError> {
    let directory = path.parent().unwrap_or(path);
    let unwritable = |path: &Path| {
        let path = path.to_owned();
        move |source| GitError::Write { path, source }
    };
    std::fs::create_dir_all(directory).map_err(unwritable(directory))?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(directory).map_err(unwritable(directory))?;
    temporary.write_all(content).map_err(unwritable(path))?;
    match temporary.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(unwritable(path)(error.error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tree::{push_quoted, tree_item, trees_items};

    #[test]
    fn a_ref_component_is_one_plain_name() {
        for name in ["alpha", "box-1", "dev.box", "under_score", "A1"] {
            assert_eq!(ref_component("machine", name).unwrap(), name);
        }
    }

    #[test]
    fn a_name_that_could_spell_another_ref_or_an_option_is_refused() {
        for name in [
            "", "@", "*", "a*", "a:b", "a/b", "../a", "a..b", ".a", "a.", "a.lock", "a@{1}", "a b",
            "a~1", "a^", "a?", "a[b", "a\\b", "a\nb", "-f", "--mirror",
        ] {
            assert!(
                matches!(ref_component("machine", name), Err(GitError::Name { .. })),
                "{name:?} was accepted"
            );
        }
    }

    #[test]
    fn a_machine_whose_ref_passes_255_bytes_is_refused() {
        // Given: `refs/knives/` is 12 bytes, so 243 are left for the name.
        let longest = "a".repeat(243);

        // Then: a machine whose ref is 255 bytes has it.
        let reference = own_ref(&longest).unwrap();
        assert_eq!(reference, format!("refs/knives/{longest}"));
        assert_eq!(reference.len(), 255);
        // And: one byte more is refused, naming the 256 its ref would be.
        assert!(matches!(
            own_ref(&"a".repeat(244)),
            Err(GitError::MachineRefTooLong { bytes: 256, .. })
        ));
    }

    #[test]
    fn a_fork_is_exactly_an_owner_and_a_name() {
        for name in ["acme/tool", "acme-labs/tool_kit", "a.b/c-d"] {
            assert_eq!(
                fork_directory(UpstreamName::new(name)).unwrap().as_str(),
                name
            );
        }
        for name in [
            "",
            "tool",
            "acme/",
            "/tool",
            "acme/tool/x",
            "../tool",
            "acme/..",
            "./tool",
            ".git/tool",
            "acme/.GIT",
            "acme\\tool/x",
            "acme/to\\ol",
            "ac\u{1b}me/tool",
        ] {
            assert!(
                matches!(
                    fork_directory(UpstreamName::new(name)),
                    Err(GitError::Fork { .. })
                ),
                "{name:?} was accepted"
            );
        }
    }

    #[test]
    fn an_unwritten_peer_entry_is_named_with_no_control_character() {
        // An unreadable entry's detail is what the parser said, which
        // quotes the peer's own bytes; every report that pulls carries it.
        let path = PathBuf::from("acme/a-repo/20261011T120000.000000000Z-0000.md");
        let detail = crate::ledger::parse_bytes(&path, b"+++\nts = \"\x1b]0;pwned\x07\"\n+++\nx\n")
            .unwrap_err()
            .to_string();
        assert!(
            detail.contains('\u{1b}'),
            "the parser no longer quotes: {detail:?}"
        );
        let lines = [
            Unreadable {
                machine: "mallory".to_owned(),
                path,
                detail,
            }
            .to_string(),
            Conflict {
                path: PathBuf::from("acme/a-repo/x-\u{1b}[2J.md"),
                machines: vec!["mallory".to_owned()],
                present: true,
            }
            .to_string(),
        ];
        for line in lines {
            assert!(!line.chars().any(|c| c.is_ascii_control()), "{line:?}");
        }
    }

    #[test]
    fn a_path_is_quoted_the_way_stdin_paths_unquotes_it() {
        let mut out = Vec::new();
        push_quoted(&mut out, Path::new("\"a\\b\nc\x7f/d.md"));
        assert_eq!(out, b"\"\\\"a\\\\b\\012c\\177/d.md\"");
    }

    #[test]
    fn a_batch_answer_splits_into_its_blobs_and_a_missing_object_spoils_it() {
        let id = "0".repeat(40);
        let answer = format!("{id} blob 3\nabc\n{id} blob 0\n\n");
        assert_eq!(
            batch_blobs(answer.as_bytes()).unwrap(),
            [b"abc".as_slice(), b""]
        );
        assert!(batch_blobs(format!("{id} missing\n").as_bytes()).is_none());
        assert!(batch_blobs(format!("{id} blob 9\nabc\n").as_bytes()).is_none());
    }

    #[test]
    fn a_tree_record_parses_only_as_a_mode_git_writes_with_its_own_type() {
        let id = "a".repeat(40);
        let record = |text: String| tree_item(text.as_bytes());
        for (mode, kind, parsed) in [
            ("100644", "blob", Mode::File),
            ("100755", "blob", Mode::Executable),
            ("120000", "blob", Mode::Symlink),
            ("040000", "tree", Mode::Tree),
            ("160000", "commit", Mode::Submodule),
        ] {
            let item = record(format!("{mode} {kind} {id}\tacme/x.md")).unwrap();
            assert_eq!(item.mode, parsed);
            assert_eq!(item.oid.as_str(), id);
            assert_eq!(item.path, Path::new("acme/x.md"));
            assert_eq!(parsed.spelled(), (mode, kind));
        }
        for text in [
            format!("100644 tree {id}\tx"),
            format!("040000 blob {id}\tx"),
            format!("100664 blob {id}\tx"),
            format!("100644 blob {}\tx", "a".repeat(39)),
            format!("100644 blob {id} extra\tx"),
            format!("100644 blob {id}\t"),
            format!("100644 blob {id}"),
        ] {
            assert!(record(text.clone()).is_none(), "{text:?} parsed");
        }
    }

    #[test]
    fn only_the_numbered_config_a_session_hands_git_is_carried() {
        for name in [
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_12",
        ] {
            assert!(carries_session_config(name.as_bytes()), "{name}");
        }
        for name in [
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
            "GIT_CONFIG",
            "GIT_CONFIG_KEY_",
            "GIT_CONFIG_VALUE_x",
            "GIT_DIR",
        ] {
            assert!(!carries_session_config(name.as_bytes()), "{name}");
        }
    }

    #[test]
    fn a_push_racing_another_machine_to_the_ref_is_a_collision_in_every_git_wording() {
        // Each is git's stderr for one push of this machine's only ref, as
        // `transport` hands it over: trimmed, the remote's lines padded.
        let collisions = [
            (
                "git 2.43, a racing create",
                concat!(
                    "remote: error: cannot lock ref 'refs/knives/duplicate': reference already exists        \n",
                    "To /tmp/.tmpXd6kG5/ledger.git\n",
                    " ! [remote rejected] refs/knives/duplicate -> refs/knives/duplicate (failed to update ref)\n",
                    "error: failed to push some refs to '/tmp/.tmpXd6kG5/ledger.git'",
                ),
            ),
            (
                "newer git, a racing create",
                concat!(
                    "remote: error: cannot lock ref 'refs/knives/duplicate': reference already exists        \n",
                    "To /tmp/.tmpXYvBbh/ledger.git\n",
                    " ! [remote rejected] refs/knives/duplicate -> refs/knives/duplicate (reference already exists)\n",
                    "error: failed to push some refs to '/tmp/.tmpXYvBbh/ledger.git'",
                ),
            ),
            (
                "newer git's status line alone, as a remote that relays no error line leaves it",
                concat!(
                    "To /tmp/.tmpXYvBbh/ledger.git\n",
                    " ! [remote rejected] refs/knives/duplicate -> refs/knives/duplicate (reference already exists)\n",
                    "error: failed to push some refs to '/tmp/.tmpXYvBbh/ledger.git'",
                ),
            ),
            (
                "a ref the remote moved before this machine fetched it",
                concat!(
                    "To /tmp/kt-push-forms.DcNKZS/remote.git\n",
                    " ! [rejected]        refs/knives/m -> refs/knives/m (fetch first)\n",
                    "error: failed to push some refs to '/tmp/kt-push-forms.DcNKZS/remote.git'",
                ),
            ),
            (
                "a ref the remote moved after this machine fetched it",
                concat!(
                    "To /tmp/kt-push-forms.DcNKZS/remote.git\n",
                    " ! [rejected]        refs/knives/m -> refs/knives/m (non-fast-forward)\n",
                    "error: failed to push some refs to '/tmp/kt-push-forms.DcNKZS/remote.git'",
                ),
            ),
        ];
        for (case, stderr) in collisions {
            assert!(
                push_was_rejected_as_non_fast_forward(stderr),
                "{case}: {stderr}"
            );
        }

        let failures = [
            (
                "a hook declining the push",
                concat!(
                    "remote: ledger pushes are frozen        \n",
                    "To /tmp/kt-push-forms.DcNKZS/remote.git\n",
                    " ! [remote rejected] refs/knives/m -> refs/knives/m (pre-receive hook declined)\n",
                    "error: failed to push some refs to '/tmp/kt-push-forms.DcNKZS/remote.git'",
                ),
            ),
            (
                "a lock file a crashed process left on the remote",
                concat!(
                    "remote: error: cannot lock ref 'refs/knives/m': Unable to create '/tmp/kt-push-forms.DcNKZS/remote.git/./refs/knives/m.lock': File exists.        \n",
                    "remote: \n",
                    "remote: Another git process seems to be running in this repository, e.g.        \n",
                    "remote: an editor opened by 'git commit'. Please make sure all processes        \n",
                    "remote: are terminated then try again. If it still fails, a git process        \n",
                    "remote: may have crashed in this repository earlier:        \n",
                    "remote: remove the file manually to continue.        \n",
                    "To /tmp/kt-push-forms.DcNKZS/remote.git\n",
                    " ! [remote rejected] refs/knives/m -> refs/knives/m (failed to update ref)\n",
                    "error: failed to push some refs to '/tmp/kt-push-forms.DcNKZS/remote.git'",
                ),
            ),
        ];
        for (case, stderr) in failures {
            assert!(
                !push_was_rejected_as_non_fast_forward(stderr),
                "{case}: {stderr}"
            );
        }
    }

    /// A bare git directory in `dir` over the ledger root beside it,
    /// carrying `example/fork`.
    fn ledger_repository(dir: &Path) -> Repository {
        let git_dir = dir.join("ledger.git");
        let status = crate::bind::git_command()
            .args(["init", "--quiet", "--bare"])
            .arg(&git_dir)
            .status()
            .unwrap();
        assert!(status.success(), "git init --bare {}", git_dir.display());
        Repository::new(
            &git_dir,
            &dir.join("ledger"),
            [UpstreamName::new("example/fork")],
        )
        .unwrap()
    }

    /// The entry `name` written into the fork's directory, as a write on
    /// this machine leaves it; its path relative to the root.
    fn written(repository: &Repository, name: &str) -> PathBuf {
        let relative = Path::new("example/fork").join(name);
        let path = repository.work_tree().join(&relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("+++\n+++\n{name}\n")).unwrap();
        relative
    }

    /// What is pending committed as `machine`, which must commit something.
    fn committed(repository: &Repository, machine: &str) -> CommitId {
        let pending = pending(repository, machine).unwrap();
        commit_pending(repository, machine, pending)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn an_entry_only_a_former_name_of_this_machine_carries_is_added_under_its_new_name() {
        let _lock = crate::config::test_support::environment_lock();
        let dir = tempfile::tempdir().unwrap();
        let repository = ledger_repository(dir.path());
        // Given: two entries this machine committed as machine-one. The
        // remote took the first, so the copy of machine-one's ref a push
        // leaves carries it; the push of the second was refused, so only
        // this checkout's own refs/knives/machine-one carries that one.
        written(&repository, "20261116T080000.000000001Z-a1b2.md");
        let sent = committed(&repository, "machine-one");
        record_sent(&repository, "origin", "machine-one", &sent).unwrap();
        let refused = written(&repository, "20261116T080000.000000002Z-c3d4.md");
        committed(&repository, "machine-one");
        // And: a peer's entry, written in from the copy of machine-two's ref
        // a fetch left.
        let peer = written(&repository, "20261116T080000.000000003Z-e5f6.md");
        let blobs = hash_objects(&repository, [peer.as_path()], true).unwrap();
        let tree = write_tree(&repository, Vec::new(), std::iter::once(peer).zip(blobs)).unwrap();
        let theirs = commit_tree(&repository, "machine-two", &tree, None).unwrap();
        record_sent(&repository, "origin", "machine-two", &theirs).unwrap();

        // When: this machine is renamed machine-renamed, as a refused push
        // says to, and a commit under the new name is worked out.
        let renamed = pending(&repository, "machine-renamed").unwrap();

        // Then: it adds the entry the refused push left, and neither the one
        // the remote's copy of the former name carries nor the peer's.
        assert_eq!(renamed.added(), &BTreeSet::from([refused]));
        assert_eq!(renamed.previous(), None);
    }

    /// `peers` machines' refs, as a fetch from `origin` leaves them: each
    /// carries one entry of its own, in the object store and not in the
    /// ledger root.
    fn fetched_peers(repository: &Repository, peers: usize) {
        for peer in 0..peers {
            let entry =
                Path::new("example/fork").join(format!("20261116T090000.{peer:09}Z-{peer:04x}.md"));
            let path = repository.work_tree().join(&entry);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                format!("+++\nts = \"2026-11-16T09:00:00Z\"\nowner = \"ses_peer_{peer}\"\nkind = \"note\"\n+++\npeer entry\n"),
            )
            .unwrap();
            let blobs = hash_objects(repository, [entry.as_path()], true).unwrap();
            std::fs::remove_file(repository.work_tree().join(&entry)).unwrap();
            let tree =
                write_tree(repository, Vec::new(), std::iter::once(entry).zip(blobs)).unwrap();
            let machine = format!("machine-{peer}");
            let commit = commit_tree(repository, &machine, &tree, None).unwrap();
            record_sent(repository, "origin", &machine, &commit).unwrap();
        }
    }

    /// The git commands `read` starts, as `GIT_TRACE` logs each one in
    /// `log`: the command line after `git`. A read that starts none fails,
    /// since it would also be what a trace that logged nothing shows.
    fn git_commands_started(
        environment: &crate::config::test_support::EnvironmentGuard,
        log: &Path,
        read: impl FnOnce(),
    ) -> Vec<String> {
        environment.set("GIT_TRACE", log.to_str().unwrap());
        read();
        environment.remove("GIT_TRACE");
        let traced = std::fs::read_to_string(log).unwrap();
        std::fs::remove_file(log).unwrap();
        let started: Vec<String> = traced
            .lines()
            .filter_map(|line| line.split_once("trace: built-in: git "))
            .map(|(_, command)| command.to_owned())
            .collect();
        assert!(
            !started.is_empty(),
            "GIT_TRACE logged no command: {traced:?}"
        );
        started
    }

    #[test]
    fn a_sweep_reads_the_trees_of_every_machine_in_as_many_git_commands_whatever_their_number() {
        let _lock = crate::config::test_support::environment_lock();
        let environment = crate::config::test_support::EnvironmentGuard::capture(&["GIT_TRACE"]);
        environment.remove("GIT_TRACE");
        // Given: a ledger with one peer machine, and one with eight, each
        // ledger also holding an entry this machine sent.
        let started = [1, 8].map(|peers| {
            let dir = tempfile::tempdir().unwrap();
            let repository = ledger_repository(dir.path());
            written(&repository, "20261116T080000.000000000Z-0000.md");
            let own = committed(&repository, "machine-own");
            record_sent(&repository, "origin", "machine-own", &own).unwrap();
            fetched_peers(&repository, peers);
            let log = dir.path().join("git.log");

            // When: a sweep writes in what the peers carry and reads what it
            // would commit, and a report reads what the remote lacks.
            let materialised = git_commands_started(&environment, &log, || {
                let refs = fetched(&repository, "origin").unwrap();
                let done = materialise(&repository, &refs).unwrap();
                assert_eq!(done.written, peers, "{done:?}");
                assert!(done.conflicts.is_empty(), "{done:?}");
            });
            // The peers' entries are on disk now, and their refs carry them.
            let pending = git_commands_started(&environment, &log, || {
                let pending = pending(&repository, "machine-own").unwrap();
                assert!(pending.added().is_empty(), "{:?}", pending.added());
            });
            let unsent = git_commands_started(&environment, &log, || {
                assert_eq!(unsent(&repository, "origin").unwrap(), BTreeSet::new());
            });
            [materialised, pending, unsent]
        });

        // Then: each starts the same git commands for eight peers as for
        // one, and none lists a tree on its own: the trees are read through
        // one command, not one per machine.
        let kinds = |started: &[Vec<String>; 3]| -> Vec<Vec<String>> {
            started
                .iter()
                .map(|commands| {
                    commands
                        .iter()
                        .map(|command| {
                            command
                                .split(' ')
                                .find(|word| !word.starts_with('-') && !word.contains('/'))
                                .unwrap_or_default()
                                .to_owned()
                        })
                        .collect()
                })
                .collect()
        };
        assert_eq!(
            kinds(&started[0]),
            kinds(&started[1]),
            "git commands started by materialise, pending and unsent, with one peer and with eight"
        );
        // And each reads the trees in one batch beside its other commands:
        // one command more, of any kind, fails this.
        assert_eq!(
            kinds(&started[1]),
            [
                vec!["for-each-ref", "cat-file", "hash-object", "cat-file"],
                vec!["for-each-ref", "cat-file"],
                vec!["for-each-ref", "cat-file"],
            ],
            "{started:?}"
        );
        assert!(
            started
                .iter()
                .flatten()
                .flatten()
                .all(|command| !command.contains("ls-tree")),
            "{started:?}"
        );
    }

    /// What `git --git-dir <git_dir> <args>` prints, with `input` on its
    /// stdin.
    fn git_bytes(git_dir: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
        let mut command = crate::bind::git_command();
        command.arg("--git-dir").arg(git_dir).args(args);
        run_with_input(&mut command, input).unwrap()
    }

    /// A tree stored byte for byte as `entries` spell it, each `(mode, name,
    /// id)`, as a peer that does not write trees as git does could store
    /// one; its id.
    fn stored_tree(git_dir: &Path, entries: &[(&str, &[u8], &str)]) -> String {
        let mut body = Vec::new();
        for (mode, name, id) in entries {
            body.extend_from_slice(format!("{mode} ").as_bytes());
            body.extend_from_slice(name);
            body.push(0);
            let digits: Vec<u8> = id
                .bytes()
                .map(|digit| char::from(digit).to_digit(16).unwrap().try_into().unwrap())
                .collect();
            body.extend(
                digits
                    .chunks(2)
                    .map(|pair| pair.iter().fold(0, |byte, digit| byte * 16 + digit)),
            );
        }
        let args = ["hash-object", "-t", "tree", "-w", "--literally", "--stdin"];
        String::from_utf8(git_bytes(git_dir, &args, &body))
            .unwrap()
            .trim()
            .to_owned()
    }

    /// A bare git directory in `dir` in the object format `format`, over a
    /// ledger root beside it, and the id of a blob written into it.
    fn object_store(dir: &Path, format: &str) -> (PathBuf, Repository, String) {
        let git_dir = dir.join("ledger.git");
        let status = crate::bind::git_command()
            .args(["init", "--quiet", "--bare"])
            .arg(format!("--object-format={format}"))
            .arg(&git_dir)
            .status()
            .unwrap();
        assert!(status.success(), "git init --object-format={format}");
        let repository = Repository::new(
            &git_dir,
            &dir.join("ledger"),
            [UpstreamName::new("example/fork")],
        )
        .unwrap();
        let blob = git_bytes(&git_dir, &["hash-object", "-w", "--stdin"], b"x\n");
        let blob = String::from_utf8(blob).unwrap().trim().to_owned();
        (git_dir, repository, blob)
    }

    /// A commit of the tree `tree`, as `machine-one`.
    fn commit_of(repository: &Repository, tree: &str) -> CommitId {
        commit_tree(
            repository,
            "machine-one",
            &ObjectId::parse(tree).unwrap(),
            None,
        )
        .unwrap()
    }

    #[test]
    fn every_tree_is_listed_as_ls_tree_lists_it_in_either_object_format() {
        let _lock = crate::config::test_support::environment_lock();
        for format in ["sha1", "sha256"] {
            // Given: commits whose trees hold every mode git writes, one it
            // does not, a nested and a zero-padded directory, a submodule,
            // and names holding a space, a newline and bytes that are not
            // UTF-8.
            let dir = tempfile::tempdir().unwrap();
            let (git_dir, repository, blob) = object_store(dir.path(), format);
            let gitlink = "1".repeat(blob.len());
            let hollow = stored_tree(&git_dir, &[]);
            let deeper = stored_tree(
                &git_dir,
                &[
                    ("100644", b"line\nbreak", &blob),
                    ("100644", b"\xff\xfe", &blob),
                ],
            );
            let inner = stored_tree(
                &git_dir,
                &[
                    ("100644", b"a.md", &blob),
                    ("100755", b"run", &blob),
                    ("120000", b"link", &blob),
                    ("160000", b"sub", &gitlink),
                    ("100664", b"odd", &blob),
                    ("40000", b"deeper", &deeper),
                    ("040000", b"padded", &deeper),
                    ("100644", b"slash/name", &blob),
                    ("150000", b"odd-kind", &blob),
                    ("1100644", b"wide", &blob),
                    ("40000", b"hollow", &hollow),
                ],
            );
            let root = stored_tree(
                &git_dir,
                &[
                    ("40000", b"dir with space", &inner),
                    ("100644", b"top.md", &blob),
                ],
            );
            let empty = stored_tree(&git_dir, &[]);
            let commits = [&root, &inner, &empty].map(|tree| commit_of(&repository, tree));

            // When: their trees are read in one batch.
            let listed = trees_items(&repository, &commits).unwrap();

            // Then: each lists what `ls-tree -r -t` lists for it, item for
            // item.
            let seen = |items: &[TreeItem]| -> Vec<(PathBuf, Mode, String)> {
                items
                    .iter()
                    .map(|item| (item.path.clone(), item.mode, item.oid.as_str().to_owned()))
                    .collect()
            };
            let expected: Vec<Vec<_>> = commits
                .iter()
                .map(|commit| {
                    let args = ["ls-tree", "-r", "-t", "-z", commit.as_str()];
                    let items: Vec<TreeItem> = git_bytes(&git_dir, &args, b"")
                        .split(|&byte| byte == 0)
                        .filter(|record| !record.is_empty())
                        .map(|record| tree_item(record).unwrap())
                        .collect();
                    seen(&items)
                })
                .collect();
            assert_eq!(
                expected.iter().map(Vec::len).collect::<Vec<_>>(),
                [17, 15, 0],
                "{format}: {expected:?}"
            );
            assert_eq!(
                listed.iter().map(|items| seen(items)).collect::<Vec<_>>(),
                expected,
                "{format}"
            );
        }
    }

    #[test]
    fn a_commit_that_is_not_there_or_a_tree_git_cannot_read_fails_the_whole_read() {
        let _lock = crate::config::test_support::environment_lock();
        for format in ["sha1", "sha256"] {
            // Given: a commit of a good tree, a commit id nothing names, and
            // a commit of a tree whose mode is not octal digits.
            let dir = tempfile::tempdir().unwrap();
            let (git_dir, repository, blob) = object_store(dir.path(), format);
            let good = commit_of(
                &repository,
                &stored_tree(&git_dir, &[("100644", b"x.md", &blob)]),
            );
            let absent = CommitId::new("0".repeat(blob.len()));
            let malformed = commit_of(
                &repository,
                &stored_tree(&git_dir, &[("10o644", b"x.md", &blob)]),
            );
            let modeless = commit_of(&repository, &stored_tree(&git_dir, &[("", b"x.md", &blob)]));

            // When / Then: the good one alone reads, and a batch with either
            // of the others fails.
            assert_eq!(trees_items(&repository, [&good]).unwrap().len(), 1);
            // Each list reaches the caller before the next commit is read:
            // a good commit's list is given before a missing one fails.
            let mut given = 0;
            assert!(trees_each(&repository, [&good, &absent], |_| given += 1).is_err());
            assert_eq!(given, 1, "{format}");
            assert!(
                trees_items(&repository, [&good, &absent]).is_err(),
                "{format}"
            );
            assert!(
                trees_items(&repository, [&malformed, &good]).is_err(),
                "{format}"
            );
            assert!(trees_items(&repository, [&modeless]).is_err(), "{format}");
            let named = CommitId::new(format!("{}\n{}", good.as_str(), good.as_str()));
            assert!(trees_items(&repository, [&named]).is_err(), "{format}");
            // An abbreviation git would resolve, and in a SHA-256 store a
            // 40-digit one, is not a full object id of the store.
            let abbreviated = CommitId::new(good.as_str()[..12].to_owned());
            assert!(
                trees_items(&repository, [&abbreviated]).is_err(),
                "{format}"
            );
            if format == "sha256" {
                let short = CommitId::new(good.as_str()[..40].to_owned());
                let error = trees_items(&repository, [&short]).unwrap_err().to_string();
                assert!(error.contains("not a full object id"), "{error}");
            }
            // A missing commit's error names it and what git answered.
            let error = trees_items(&repository, [&absent]).unwrap_err().to_string();
            assert!(
                error.contains(&format!("{}^{{tree}}: git answered `", absent.as_str())),
                "{error}"
            );
        }
    }

    #[test]
    fn a_tree_whose_header_claims_more_than_git_sends_fails_the_read_without_taking_it_all() {
        let _lock = crate::config::test_support::environment_lock();
        // Given: an answer whose header claims a tree of 1 GiB, and none of
        // its bytes.
        let id = "1".repeat(40);
        let answer = format!("{id} tree 1073741824\n");
        // When: it is read as a tree.
        let read = tree::asked_tree_for_test(answer.as_bytes(), &id);
        // Then: the read fails, naming the object, and took no gigabyte.
        let error = read.unwrap_err();
        assert!(
            error.contains(&id) && error.contains("ended short"),
            "{error}"
        );
        let huge = format!("{id} tree {}\n", u64::MAX);
        assert!(tree::asked_tree_for_test(huge.as_bytes(), &id).is_err());
    }
}
