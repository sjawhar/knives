//! Git reachability roots for the commits that release writes record, and
//! their publication.
//!
//! Each write a recording command records, a cut, an edit or an adopt, keeps
//! its commit under a ref of its own in the fork's checkout,
//! `refs/knives/{cuts,edits,adopts}/<full commit id>` ([`Namespace`]), and the
//! command pushes that ref to the fork's publish remote under the same name
//! before it appends the write's event ([`Publication::publish`]), so no
//! write that the ledger records lives in one clone only. The publish remote
//! is where every clone of the fork fetches from, as `git notes` keeps its
//! notes under a ref namespace of its own that the tool pushes on purpose;
//! the ledger's own repository maps `refs/knives/*` to machine refs, and no
//! clone of the fork fetches from it.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::Serialize;

use crate::bind;
use crate::ids::CommitId;
use crate::ledger::{Entry, Kind, Ledger};

/// One fork's local backfill. An absent object is reported, not reconstructed.
#[derive(Debug, Serialize)]
pub struct Report {
    pub retained: usize,
    pub absent: Vec<String>,
    pub problems: Vec<String>,
}

/// The namespace under `refs/knives/` of one write's ref: the kind of write
/// its event records ([`release_anchor`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Namespace {
    /// A cut event (`cut <release> as …`), of every kind: a cut knives
    /// composed, a `cut --at` record of a release cut outside knives, and a
    /// fixed branch's record of its publish remote's commit.
    Cuts,
    /// An edit event (`edited <release> as …`) that no adopt wrote:
    /// `include`, `drop`, `advance`, `rebase`, and the drop of landed members
    /// after a rebase.
    Edits,
    /// An adopt event: an edit event whose delta begins `adopted:`.
    Adopts,
}

impl Namespace {
    /// The namespace's component of the ref: `cuts`, `edits` or `adopts`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cuts => "cuts",
            Self::Edits => "edits",
            Self::Adopts => "adopts",
        }
    }
}

/// The ref that keeps `anchor`, a write of `namespace`:
/// `refs/knives/<namespace>/<anchor>`.
fn reference(namespace: Namespace, anchor: &str) -> String {
    format!("refs/knives/{}/{anchor}", namespace.as_str())
}

/// The namespace and recorded commit of an event that records a release
/// write, including older text-only events: a cut event, an adopt event, or
/// any other edit event in the shape `edited <release> as <commit> … with N
/// parent(s): <delta>`. `None` for every other entry: a note, and an event
/// that records no write, such as a withdrawal, which names no new commit.
fn release_anchor(entry: &Entry) -> Option<(Namespace, &str)> {
    if entry.kind != Kind::Event {
        return None;
    }
    let subject = entry.subject.as_deref()?;
    let namespace = if entry
        .text
        .strip_prefix("cut ")
        .and_then(|text| text.strip_prefix(subject))
        .is_some_and(|text| text.starts_with(" as "))
    {
        Namespace::Cuts
    } else {
        let delta = entry
            .text
            .strip_prefix("edited ")?
            .strip_prefix(subject)?
            .strip_prefix(" as ")?
            .split_once(" parent(s): ")?
            .1;
        if delta.starts_with("adopted:") {
            Namespace::Adopts
        } else {
            Namespace::Edits
        }
    };
    let anchor = entry
        .evidence
        .first()
        .map(String::as_str)
        .or(entry.anchor.as_deref())?;
    Some((namespace, anchor))
}

/// Every write this process published ([`Publication::publish`]): its
/// checkout, the remote and the ref. A ref names its full commit id, so
/// one entry is one write at one commit.
static PUBLISHED: Mutex<BTreeSet<(PathBuf, String, String)>> = Mutex::new(BTreeSet::new());

/// [`PUBLISHED`], held. A writer that panicked holding it left a whole set
/// behind, since each change is one insertion, so a poisoned lock is taken
/// as it is.
fn published() -> MutexGuard<'static, BTreeSet<(PathBuf, String, String)>> {
    PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a recording command publishes the writes it records.
///
/// That is the fork's checkout, its publish remote
/// ([`crate::config::RepoEntry::publish_remote`]) and the namespace of the
/// writes ([`Namespace`]). The writer the command records with publishes to
/// the same remote, and appends no event of a write that was not published
/// there ([`crate::ledger::Scribe::publishing_to`]).
#[derive(Debug, Clone, Copy)]
pub struct Publication<'a> {
    checkout: &'a Path,
    remote: &'a str,
    namespace: Namespace,
}

impl<'a> Publication<'a> {
    /// Where a command acting on `fork` publishes its writes of `namespace`:
    /// the fork's checkout and its publish remote, `release` where the entry
    /// has its own release remote, else `origin`. The checkout must be a git
    /// repository with a remote of that name: a publish then fails, naming
    /// what git said, and the command records nothing.
    pub fn of(fork: &'a crate::bind::Fork<'_>, namespace: Namespace) -> Self {
        Self {
            checkout: &fork.checkout.path,
            remote: fork.entry.publish_remote(),
            namespace,
        }
    }

    /// Publish `commit`, a write of this publication's namespace: make its
    /// local root as [`backfill`] makes one, create-only ([`retain`]), then
    /// push that ref to the publish remote under the same name, never forced
    /// ([`crate::ledger_git::push_ref`]). A remote that already holds the ref
    /// at that commit takes the push as a success; one that holds it at
    /// another commit, refuses it, or cannot be reached is a
    /// [`PublishError::Refused`], as is a checkout with no remote of that
    /// name. A checkout that is not a git repository, a commit it does not
    /// hold, and a local root at another commit are a
    /// [`PublishError::Retain`].
    ///
    /// The write is then one this process published, which the writer asks
    /// before it appends the event that records it ([`before_record`]), and a
    /// second publish of it pushes nothing. Every recording command publishes
    /// a write before the operation that moves a bookmark to it is committed,
    /// so a refusal leaves every bookmark where it was.
    pub fn publish(&self, commit: &CommitId) -> Result<(), PublishError> {
        let anchor = commit.as_str();
        let reference = reference(self.namespace, anchor);
        let key = (
            self.checkout.to_path_buf(),
            self.remote.to_owned(),
            reference,
        );
        if published().contains(&key) {
            return Ok(());
        }
        if !retain(self.checkout, self.namespace, anchor).map_err(PublishError::Retain)? {
            return Err(PublishError::Retain(absent(anchor)));
        }
        crate::ledger_git::push_ref(self.checkout, self.remote, &key.2).map_err(|answer| {
            PublishError::Refused {
                commit: commit.clone(),
                remote: self.remote.to_owned(),
                reference: key.2.clone(),
                answer,
            }
        })?;
        published().insert(key);
        Ok(())
    }
}

/// Why a write was not published ([`Publication::publish`]), and so not
/// recorded.
///
/// Its text says what the refusal left: no event, and every bookmark where
/// it was before the command, as each recording command publishes a write
/// before it moves a bookmark to it; [`Self::facts`] is the text without
/// that, for a command that says what it left itself.
#[derive(Debug)]
pub enum PublishError {
    /// The write's local root could not be made ([`retain`]).
    Retain(String),
    /// The publish remote did not take the push of the write's ref.
    Refused {
        commit: CommitId,
        remote: String,
        reference: String,
        /// What git said, in its own words ([`crate::ledger_git::push_ref`]).
        answer: String,
    },
}

impl PublishError {
    /// What went wrong: why the local root could not be made, or the write's
    /// commit, the remote, the ref and git's answer.
    pub fn facts(&self) -> String {
        match self {
            Self::Retain(why) => why.clone(),
            Self::Refused {
                commit,
                remote,
                reference,
                answer,
            } => format!(
                "the write {commit} was not published to {remote}: `git push {remote} \
                 {reference}:{reference}` answered: {answer}"
            ),
        }
    }
}

impl std::fmt::Display for PublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let facts = self.facts();
        match self {
            Self::Retain(_) => write!(
                f,
                "{facts}; no event was appended, and every bookmark is where it was before this \
                 command"
            ),
            Self::Refused { remote, .. } => write!(
                f,
                "{facts}; no event was appended, and every bookmark is where it was before this \
                 command, so the same command makes the write again once {remote} takes the push"
            ),
        }
    }
}

impl std::error::Error for PublishError {}

/// Why a write could not be kept: its commit is not in the checkout.
fn absent(anchor: &str) -> String {
    format!("cannot retain release anchor {anchor}: its commit is absent")
}

/// Before a writer that publishes to `remote` appends `entry`: where the
/// entry records a release write ([`release_anchor`]), the write's local
/// root must hold ([`retain`]) and the write must be one this process
/// published to `remote` under that ref ([`Publication::publish`]).
/// Otherwise nothing is appended: a failed ref write or a write no command
/// published must not leave a durable record claiming that its commit was
/// recorded, and kept where every clone can fetch it.
pub(crate) fn before_record(checkout: &Path, remote: &str, entry: &Entry) -> Result<(), String> {
    let Some((namespace, anchor)) = release_anchor(entry) else {
        return Ok(());
    };
    if !retain(checkout, namespace, anchor)? {
        return Err(absent(anchor));
    }
    let reference = reference(namespace, anchor);
    let key = (checkout.to_path_buf(), remote.to_owned(), reference);
    if !published().contains(&key) {
        return Err(format!(
            "cannot record the write {anchor}: it was not published to {remote} as {} before \
             its event, as every recording command publishes its write; nothing was appended",
            key.2
        ));
    }
    Ok(())
}

/// Backfill every distinct cut, edit and adopt anchor, without changing
/// entries, release refs, Jujutsu visibility, or the cut's preservation
/// decisions. It keeps local roots only, and pushes nothing.
pub fn backfill(checkout: &Path, ledger: &Ledger) -> Result<Report, crate::ledger::LedgerError> {
    let read = ledger.read()?;
    let mut report = Report {
        retained: 0,
        absent: Vec::new(),
        problems: read.problems.iter().map(ToString::to_string).collect(),
    };
    let anchors: BTreeSet<(Namespace, &str)> =
        read.entries.iter().filter_map(release_anchor).collect();
    for (namespace, anchor) in anchors {
        match retain(checkout, namespace, anchor) {
            Ok(true) => report.retained += 1,
            Ok(false) => report.absent.push(anchor.to_owned()),
            Err(cause) => report.problems.push(cause),
        }
    }
    Ok(report)
}

/// Create only: another value in this namespace is an error, never overwritten.
/// Concurrent creators of the same root are harmless; no GC setting is changed.
fn retain(checkout: &Path, namespace: Namespace, anchor: &str) -> Result<bool, String> {
    if !matches!(anchor.len(), 40 | 64) || !anchor.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "cannot retain release anchor: {anchor:?} is not a full commit id"
        ));
    }
    let mut reader = bind::git(checkout)
        .arg("cat-file")
        .arg("--batch-check=%(objecttype)")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot read release anchor {anchor}: {error}"))?;
    let written = reader
        .stdin
        .take()
        .ok_or_else(|| "missing Git input pipe".to_owned())
        .and_then(|mut input| {
            input
                .write_all(anchor.as_bytes())
                .and_then(|()| input.write_all(b"\n"))
                .map_err(|error| format!("cannot read release anchor {anchor}: {error}"))
        });
    let object = reader
        .wait_with_output()
        .map_err(|error| format!("cannot read release anchor {anchor}: {error}"))?;
    written?;
    if !object.status.success() {
        return Err(format!(
            "cannot read release anchor {anchor}: {}",
            String::from_utf8_lossy(&object.stderr).trim()
        ));
    }
    if object.stdout.strip_suffix(b" missing\n") == Some(anchor.as_bytes()) {
        return Ok(false);
    }
    if object.stdout != b"commit\n" {
        return Err(format!(
            "cannot retain release anchor {anchor}: object is not a commit"
        ));
    }
    let reference = reference(namespace, anchor);
    // Git's must-not-exist old value follows a dangling symref, even with
    // --no-deref. Reject that existing ref before attempting create-only CAS.
    let symbolic = bind::git(checkout)
        .args(["symbolic-ref", "--quiet", &reference])
        .output()
        .map_err(|error| format!("cannot read {reference}: {error}"))?;
    if symbolic.status.code() != Some(1) {
        return Err(format!(
            "cannot retain release anchor {anchor}: {reference} is symbolic or unreadable"
        ));
    }
    let created = bind::git(checkout)
        .args(["update-ref", "--no-deref", &reference, anchor, ""])
        .output()
        .map_err(|error| format!("cannot retain release anchor {anchor}: {error}"))?;
    if created.status.success() {
        return Ok(true);
    }
    let existing = bind::git(checkout)
        .args([
            "for-each-ref",
            "--format=%(objectname)%09%(symref)%09%(refname)",
            &reference,
        ])
        .output()
        .map_err(|error| format!("cannot read {reference}: {error}"))?;
    let existing_text = String::from_utf8_lossy(&existing.stdout);
    let mut fields = existing_text.trim_end_matches('\n').split('\t');
    if existing.status.success()
        && fields.next() == Some(anchor)
        && fields.next() == Some("")
        && fields.next() == Some(reference.as_str())
        && fields.next().is_none()
    {
        return Ok(true);
    }
    Err(format!(
        "cannot retain release anchor {anchor}: {}",
        String::from_utf8_lossy(&created.stderr).trim()
    ))
}
