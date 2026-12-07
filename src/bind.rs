//! Which registry entry a directory is, decided by its remotes.
//!
//! Identity is the remote named `upstream`: a checkout is entry X when its
//! `upstream` URL names the same repository as X's, whatever the spelling.
//! `origin` and `release` are compared and reported as notes, never used to
//! bind. A checkout whose `upstream` matches no entry but whose `origin` is an
//! entry's is that entry's checkout with a disagreeing upstream: it does not
//! bind, and every reader says so ([`Disagreement`]) rather than calling it
//! absent. Verbs that run outside a checkout find one by scanning `$HOME`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::config::{Registry, RepoEntry, Role};
use crate::ids::{RepoName, UpstreamName};
use crate::remote_url::same_remote;

/// A repository root on this machine and the remotes it declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    /// The checkout root: the directory holding the `.git` directory. A
    /// workspace resolves to its checkout, never to itself.
    pub path: PathBuf,
    pub remotes: BTreeMap<String, String>,
}

/// A registry entry bound to the checkout that is it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fork<'a> {
    /// The registry key: what a person types and reads.
    pub name: RepoName,
    /// What this fork's ledger and state are kept under
    /// ([`RepoEntry::upstream_name`]).
    pub upstream: UpstreamName,
    pub entry: &'a RepoEntry,
    pub checkout: Checkout,
}

impl Fork<'_> {
    /// `entry.workspaces`, else the checkout's parent directory.
    pub fn workspace_root(&self) -> &Path {
        self.entry
            .workspaces
            .as_deref()
            .unwrap_or_else(|| self.checkout.path.parent().unwrap_or(&self.checkout.path))
    }

    /// The URL of the fork's own repository: the checkout's `origin` remote
    /// when it names a forge repository, else the registry's `origin`. A
    /// checkout whose `origin` is a local path names no forge repository, so
    /// the registry's is what the forge can be asked about.
    pub fn own_origin(&self) -> &str {
        self.checkout
            .remotes
            .get("origin")
            .map(String::as_str)
            .filter(|url| crate::remote_url::remote_slug(url).is_some())
            .unwrap_or(self.entry.origin.as_str())
    }

    /// How the checkout's `origin` and `release` differ from the registry's, in
    /// that order; empty when both match. `release` is compared only when the
    /// entry has one.
    pub fn remote_notes(&self) -> Vec<String> {
        [
            ("origin", Some(self.entry.remote(Role::Origin))),
            ("release", self.entry.release.as_deref()),
        ]
        .into_iter()
        .filter_map(|(role, expected)| {
            let expected = expected?;
            match self.checkout.remotes.get(role) {
                None => Some(format!("{role} remote absent; registry says {expected}")),
                Some(actual) if !same_remote(actual, expected) => Some(format!(
                    "{role} remote is {actual}; registry says {expected}"
                )),
                Some(_) => None,
            }
        })
        .collect()
    }

    /// Why no release write may start from this checkout, where one may not:
    /// it lacks the fork's publish remote, or that remote is another repository.
    ///
    /// The publish remote is [`RepoEntry::publish_remote`], and the
    /// registry's URL for it is `release`, or `origin` where the entry has no
    /// `release` of its own ([`Role::Release`]). Every release write pushes
    /// its commit to that remote under `refs/knives-kept/` before its event
    /// is appended (`ledger_retention`), once it has moved its name, so a
    /// checkout that cannot push there is refused before anything is
    /// written: a push that failed then would leave the name moved with no
    /// event, and one to another repository would keep the commit where no
    /// clone of the fork looks. Both URLs must name a forge repository for
    /// them to differ. A remote spelled as a filesystem path or a `file://`
    /// URL names none ([`crate::remote_url::remote_host`]), as a bare
    /// repository on disk, a mirror's or a test's, does: nothing here can
    /// tell which repository it is a copy of, so it is never refused, and
    /// [`Self::remote_notes`] still says that it differs. The refusal names
    /// the remote and the command that sets it to the registry's repository.
    /// Both URLs are shown without userinfo, which may hold a secret
    /// ([`crate::remote_url::without_userinfo`]).
    pub fn publish_remote_refusal(&self) -> Option<String> {
        let remote = self.entry.publish_remote();
        let expected = self.entry.remote(Role::Release);
        let shown_expected = crate::remote_url::without_userinfo(expected);
        let path = self.checkout.path.display();
        let Some(actual) = self.checkout.remotes.get(remote) else {
            return Some(format!(
                "this checkout has no {remote} remote, the fork's publish remote, where every \
                 release write keeps its commit under refs/knives-kept/ before it is recorded, \
                 so nothing was written: run `git -C {path} remote add {remote} {shown_expected}`"
            ));
        };
        let names_repository = |url: &str| crate::remote_url::remote_host(url).is_some();
        (names_repository(actual) && names_repository(expected) && !same_remote(actual, expected))
            .then(|| {
                format!(
                    "this checkout's {remote} remote is {}, but repos.toml says {}'s {remote} \
                     is {shown_expected}; every release write keeps its commit on the fork's publish \
                     remote under refs/knives-kept/ before it is recorded, never in another \
                     repository, so nothing was written: run `git -C {path} remote set-url \
                     {remote} {shown_expected}`",
                    crate::remote_url::without_userinfo(actual),
                    self.name,
                )
            })
    }
}

#[cfg(test)]
impl<'a> Fork<'a> {
    /// A fork whose checkout is at `path` and declares no remotes, for unit
    /// tests that need a checkout location without a repository.
    pub(crate) fn at(name: &str, entry: &'a RepoEntry, path: &Path) -> Self {
        Self {
            name: RepoName::new(name),
            upstream: entry.upstream_name(name),
            entry,
            checkout: Checkout {
                path: path.to_owned(),
                remotes: BTreeMap::new(),
            },
        }
    }
}

/// A checkout with an entry's `origin` but another `upstream`.
///
/// Its `origin` remote names the entry's `origin` while its `upstream` remote
/// names another repository than the entry's `upstream`: the checkout of a
/// fork whose upstream was renamed on one side only. It does not bind. Which
/// spelling is right is a person's choice, so knives names both and the fix
/// rather than reading the checkout as absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disagreement<'a> {
    pub root: PathBuf,
    /// The entry whose `origin` the checkout's `origin` remote is.
    pub fork: RepoName,
    /// That entry, whose `upstream` is the registry's spelling.
    pub entry: &'a RepoEntry,
    /// The checkout's `upstream` remote, as it spells it.
    pub remote: String,
}

impl std::fmt::Display for Disagreement<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            root,
            fork,
            entry,
            remote,
        } = self;
        let root = root.display();
        let registry = &entry.upstream;
        write!(
            f,
            "{root} has {fork}'s origin, but its upstream remote is {remote} and repos.toml says \
             {fork}'s upstream is {registry}; knives binds a checkout by its upstream, so it \
             will not take this one for {fork} until they agree: run `git -C {root} remote \
             set-url upstream {registry}`, or set upstream = \"{remote}\" under [repos.{fork}] \
             in repos.toml"
        )
    }
}

impl<'a> Disagreement<'a> {
    /// `root`'s disagreement with `entry`, the `(key, entry)` whose `origin`
    /// its `origin` remote is ([`entry_by_origin`]); `remote` is its
    /// `upstream` remote.
    pub(crate) fn new(root: PathBuf, (key, entry): (&String, &'a RepoEntry), remote: &str) -> Self {
        Self {
            root,
            fork: RepoName::new(key.as_str()),
            entry,
            remote: remote.to_owned(),
        }
    }
}

/// The entry whose `origin` the checkout's `origin` remote names; `None` when
/// none does, or the checkout has no `origin` remote. Asked only of a
/// checkout whose `upstream` remote matches no entry ([`entry_for`]), so a
/// match is a [`Disagreement`].
pub(crate) fn entry_by_origin<'a>(
    registry: &'a Registry,
    remotes: &BTreeMap<String, String>,
) -> Option<(&'a String, &'a RepoEntry)> {
    let origin = remotes.get("origin")?;
    registry
        .repos
        .iter()
        .find(|(_, entry)| same_remote(&entry.origin, origin))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BindError {
    #[error("reading remotes of {}: {detail}", root.display())]
    RemotesUnreadable { root: PathBuf, detail: String },
}

/// Why `here` did not bind.
#[derive(Debug, PartialEq, Eq)]
pub enum Unbound<'a> {
    /// No `.git` at or above the directory.
    NotInsideARepository,
    /// A git clone with no `.jj`: the hook binds those, fork verbs need jj.
    GitOnly { root: PathBuf },
    /// A `.jj` with no `.git` beside it: a non-colocated checkout, which knives
    /// cannot read through git, or a `.jj` some tree carries as content.
    NotColocated { root: PathBuf },
    /// A repository, but it declares no `upstream` remote.
    NoUpstream { root: PathBuf },
    /// A fork of something the registry does not list.
    Unregistered { root: PathBuf, upstream: String },
    /// An entry's checkout by `origin` whose `upstream` remote names another
    /// repository than the entry's.
    Disagrees(Disagreement<'a>),
    /// A repository whose remotes could not be read.
    Unreadable(BindError),
}

impl Unbound<'_> {
    /// The refusal. One that a repo name would fix ends with `; known: a, b`,
    /// the registry's names; a git clone, a disagreeing upstream or an
    /// unreadable repository is refused in its own words, since typing a name
    /// is not the fix.
    pub fn message(&self, registry: &Registry) -> String {
        let text = match self {
            Self::NotInsideARepository => {
                "not inside a repository; name a repo, or run this from inside one".to_owned()
            }
            Self::GitOnly { root } => {
                return format!(
                    "{} is a git clone, not a jj checkout; fork commands need jj",
                    root.display()
                );
            }
            Self::NotColocated { root } => {
                return format!(
                    "{} has a .jj but no .git; knives reads a checkout through git, so it must \
                     be colocated",
                    root.display()
                );
            }
            Self::NoUpstream { root } => format!(
                "{} has no `upstream` remote, so it is not a managed fork; name a repo",
                root.display()
            ),
            Self::Unregistered { root, upstream } => format!(
                "{} forks {upstream}, which is not in the registry; `knives register` prints the entry",
                root.display()
            ),
            Self::Disagrees(disagreement) => return disagreement.to_string(),
            Self::Unreadable(error) => return error.to_string(),
        };
        format!("{text}; known: {}", known(registry))
    }
}

/// Why `resolve` did not produce a fork.
///
/// `Missing`, `Duplicate` and `Disagrees` carry the scan's own complaints, so
/// a checkout whose remotes could not be read is named beside the entry it
/// may have been.
#[derive(Debug, PartialEq, Eq)]
pub enum Unresolved<'a> {
    Unknown,
    Missing {
        home: PathBuf,
        problems: Vec<String>,
    },
    Duplicate {
        home: PathBuf,
        paths: Vec<PathBuf>,
        problems: Vec<String>,
    },
    /// No checkout binds, but some carry the entry's `origin` with another
    /// `upstream`: the entry is here, under a spelling the registry disagrees
    /// with, not absent.
    Disagrees {
        disagreements: Vec<Disagreement<'a>>,
        problems: Vec<String>,
    },
}

impl Unresolved<'_> {
    /// `Unknown` renders `unknown repo <name>; known: a, b`, `Missing` renders
    /// `no checkout of <name> under <home>`, `Duplicate` renders
    /// `<name> has <n> checkouts under <home>: <paths>; knives will not choose`,
    /// and `Disagrees` renders each [`Disagreement`], joined by `; `. Each scan
    /// problem follows as `; could not read: <problem>`. A name that is known
    /// but has no checkout, or two, does not list the registry, since listing
    /// entries would not help find a directory.
    pub fn message(&self, name: &RepoName, registry: &Registry) -> String {
        match self {
            Self::Unknown => format!("unknown repo {name}; known: {}", known(registry)),
            Self::Missing { home, problems } => with_problems(
                format!("no checkout of {name} under {}", home.display()),
                problems,
            ),
            Self::Duplicate {
                home,
                paths,
                problems,
            } => {
                let listed = paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                with_problems(
                    format!(
                        "{name} has {} checkouts under {}: {listed}; knives will not choose",
                        paths.len(),
                        home.display()
                    ),
                    problems,
                )
            }
            Self::Disagrees {
                disagreements,
                problems,
            } => with_problems(
                disagreements
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; "),
                problems,
            ),
        }
    }
}

fn with_problems(mut text: String, problems: &[String]) -> String {
    for problem in problems {
        let _ = write!(text, "; could not read: {problem}");
    }
    text
}

/// The registry's names, for a refusal that has to say what it does know.
fn known(registry: &Registry) -> String {
    registry
        .names()
        .map(|name| name.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The first ancestor of `path` (canonicalised) holding `.git`, as a directory
/// or a worktree's pointer file.
///
/// `.git` is the one marker a clone cannot deliver: git refuses to check out a
/// path component of that name whatever its type, so it is always the
/// repository's own. A `.jj` marks nothing here — a store, a pointer, a symlink
/// named `.jj` are all content a tree can carry. Nearest wins, so a clone
/// nested inside a checkout is its own root and never inherits the enclosing
/// identity; a jj workspace of a colocated checkout carries a `.git` file and
/// is its own root too.
pub fn nearest_root(path: &Path) -> Option<PathBuf> {
    let start = path.canonicalize().ok()?;
    start
        .ancestors()
        .find(|directory| directory.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Whether `root` holds a real `.jj` directory: what makes a git repository a
/// jj checkout knives manages. A symlink named `.jj` is content, not a marker.
pub fn has_jj_directory(root: &Path) -> bool {
    std::fs::symlink_metadata(root.join(".jj")).is_ok_and(|metadata| metadata.file_type().is_dir())
}

/// The checkout `path` belongs to: [`nearest_root`], then [`checkout_of_root`].
pub fn checkout_root(path: &Path) -> Option<PathBuf> {
    nearest_root(path).map(|root| checkout_of_root(&root))
}

/// The checkout a repository root belongs to.
///
/// The root itself when `.git` is its own directory; else — `.git` a file, a
/// linked worktree such as a jj workspace of a colocated checkout — the
/// directory holding the common git directory `git rev-parse --git-common-dir`
/// reports. This is where a fork verb operates and beside what workspaces are
/// placed; git resolves the worktree pointer itself, and nothing under `.jj`
/// is read. A worktree git cannot answer for stays its own root, so
/// [`remotes`] reports git's error.
pub fn checkout_of_root(root: &Path) -> PathBuf {
    if root.join(".git").is_dir() {
        return root.to_owned();
    }
    git(root)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
        // A linked worktree's common dir is the checkout's `.git`; a submodule's
        // is `<super>/.git/modules/<name>`, and the submodule is its own root.
        .filter(|common| common.file_name().is_some_and(|name| name == ".git"))
        .and_then(|common| common.parent().map(Path::to_path_buf))
        .and_then(|checkout| checkout.canonicalize().ok())
        .unwrap_or_else(|| root.to_owned())
}

/// The variables that point git at parts of a repository other than the one
/// it is run on: what git itself clears when it enters another repository
/// (`git rev-parse --local-env-vars`), less its configuration variables,
/// which [`git_command`] clears and a caller may hand back.
///
/// git hooks, `rebase -x`, `bisect run`, some editors, and a shell that
/// exported them for its own work hand these down. Inherited, they send a
/// command elsewhere: `GIT_DIR` to another repository, and
/// `GIT_OBJECT_DIRECTORY` to another object store while refs are still read
/// and written where `--git-dir` says, so a ledger commit lands in the other
/// store and the ledger's refs name an object its git directory does not
/// have.
pub(crate) const REPOSITORY_VARIABLES: [&str; 12] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// `command` with none of [`REPOSITORY_VARIABLES`]: for every git or jj
/// knives runs, since jj runs git with the environment it was given.
pub(crate) fn without_repository_variables(
    command: &mut std::process::Command,
) -> &mut std::process::Command {
    for variable in REPOSITORY_VARIABLES {
        command.env_remove(variable);
    }
    command
}

/// A `git` invocation that reads only the repository it is pointed at.
///
/// Without [`REPOSITORY_VARIABLES`], and without the configuration the
/// environment carries: `git -c` exports `GIT_CONFIG_PARAMETERS` to every
/// subprocess, and inherited it would make a root report configuration that
/// lives in no repository at all.
pub(crate) fn git_command() -> std::process::Command {
    let mut command = std::process::Command::new("git");
    without_repository_variables(&mut command);
    command.env_remove("GIT_CONFIG");
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_CONFIG_") {
            command.env_remove(name);
        }
    }
    command
}

/// [`git_command`] run in `directory` (`git -C`), forbidden from discovering a
/// repository above it: a `.git` git cannot open (empty, half-initialised) would
/// otherwise let discovery continue to a parent repository and answer for it.
pub(crate) fn git(directory: &Path) -> std::process::Command {
    let mut command = git_command();
    if let Some(parent) = directory.parent() {
        command.env("GIT_CEILING_DIRECTORIES", parent);
    }
    command.arg("-C").arg(directory);
    command
}

/// Remotes of the repository rooted at `root`, from its own git configuration.
///
/// `git -C root config --local --get-regexp '^remote\..*\.url$'`: the
/// repository's own configuration file and nothing else — not the user's, not
/// the system's, not the environment's. For a linked worktree that is the
/// common repository's file, so a jj workspace of a colocated checkout reports
/// the checkout's remotes. A root with no `.git` is not a repository knives
/// reads.
pub fn remotes(root: &Path) -> Result<BTreeMap<String, String>, BindError> {
    let failure = |detail: String| BindError::RemotesUnreadable {
        root: root.to_owned(),
        detail,
    };
    let output = git(root)
        .args([
            "config",
            "--local",
            "-z",
            "--get-regexp",
            "^remote\\..*\\.url$",
        ])
        .output()
        .map_err(|error| failure(error.to_string()))?;
    // git exits 1 with empty output when nothing matches: no remotes, not an error.
    let no_matches =
        output.status.code() == Some(1) && output.stdout.is_empty() && output.stderr.is_empty();
    if !output.status.success() && !no_matches {
        return Err(failure(error_line(&output.stderr)));
    }
    String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|record| !record.is_empty())
        .map(|record| {
            // With `-z`, git prints `remote.<name>.url\n<url>` per NUL-terminated record.
            record
                .split_once('\n')
                .and_then(|(key, url)| {
                    let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
                    Some((name.to_owned(), url.trim().to_owned()))
                })
                .ok_or_else(|| failure(format!("unparseable remote record {record:?}")))
        })
        .collect()
}

/// The branches the checkout at `root` has checked out, by git's `HEAD`.
///
/// The branch `HEAD` names, else every branch whose tip `HEAD` is (a jj
/// checkout keeps `HEAD` detached at its working copy's parent, where jj's
/// bookmarks are git's branches). Empty when there are none, or git could
/// not say: a reader takes empty as "not read", never as "unclaimed".
pub fn checked_out_branches(root: &Path) -> Vec<String> {
    let Ok(output) = git(root)
        .args([
            "for-each-ref",
            "--points-at=HEAD",
            "--format=%(HEAD)%(refname:lstrip=2)",
            "refs/heads/",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let listed = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_at_checked(1))
        .map(|(head, branch)| (head == "*", branch.to_owned()))
        .collect::<Vec<_>>();
    if listed.iter().any(|(current, _)| *current) {
        listed
            .into_iter()
            .filter_map(|(current, branch)| current.then_some(branch))
            .collect()
    } else {
        listed.into_iter().map(|(_, branch)| branch).collect()
    }
}

/// The line of git's stderr that explains a failure: the first that is not a
/// `warning:`, which git prints ahead of some errors, else the first line.
fn error_line(stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let lines = || {
        stderr
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
    };
    lines()
        .find(|line| !line.to_ascii_lowercase().starts_with("warning:"))
        .or_else(|| lines().next())
        .unwrap_or_default()
        .to_owned()
}

/// The entry whose `upstream` matches; `None` when none does.
pub fn entry_for<'a>(registry: &'a Registry, upstream: &str) -> Option<(RepoName, &'a RepoEntry)> {
    registry
        .repos
        .iter()
        .find(|(_, entry)| same_remote(&entry.upstream, upstream))
        .map(|(name, entry)| (RepoName::new(name.as_str()), entry))
}

/// The colocated jj checkout a fork verb run in `cwd` operates on.
///
/// Or why there is none: a `.jj` nearer than any `.git` (a non-colocated
/// checkout, or a `.jj` some tree carries), no `.git` above at all, or a
/// `.git` with no `.jj` beside it (a plain git clone).
pub fn verb_checkout<'a>(cwd: &Path) -> Result<PathBuf, Unbound<'a>> {
    if let Some(root) = jj_only_ancestor(cwd) {
        return Err(Unbound::NotColocated { root });
    }
    let root = checkout_root(cwd).ok_or(Unbound::NotInsideARepository)?;
    if !has_jj_directory(&root) {
        return Err(Unbound::GitOnly { root });
    }
    Ok(root)
}

/// The nearest ancestor of `path` (canonicalised) holding a real `.jj`
/// directory but no `.git`, stopping at the nearest `.git`: a non-colocated
/// checkout the directory is inside, or a `.jj` some tree carries as content.
fn jj_only_ancestor(path: &Path) -> Option<PathBuf> {
    let start = path.canonicalize().ok()?;
    start
        .ancestors()
        .take_while(|directory| !directory.join(".git").exists())
        .find(|directory| has_jj_directory(directory))
        .map(Path::to_path_buf)
}

/// The fork the current directory is inside.
///
/// The checkout its nearest root belongs to ([`verb_checkout`]), bound by the
/// remotes read there. A verb ran in that directory, so its checkout's remotes
/// are what the verb is about — no trust decision rests on them. A checkout
/// whose `upstream` matches no entry but whose `origin` is an entry's is
/// refused as [`Unbound::Disagrees`], not as unregistered.
pub fn here<'a>(registry: &'a Registry, cwd: &Path) -> Result<Fork<'a>, Unbound<'a>> {
    let root = verb_checkout(cwd)?;
    let remotes = remotes(&root).map_err(Unbound::Unreadable)?;
    let Some(upstream) = remotes.get("upstream") else {
        return Err(Unbound::NoUpstream { root });
    };
    let Some((name, entry)) = entry_for(registry, upstream) else {
        if let Some(entry) = entry_by_origin(registry, &remotes) {
            return Err(Unbound::Disagrees(Disagreement::new(root, entry, upstream)));
        }
        return Err(Unbound::Unregistered {
            root,
            upstream: upstream.clone(),
        });
    };
    Ok(Fork {
        upstream: entry.upstream_name(name.as_str()),
        name,
        entry,
        checkout: Checkout {
            path: root,
            remotes,
        },
    })
}

/// Every entry's checkout under `home`, and what could not be decided.
#[derive(Debug, Default)]
pub struct Scan<'a> {
    /// The scan root, named in every refusal about an entry it did not place.
    pub home: PathBuf,
    pub found: BTreeMap<RepoName, Fork<'a>>,
    /// Entries with more than one checkout: every path, sorted.
    pub duplicates: BTreeMap<RepoName, Vec<PathBuf>>,
    /// Per entry, the checkouts that carry its `origin` under another
    /// `upstream` ([`Disagreement`]), sorted by path. They place nothing; they
    /// say why an entry no checkout binds is not absent.
    pub disagreements: BTreeMap<RepoName, Vec<Disagreement<'a>>>,
    /// What could not be read: a checkout whose remotes failed, a directory
    /// whose listing failed. Never dropped; every report of the scan names them.
    pub problems: Vec<String>,
}

impl<'a> Scan<'a> {
    /// Why `name` is not in `found`: two checkouts, checkouts whose upstream
    /// disagrees with the registry, or none — carrying `problems`, the scan
    /// complaints the caller wants on this refusal. A named verb passes the
    /// scan's, since one of them may be the checkout it wanted; a sweep passes
    /// none and reports them once itself.
    pub fn unplaced(&self, name: &RepoName, problems: Vec<String>) -> Unresolved<'a> {
        if let Some(paths) = self.duplicates.get(name) {
            return Unresolved::Duplicate {
                home: self.home.clone(),
                paths: paths.clone(),
                problems,
            };
        }
        match self.disagreements.get(name) {
            Some(disagreements) => Unresolved::Disagrees {
                disagreements: disagreements.clone(),
                problems,
            },
            None => Unresolved::Missing {
                home: self.home.clone(),
                problems,
            },
        }
    }
}

/// `home` is depth 0; `~/a/b/c` is read and its children are not queued.
const SCAN_DEPTH: usize = 3;

/// Scan `home` for colocated jj checkouts ([`checkouts_under`]) and bind each
/// to its entry.
///
/// Every checkout's remotes are read at once, one thread each: each read is a
/// process spawn, and a home holds tens of checkouts, not thousands.
///
/// A checkout whose remotes cannot be read is a problem only while some entry
/// is still unplaced — neither found nor found twice — since it may be where
/// that entry lives. Once every entry is placed, unreadable strangers are
/// dropped: the scan locates entries, it does not audit the health of every
/// repository under `home`. A checkout whose `upstream` matches no entry but
/// whose `origin` is an entry's places nothing and is kept as that entry's
/// [`Disagreement`].
pub fn scan<'a>(registry: &'a Registry, home: &Path) -> Scan<'a> {
    let mut scan = Scan {
        home: home.to_owned(),
        ..Scan::default()
    };
    let checkouts = checkouts_under(home, &mut scan.problems);
    #[allow(
        clippy::needless_collect,
        reason = "every reader is spawned before any is joined; the suggested form joins each before spawning the next"
    )]
    let read = std::thread::scope(|threads| {
        let handles: Vec<_> = checkouts
            .iter()
            .map(|directory| threads.spawn(move || remotes(directory)))
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect::<Vec<_>>()
    });
    // Keyed by name and carrying the entry, so the split below needs no lookup.
    let mut candidates: BTreeMap<RepoName, (&'a RepoEntry, Vec<Checkout>)> = BTreeMap::new();
    let mut unreadable = Vec::new();
    for (directory, remotes) in checkouts.into_iter().zip(read) {
        match remotes {
            Ok(remotes) => {
                let Some(upstream) = remotes.get("upstream") else {
                    continue;
                };
                if let Some((name, entry)) = entry_for(registry, upstream) {
                    let path = directory.canonicalize().unwrap_or(directory);
                    candidates
                        .entry(name)
                        .or_insert((entry, Vec::new()))
                        .1
                        .push(Checkout { path, remotes });
                } else if let Some(entry) = entry_by_origin(registry, &remotes) {
                    let path = directory.canonicalize().unwrap_or(directory);
                    let disagreement = Disagreement::new(path, entry, upstream);
                    scan.disagreements
                        .entry(disagreement.fork.clone())
                        .or_default()
                        .push(disagreement);
                }
            }
            Err(error) => unreadable.push(error.to_string()),
        }
    }
    for disagreements in scan.disagreements.values_mut() {
        disagreements.sort_by(|a, b| a.root.cmp(&b.root));
    }
    let every_entry_placed = registry.names().all(|name| candidates.contains_key(&name));
    if !every_entry_placed {
        scan.problems.extend(unreadable);
    }
    for (name, (entry, mut checkouts)) in candidates {
        checkouts.sort_by(|a, b| a.path.cmp(&b.path));
        match <[Checkout; 1]>::try_from(checkouts) {
            Ok([checkout]) => {
                scan.found.insert(
                    name.clone(),
                    Fork {
                        upstream: entry.upstream_name(name.as_str()),
                        name,
                        entry,
                        checkout,
                    },
                );
            }
            Err(many) => {
                scan.duplicates.insert(
                    name,
                    many.into_iter().map(|checkout| checkout.path).collect(),
                );
            }
        }
    }
    scan
}

/// The colocated jj checkouts under `home`, to depth three: directories holding
/// a `.git` directory and a real `.jj` directory ([`has_jj_directory`]).
///
/// Directories named with a leading `.` are skipped, symlinks are not followed,
/// and nothing below a real `.jj` is visited — except `home` itself, whose
/// children are always visited: a home that is a repository (a dotfiles
/// checkout, say) still holds the forks under it. A jj workspace carries a
/// `.git` *file* and is found through its checkout, not as a candidate. A
/// `.jj` with no `.git` is passed over in silence: content some tree carries,
/// or a checkout knives does not read. A git-only clone is not a fork checkout,
/// and a git-tracked parent (`~/work/.git`) does not hide the forks beneath
/// it. A directory that could not be listed is pushed to `problems`.
fn checkouts_under(home: &Path, problems: &mut Vec<String>) -> Vec<PathBuf> {
    let mut checkouts = Vec::new();
    let mut pending = vec![(home.to_owned(), 0usize)];
    while let Some((directory, depth)) = pending.pop() {
        let is_jj = has_jj_directory(&directory);
        if is_jj && directory.join(".git").is_dir() {
            checkouts.push(directory.clone());
        }
        if (is_jj && depth > 0) || depth == SCAN_DEPTH {
            continue;
        }
        let children = match std::fs::read_dir(&directory) {
            Ok(children) => children,
            Err(error) => {
                problems.push(format!("cannot read {}: {error}", directory.display()));
                continue;
            }
        };
        for child in children {
            let child = match child {
                Ok(child) => child,
                Err(error) => {
                    problems.push(format!("cannot read {}: {error}", directory.display()));
                    continue;
                }
            };
            // `file_type` does not follow symlinks, so a linked directory is not one.
            let is_directory = child.file_type().is_ok_and(|kind| kind.is_dir());
            let hidden = child.file_name().as_encoded_bytes().starts_with(b".");
            if is_directory && !hidden {
                pending.push((child.path(), depth + 1));
            }
        }
    }
    checkouts
}

/// One named entry's fork: `here` when it is that entry, else the scan's.
///
/// `here` is how the current directory bound, once, by the caller. However
/// it failed to bind, the scan answers for `name`; when the scan finds no
/// checkout of `name` but the current directory carries its `origin` under
/// a disagreeing `upstream` (a checkout the scan does not reach), the
/// refusal is that disagreement, not "no checkout". The scan's problems
/// ride on the refusal: one of them may be the checkout `name` wanted.
pub fn resolve<'a>(
    registry: &'a Registry,
    name: &RepoName,
    here: &Result<Fork<'a>, Unbound<'a>>,
    home: &Path,
) -> Result<Fork<'a>, Unresolved<'a>> {
    if registry.get(name).is_none() {
        return Err(Unresolved::Unknown);
    }
    if let Ok(fork) = here
        && fork.name == *name
    {
        return Ok(fork.clone());
    }
    let mut scan = scan(registry, home);
    if let Some(fork) = scan.found.remove(name) {
        return Ok(fork);
    }
    let problems = std::mem::take(&mut scan.problems);
    Err(match (scan.unplaced(name, problems), here) {
        (Unresolved::Missing { problems, .. }, Err(Unbound::Disagrees(disagreement)))
            if disagreement.fork == *name =>
        {
            Unresolved::Disagrees {
                disagreements: vec![disagreement.clone()],
                problems,
            }
        }
        (why, _) => why,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use crate::config::{Registry, RepoEntry};
    use crate::ids::RepoName;

    use super::{
        BindError, Checkout, Disagreement, Fork, REPOSITORY_VARIABLES, Unbound, Unresolved,
        error_line, has_jj_directory, jj_only_ancestor, nearest_root,
    };

    #[test]
    fn every_variable_git_clears_for_another_repository_is_cleared_or_is_configuration() {
        // Given: the variables git itself clears when it enters another
        // repository, as the git on PATH lists them.
        let output = std::process::Command::new("git")
            .args(["rev-parse", "--local-env-vars"])
            .output()
            .unwrap();
        assert!(output.status.success(), "git rev-parse --local-env-vars");
        let listed = String::from_utf8(output.stdout).unwrap();
        let listed: Vec<&str> = listed.lines().collect();
        // An empty list would pass every check below.
        assert!(listed.contains(&"GIT_OBJECT_DIRECTORY"), "{listed:?}");

        // Then: each is one knives clears from every git and jj it runs, or
        // one of git's configuration variables, which `git_command` clears
        // and the ledger hands back only as the session's own.
        let configuration = ["GIT_CONFIG", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT"];
        let missed: Vec<&&str> = listed
            .iter()
            .filter(|name| !REPOSITORY_VARIABLES.contains(name) && !configuration.contains(name))
            .collect();
        assert!(missed.is_empty(), "not cleared: {missed:?}");
    }

    #[test]
    fn the_nearest_root_is_the_nearest_git_and_a_jj_alone_marks_nothing() {
        // `outer/.git` encloses `outer/store/.jj` (a `.jj`-only directory) and
        // `outer/store/deep`; the root of both is `outer`.
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().join("outer");
        let store = outer.join("store");
        let deep = store.join("deep");
        std::fs::create_dir_all(outer.join(".git")).unwrap();
        std::fs::create_dir_all(store.join(".jj")).unwrap();
        std::fs::create_dir_all(&deep).unwrap();
        let canonical_outer = outer.canonicalize().unwrap();
        assert_eq!(nearest_root(&deep), Some(canonical_outer.clone()));
        assert_eq!(nearest_root(&store), Some(canonical_outer));
        // The `.jj`-only directory is what a fork verb run inside it is refused as.
        assert_eq!(jj_only_ancestor(&deep), Some(store.canonicalize().unwrap()));
        assert_eq!(jj_only_ancestor(&outer), None);
        // No `.git` anywhere: no root at all.
        let alone = dir.path().join("alone");
        std::fs::create_dir_all(alone.join(".jj")).unwrap();
        assert_eq!(nearest_root(&alone), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_named_jj_is_not_a_checkout_marker() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real-store");
        std::fs::create_dir_all(real.join("repo")).unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::os::unix::fs::symlink(&real, root.join(".jj")).unwrap();
        assert!(
            root.join(".jj").is_dir(),
            "the symlink resolves to a directory"
        );
        assert!(!has_jj_directory(&root));
        assert_eq!(jj_only_ancestor(&root), None);
        let genuine = dir.path().join("genuine");
        std::fs::create_dir_all(genuine.join(".jj")).unwrap();
        assert!(has_jj_directory(&genuine));
    }

    fn entry(upstream: &str, origin: &str, release: Option<&str>) -> RepoEntry {
        RepoEntry {
            release: release.map(str::to_owned),
            ..RepoEntry::new(upstream, origin)
        }
    }

    #[test]
    fn the_error_line_skips_a_leading_warning_and_falls_back_to_it_alone() {
        let warned = b"warning: unable to access '/x/.gitconfig': Permission denied\nfatal: not a git repository: /x/.git\n";
        assert_eq!(error_line(warned), "fatal: not a git repository: /x/.git");
        let plain = b"fatal: not a git repository: /x/.git\n";
        assert_eq!(error_line(plain), "fatal: not a git repository: /x/.git");
        assert_eq!(error_line(b"warning: only this\n"), "warning: only this");
        assert_eq!(error_line(b"\n  \n"), "");
    }

    #[test]
    fn matching_origin_and_release_produce_no_notes() {
        let registry_entry = entry(
            "https://forge.example/org/tool",
            "https://forge.example/ours/tool.git",
            Some("https://forge.example/company/tool"),
        );
        let fork = Fork {
            name: RepoName::new("tool"),
            upstream: registry_entry.upstream_name("tool"),
            entry: &registry_entry,
            checkout: Checkout {
                path: PathBuf::from("/checkout"),
                remotes: BTreeMap::from([
                    (
                        "upstream".to_owned(),
                        "https://forge.example/org/tool".to_owned(),
                    ),
                    (
                        "origin".to_owned(),
                        "git@forge.example:ours/tool".to_owned(),
                    ),
                    (
                        "release".to_owned(),
                        "https://forge.example/company/tool.git".to_owned(),
                    ),
                ]),
            },
        };
        assert!(fork.remote_notes().is_empty(), "{:?}", fork.remote_notes());
    }

    #[test]
    fn a_different_origin_and_an_absent_release_are_each_one_note() {
        let registry_entry = entry(
            "https://forge.example/org/tool",
            "https://forge.example/ours/tool",
            Some("https://forge.example/company/tool"),
        );
        let fork = Fork {
            name: RepoName::new("tool"),
            upstream: registry_entry.upstream_name("tool"),
            entry: &registry_entry,
            checkout: Checkout {
                path: PathBuf::from("/checkout"),
                remotes: BTreeMap::from([
                    (
                        "upstream".to_owned(),
                        "https://forge.example/org/tool".to_owned(),
                    ),
                    (
                        "origin".to_owned(),
                        "https://forge.example/stranger/tool".to_owned(),
                    ),
                ]),
            },
        };
        assert_eq!(
            fork.remote_notes(),
            vec![
                "origin remote is https://forge.example/stranger/tool; registry says https://forge.example/ours/tool".to_owned(),
                "release remote absent; registry says https://forge.example/company/tool".to_owned(),
            ]
        );
    }

    #[test]
    fn release_is_not_compared_when_the_entry_has_none() {
        let registry_entry = entry(
            "https://forge.example/org/tool",
            "https://forge.example/ours/tool",
            None,
        );
        let fork = Fork {
            name: RepoName::new("tool"),
            upstream: registry_entry.upstream_name("tool"),
            entry: &registry_entry,
            checkout: Checkout {
                path: PathBuf::from("/checkout"),
                remotes: BTreeMap::from([(
                    "upstream".to_owned(),
                    "https://forge.example/org/tool".to_owned(),
                )]),
            },
        };
        assert_eq!(
            fork.remote_notes(),
            vec!["origin remote absent; registry says https://forge.example/ours/tool".to_owned()]
        );
    }

    #[test]
    fn a_release_write_is_refused_where_the_publish_remote_is_absent_or_another_repository() {
        /// A fork of `entry` whose checkout declares `remotes`.
        fn fork<'a>(entry: &'a RepoEntry, remotes: &[(&str, &str)]) -> Fork<'a> {
            Fork {
                name: RepoName::new("tool"),
                upstream: entry.upstream_name("tool"),
                entry,
                checkout: Checkout {
                    path: PathBuf::from("/checkout"),
                    remotes: remotes
                        .iter()
                        .map(|(name, url)| ((*name).to_owned(), (*url).to_owned()))
                        .collect(),
                },
            }
        }
        let split = entry(
            "https://forge.example/org/tool",
            "https://forge.example/ours/tool",
            Some("https://forge.example/company/tool"),
        );
        // The publish remote of an entry with a `release` of its own is
        // `release`, so a checkout without one is refused, whatever its
        // `origin` is.
        assert_eq!(
            fork(&split, &[("origin", "https://forge.example/stranger/tool")])
                .publish_remote_refusal()
                .as_deref(),
            Some(
                "this checkout has no release remote, the fork's publish remote, where every \
                 release write keeps its commit under refs/knives-kept/ before it is recorded, so \
                 nothing was written: run `git -C /checkout remote add release \
                 https://forge.example/company/tool`"
            )
        );
        // One that names another forge repository is refused, its user part
        // left out; another spelling of the same one is not.
        assert_eq!(
            fork(
                &split,
                &[("release", "https://token@forge.example/stranger/tool")]
            )
            .publish_remote_refusal()
            .as_deref(),
            Some(
                "this checkout's release remote is https://forge.example/stranger/tool, but \
                 repos.toml says tool's release is https://forge.example/company/tool; every \
                 release write keeps its commit on the fork's publish remote under \
                 refs/knives-kept/ before it is recorded, never in another repository, so \
                 nothing was written: run `git -C /checkout remote set-url release \
                 https://forge.example/company/tool`"
            )
        );
        assert_eq!(
            fork(&split, &[("release", "git@forge.example:company/tool.git")])
                .publish_remote_refusal(),
            None
        );
        // A path names no forge repository, so nothing tells it apart from
        // the registry's: it is never refused.
        let plain = entry(
            "https://forge.example/org/tool",
            "https://forge.example/ours/tool",
            None,
        );
        assert_eq!(
            fork(&plain, &[("origin", "/srv/mirrors/tool.git")]).publish_remote_refusal(),
            None
        );
    }

    #[test]
    fn workspace_root_defaults_to_the_checkout_parent() {
        let registry_entry = entry("u", "o", None);
        let fork = Fork {
            name: RepoName::new("tool"),
            upstream: registry_entry.upstream_name("tool"),
            entry: &registry_entry,
            checkout: Checkout {
                path: PathBuf::from("/forks/tool/default"),
                remotes: BTreeMap::new(),
            },
        };
        assert_eq!(fork.workspace_root(), Path::new("/forks/tool"));
        let mut with_workspaces = entry("u", "o", None);
        with_workspaces.workspaces = Some(PathBuf::from("/worktrees/tool"));
        let fork = Fork {
            entry: &with_workspaces,
            ..fork
        };
        assert_eq!(fork.workspace_root(), Path::new("/worktrees/tool"));
    }

    #[test]
    fn every_refusal_renders_its_exact_text() {
        let alpha = entry("u", "o", None);
        let registry = Registry {
            repos: BTreeMap::from([
                ("alpha".to_owned(), alpha.clone()),
                ("beta".to_owned(), alpha),
            ]),
            ..Registry::default()
        };
        assert_eq!(
            Unbound::NotInsideARepository.message(&registry),
            "not inside a repository; name a repo, or run this from inside one; known: alpha, beta"
        );
        assert_eq!(
            Unbound::NoUpstream {
                root: PathBuf::from("/r")
            }
            .message(&registry),
            "/r has no `upstream` remote, so it is not a managed fork; name a repo; known: alpha, beta"
        );
        assert_eq!(
            Unbound::Unregistered {
                root: PathBuf::from("/r"),
                upstream: "https://forge.example/o/t".to_owned()
            }
            .message(&registry),
            "/r forks https://forge.example/o/t, which is not in the registry; `knives register` prints the entry; known: alpha, beta"
        );
        assert_eq!(
            Unbound::GitOnly {
                root: PathBuf::from("/r")
            }
            .message(&registry),
            "/r is a git clone, not a jj checkout; fork commands need jj"
        );
        assert_eq!(
            Unbound::NotColocated {
                root: PathBuf::from("/r")
            }
            .message(&registry),
            "/r has a .jj but no .git; knives reads a checkout through git, so it must be \
             colocated"
        );
        assert_eq!(
            Unbound::Unreadable(BindError::RemotesUnreadable {
                root: PathBuf::from("/r"),
                detail: "boom".to_owned()
            })
            .message(&registry),
            "reading remotes of /r: boom"
        );
        let name = RepoName::new("tool");
        assert_eq!(
            Unresolved::Unknown.message(&name, &registry),
            "unknown repo tool; known: alpha, beta"
        );
        assert_eq!(
            Unresolved::Missing {
                home: PathBuf::from("/home/x"),
                problems: Vec::new(),
            }
            .message(&name, &registry),
            "no checkout of tool under /home/x"
        );
        assert_eq!(
            Unresolved::Duplicate {
                home: PathBuf::from("/home/x"),
                paths: vec![PathBuf::from("/home/x/a"), PathBuf::from("/home/x/b")],
                problems: Vec::new(),
            }
            .message(&name, &registry),
            "tool has 2 checkouts under /home/x: /home/x/a, /home/x/b; knives will not choose"
        );
        let entry = RepoEntry::new(
            "https://forge.example/o/new",
            "https://forge.example/me/new",
        );
        let disagreement = Disagreement {
            root: PathBuf::from("/r"),
            fork: RepoName::new("tool"),
            entry: &entry,
            remote: "https://forge.example/o/old".to_owned(),
        };
        let disagrees = "/r has tool's origin, but its upstream remote is \
                         https://forge.example/o/old and repos.toml says tool's upstream is \
                         https://forge.example/o/new; knives binds a checkout by its upstream, \
                         so it will not take this one for tool until they agree: run `git -C /r \
                         remote set-url upstream https://forge.example/o/new`, or set upstream = \
                         \"https://forge.example/o/old\" under [repos.tool] in repos.toml";
        assert_eq!(
            Unbound::Disagrees(disagreement.clone()).message(&registry),
            disagrees
        );
        assert_eq!(
            Unresolved::Disagrees {
                disagreements: vec![disagreement],
                problems: vec!["reading remotes of /home/x/broken: boom".to_owned()],
            }
            .message(&name, &registry),
            format!("{disagrees}; could not read: reading remotes of /home/x/broken: boom")
        );
    }

    #[test]
    fn a_refusal_carries_the_scan_problems_after_its_text() {
        // A checkout whose remotes could not be read may be the one the entry
        // wanted, so `resolve` names it rather than dropping it.
        let why = Unresolved::Missing {
            home: PathBuf::from("/home/x"),
            problems: vec![
                "reading remotes of /home/x/broken: boom".to_owned(),
                "cannot read /home/x/locked: denied".to_owned(),
            ],
        };
        assert_eq!(
            why.message(&RepoName::new("ghost"), &Registry::default()),
            "no checkout of ghost under /home/x; could not read: reading remotes of \
             /home/x/broken: boom; could not read: cannot read /home/x/locked: denied"
        );
        let twice = Unresolved::Duplicate {
            home: PathBuf::from("/home/x"),
            paths: vec![PathBuf::from("/home/x/a"), PathBuf::from("/home/x/b")],
            problems: vec!["reading remotes of /home/x/broken: boom".to_owned()],
        };
        assert_eq!(
            twice.message(&RepoName::new("twice"), &Registry::default()),
            "twice has 2 checkouts under /home/x: /home/x/a, /home/x/b; knives will not \
             choose; could not read: reading remotes of /home/x/broken: boom"
        );
    }
}
