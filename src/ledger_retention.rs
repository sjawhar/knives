//! Git reachability roots for the commits that release writes record, and
//! their publication.
//!
//! Each write a recording command records, a cut, an edit or an adopt, keeps
//! its commit under a ref of its own in the fork's checkout,
//! `refs/knives/{cuts,edits,adopts}/<full commit id>` ([`Namespace`]), and the
//! command pushes that ref to the fork's publish remote under the same name
//! before it appends the write's event ([`Publication::push`]), so no write
//! that the ledger records lives in one clone only. The publish remote
//! is where every clone of the fork fetches from, as `git notes` keeps its
//! notes under a ref namespace of its own that the tool pushes on purpose;
//! the ledger's own repository maps `refs/knives/*` to machine refs, and no
//! clone of the fork fetches from it.
//! Every recording command splits this into a local [`Publication::root`]
//! under the fork lock and a [`Publication::push`] without it: the cuts,
//! `cut --at`, a fixed branch's record, `--corrects`, `adopt`, the
//! membership edits, and `release rebase` with its drop of landed members.
//! Their second locked pass rechecks the write before any bookmark moves or
//! event is appended.
//!
//! knives' own fetch of the fork takes those refs back from the publish
//! remote ([`crate::jj::fetch_all`]): into a staging namespace of their own
//! ([`published_refspecs`]), never into `refs/knives/` itself, and then each
//! local root is made from its staged copy with the create-only update a
//! write's own root is made with ([`take_published`]), so a local root at
//! another commit is reported and kept, never overwritten.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::Serialize;

use crate::bind;
use crate::ids::CommitId;
use crate::ledger::{Entry, Ledger};
use crate::ref_lock;
use crate::remote_url::{same_remote, without_userinfo};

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
    /// Every namespace, in the order a fetch takes them ([`published_refspecs`]).
    const ALL: [Self; 3] = [Self::Cuts, Self::Edits, Self::Adopts];

    /// The namespace whose component of the ref is `component`, if any.
    fn named(component: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|namespace| namespace.as_str() == component)
    }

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
    if !entry.kind.is_event() {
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

/// One published write at one checkout and remote. The ref names its full
/// commit id, so one key identifies one write at one commit.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PublishedWrite {
    checkout: PathBuf,
    remote: String,
    reference: String,
}

impl PublishedWrite {
    /// The key shared by the publication and the recording check.
    fn new(checkout: &Path, remote: &str, namespace: Namespace, anchor: &str) -> Self {
        Self {
            checkout: checkout.to_path_buf(),
            remote: remote.to_owned(),
            reference: reference(namespace, anchor),
        }
    }
}

/// Every write this process published ([`Publication::push`]).
static PUBLISHED: Mutex<BTreeSet<PublishedWrite>> = Mutex::new(BTreeSet::new());

/// [`PUBLISHED`], held. A writer that panicked holding it left a whole set
/// behind, since each change is one insertion, so a poisoned lock is taken
/// as it is.
fn published() -> MutexGuard<'static, BTreeSet<PublishedWrite>> {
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
    /// the fork's checkout and the selected series' publish remote. The checkout
    /// must declare that Git remote. A failed push records nothing.
    pub fn of(fork: &'a crate::bind::Fork<'_>, namespace: Namespace) -> Self {
        Self {
            checkout: &fork.checkout.path,
            remote: fork.entry.publish_remote(),
            namespace,
        }
    }

    /// Make the local root of `commit`, a write of this publication's
    /// namespace, under the fork's lock, as [`backfill`] makes one,
    /// create-only ([`retain`]). This needs only the stored object, not a
    /// visible commit or a published operation. A checkout that is not a git
    /// repository, a commit it does not hold, and a local root at another
    /// commit are a [`PublishError::Retain`].
    pub fn root(&self, commit: &CommitId) -> Result<(), PublishError> {
        let anchor = commit.as_str();
        if !retain(self.checkout, self.namespace, anchor).map_err(PublishError::Retain)? {
            return Err(PublishError::Retain(absent(anchor)));
        }
        Ok(())
    }

    /// Push the rooted write `commit` to the publish remote under the same
    /// name, never forced ([`crate::ledger_git::push_ref`]), with no fork
    /// lock held. A remote that already holds the ref at that commit takes
    /// the push as a success. So does one that another writer's push of the
    /// same write reached while this push was in flight: the remote refuses
    /// this push's creation of the ref, which it holds already (`reference
    /// already exists`), and a read of the remote's ref then finds it at
    /// the commit ([`Self::holds`]). A remote that holds the ref at another
    /// commit, refuses the push, or cannot be reached is a
    /// [`PublishError::Refused`].
    ///
    /// Before the push, the remote's fetch URL and push URLs are read as git
    /// expands them ([`crate::ledger_git::remote_urls`]). A push URL that
    /// names another repository than the fetch URL ([`same_remote`]) would
    /// keep the write where no clone that fetches from the remote finds it,
    /// so it is a [`PublishError::PushesElsewhere`], and URLs git cannot
    /// read, as in a checkout with no remote of that name, are a
    /// [`PublishError::UrlsUnread`]; either way nothing is pushed.
    ///
    /// The write is then one this process published, which the writer asks
    /// before it appends the event that records it ([`before_record`]), and a
    /// second push of it pushes nothing. Every recording command pushes a
    /// write before any operation that moves a bookmark to it is committed,
    /// so a refusal leaves every bookmark where it was.
    pub fn push(&self, commit: &CommitId) -> Result<(), PublishError> {
        let anchor = commit.as_str();
        let key = PublishedWrite::new(self.checkout, self.remote, self.namespace, anchor);
        if published().contains(&key) {
            return Ok(());
        }
        self.pushes_where_it_fetches(commit)?;
        crate::ledger_git::push_ref(self.checkout, self.remote, &key.reference)
            .or_else(|answer| {
                if self.holds(&key.reference, anchor) {
                    Ok(())
                } else {
                    Err(answer)
                }
            })
            .map_err(|answer| PublishError::Refused {
                commit: commit.clone(),
                remote: self.remote.to_owned(),
                reference: key.reference.clone(),
                answer,
            })?;
        published().insert(key);
        Ok(())
    }

    /// Whether the publish remote holds `reference` at `anchor` now
    /// ([`crate::ledger_git::remote_ref`]). A remote that cannot be read
    /// holds nothing here, so its refusal stands.
    fn holds(&self, reference: &str, anchor: &str) -> bool {
        crate::ledger_git::remote_ref(self.checkout, self.remote, reference)
            .is_ok_and(|held| held.as_deref() == Some(anchor))
    }

    /// `Ok` where every URL git pushes the publish remote to names the
    /// repository its fetch URL names ([`crate::ledger_git::remote_urls`],
    /// [`same_remote`]), so a push of `commit` lands where every clone that
    /// fetches from the remote finds it; otherwise the refusal of `commit`.
    fn pushes_where_it_fetches(&self, commit: &CommitId) -> Result<(), PublishError> {
        let read = crate::ledger_git::remote_urls(self.checkout, self.remote);
        let urls = read.map_err(|error| PublishError::UrlsUnread {
            commit: commit.clone(),
            remote: self.remote.to_owned(),
            answer: error.to_string(),
        })?;
        let (fetch, push) = (urls.fetch, urls.push);
        if push.iter().all(|url| same_remote(url, &fetch)) {
            return Ok(());
        }
        Err(PublishError::PushesElsewhere {
            commit: commit.clone(),
            remote: self.remote.to_owned(),
            fetch,
            push,
        })
    }
}

/// Why a write was not published ([`Publication::root`],
/// [`Publication::push`]), and so not recorded.
///
/// Its text says what the refusal left: no event, and every bookmark where
/// it was before the command, as each recording command publishes a write
/// before it moves a bookmark to it.
#[derive(Debug)]
pub enum PublishError {
    /// The write's local root could not be made ([`retain`]).
    Retain(String),
    /// The publish remote's fetch URL and push URLs could not be read
    /// ([`crate::ledger_git::remote_urls`]), so nothing was pushed.
    UrlsUnread {
        commit: CommitId,
        remote: String,
        /// What git said, in its own words.
        answer: String,
    },
    /// A push URL of the publish remote names another repository than its
    /// fetch URL, so nothing was pushed: the write would be kept where no
    /// clone that fetches from the remote finds it.
    PushesElsewhere {
        commit: CommitId,
        remote: String,
        /// The URL a fetch of the remote reads, as git expands it.
        fetch: String,
        /// Every URL a push to the remote writes, as git expands them.
        push: Vec<String>,
    },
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
    /// What went wrong: why the local root could not be made; or the
    /// write's commit and the remote, with why its URLs could not be read,
    /// with each URL it fetches from and pushes to, or with the ref and
    /// git's answer to its push. Each URL is shown without its userinfo
    /// ([`without_userinfo`]), where a session's URL rules can put a token.
    fn facts(&self) -> String {
        match self {
            Self::Retain(why) => why.clone(),
            Self::UrlsUnread {
                commit,
                remote,
                answer,
            } => format!(
                "the write {commit} was not published to {remote}: its fetch and push URLs could \
                 not be read, so nothing was pushed: {answer}"
            ),
            Self::PushesElsewhere {
                commit,
                remote,
                fetch,
                push,
            } => format!(
                "the write {commit} was not published to {remote}: {remote} fetches from {} and \
                 pushes to {}, and a push URL that names another repository than its fetch URL \
                 ({}) would keep the write where no clone that fetches from {remote} finds it, so \
                 nothing was pushed",
                without_userinfo(fetch),
                shown(push.iter()),
                shown(push.iter().filter(|url| !same_remote(url, fetch)))
            ),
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

/// `urls`, each without its userinfo ([`without_userinfo`]), joined by `, `.
fn shown<'u>(urls: impl Iterator<Item = &'u String>) -> String {
    urls.map(|url| without_userinfo(url))
        .collect::<Vec<_>>()
        .join(", ")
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
            Self::UrlsUnread { remote, .. } => write!(
                f,
                "{facts}; no event was appended, and every bookmark is where it was before this \
                 command, so the same command makes the write again once git reads the URLs of \
                 {remote}"
            ),
            Self::PushesElsewhere { remote, .. } => write!(
                f,
                "{facts}; no event was appended, and every bookmark is where it was before this \
                 command, so the same command makes the write again once every push URL of \
                 {remote} names the repository its fetch URL names"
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
/// published to `remote` under that ref ([`Publication::push`]).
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
    let key = PublishedWrite::new(checkout, remote, namespace, anchor);
    if !published().contains(&key) {
        return Err(format!(
            "cannot record the write {anchor}: it was not published to {remote} as {} before \
             its event, as every recording command publishes its write; nothing was appended",
            key.reference
        ));
    }
    Ok(())
}

/// Where knives' fetch stages the writes `remote`, the fork's publish remote,
/// keeps: `refs/knives-fetched/<remote>/<namespace>/<full commit id>`. git
/// takes any update of a ref outside `refs/heads` and `refs/tags`, by a
/// refspec without `+` too (git-fetch(1), "Refspec"), so a fetch straight
/// into `refs/knives/` would overwrite a local root at another commit; each
/// local root is made from its staged copy instead ([`take_published`]). jj
/// imports no ref under it: it imports `refs/heads`, `refs/tags` and the
/// remote-tracking refs.
fn staging(remote: &str) -> String {
    format!("refs/knives-fetched/{remote}/")
}

/// The refspecs with which knives' fetch takes the writes `remote` keeps:
/// each namespace's refs into its staged copy ([`staging`]), forced, since a
/// staged copy only mirrors the remote.
pub(crate) fn published_refspecs(remote: &str) -> Vec<String> {
    let staging = staging(remote);
    Namespace::ALL
        .iter()
        .map(|namespace| {
            let namespace = namespace.as_str();
            format!("+refs/knives/{namespace}/*:{staging}{namespace}/*")
        })
        .collect()
}

/// What knives' fetch took of the writes a publish remote keeps
/// ([`take_published`]).
#[derive(Debug)]
pub(crate) struct Taken {
    /// The commit of each local root, `refs/knives/{cuts,edits,adopts}/*`,
    /// that the checkout holds now, each once: what knives makes readable
    /// ([`crate::jj::fetch_all`]).
    pub(crate) roots: Vec<CommitId>,
    /// One line for each staged write that was not taken: a local root at
    /// another commit than the remote's, which is kept, never overwritten,
    /// named with both commits and the remote; or a ref of the remote that
    /// is not at the commit its name names.
    pub(crate) reports: Vec<String>,
}

/// Make the local root of each write staged from `remote` ([`staging`]),
/// with the create-only update that makes a write's own root ([`retain`],
/// [`create_root`]): a root already at the remote's commit stays as it is,
/// and one at another commit is kept and reported. A staged ref is taken
/// only where it is at the commit its name names, as each recording command
/// roots one ([`Publication::root`]); any other is reported and left.
/// Staged refs and local roots are read in one listing. A plain root needs
/// no update process when it already exists. Missing or symbolic roots
/// still use the create-only check, which never overwrites a concurrent
/// creator or a dangling symref. The listed roots and those made now give
/// the commits knives reads.
pub(crate) fn take_published(checkout: &Path, remote: &str) -> Result<Taken, String> {
    let staging = staging(remote);
    let namespaces = Namespace::ALL.map(|namespace| reference(namespace, ""));
    let patterns: Vec<&str> = std::iter::once(staging.as_str())
        .chain(namespaces.iter().map(String::as_str))
        .collect();
    let listed = listed_refs(checkout, &patterns, &staging)?;
    let local: BTreeMap<&str, &Listed> = listed
        .iter()
        .filter(|root| !root.name.starts_with(&staging))
        .map(|root| (root.name.as_str(), root))
        .collect();
    let mut roots: BTreeSet<String> = local
        .values()
        .filter(|root| root.kind == "commit")
        .map(|root| root.id.clone())
        .collect();
    let mut reports = Vec::new();
    for staged in listed.iter().filter(|root| root.name.starts_with(&staging)) {
        let Some((namespace, anchor)) = staged
            .name
            .strip_prefix(&staging)
            .and_then(|name| name.split_once('/'))
            .and_then(|(component, anchor)| Some((Namespace::named(component)?, anchor)))
        else {
            continue;
        };
        let reference = reference(namespace, anchor);
        let commit = staged.id.as_str();
        if staged.kind != "commit" || anchor != commit {
            reports.push(format!(
                "{remote}'s {reference} is at {commit}, not at the commit its name names, so it \
                 was not taken"
            ));
            continue;
        }
        let held = match local.get(reference.as_str()) {
            Some(root) if root.symref.is_empty() && root.id == anchor => continue,
            Some(root) if root.symref.is_empty() => Root::Kept {
                at: Some(root.id.clone()),
                answer: String::new(),
            },
            _ => create_root(checkout, &reference, anchor)
                .map_err(|why| format!("cannot take {remote}'s {reference}: {why}"))?,
        };
        match held {
            Root::Holds => {
                roots.insert(anchor.to_owned());
            }
            Root::Kept { at: Some(at), .. } => reports.push(format!(
                "{reference} is at {at} here and at {commit} on {remote}: the local root was \
                 kept, not overwritten"
            )),
            Root::Kept { at: None, answer } => {
                return Err(format!("cannot take {remote}'s {reference}: {answer}"));
            }
        }
    }
    Ok(Taken {
        roots: roots.into_iter().map(CommitId::new).collect(),
        reports,
    })
}

/// One ref as `git for-each-ref` lists it ([`listed_refs`]).
struct Listed {
    name: String,
    /// The type of the object it names: `commit` for a write's root.
    kind: String,
    /// The full id of that object.
    id: String,
    /// Its symbolic target, empty for a plain ref. A symbolic local root
    /// must still pass through [`create_root`], which refuses it.
    symref: String,
}

/// Every ref of the checkout under `patterns`, as `git for-each-ref` lists
/// them. A ref name holds no tab, which git forbids with every other control
/// character, so the fields split on it.
fn listed_refs(checkout: &Path, patterns: &[&str], shown: &str) -> Result<Vec<Listed>, String> {
    let listed = bind::git(checkout)
        .args([
            "for-each-ref",
            "--format=%(refname)%09%(objecttype)%09%(objectname)%09%(symref)",
        ])
        .args(patterns)
        .output()
        .map_err(|error| format!("cannot list {shown}: {error}"))?;
    if !listed.status.success() {
        return Err(format!(
            "cannot list {shown}: {}",
            String::from_utf8_lossy(&listed.stderr).trim()
        ));
    }
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .map(|line| {
            let mut fields = line.splitn(4, '\t');
            match (fields.next(), fields.next(), fields.next(), fields.next()) {
                (Some(name), Some(kind), Some(id), Some(symref)) => Ok(Listed {
                    name: name.to_owned(),
                    kind: kind.to_owned(),
                    id: id.to_owned(),
                    symref: symref.to_owned(),
                }),
                _ => Err(format!("cannot read git's listing of {shown}: {line:?}")),
            }
        })
        .collect()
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

/// Create only: another value in this namespace is an error, never overwritten
/// ([`create_root`]). Concurrent creators of the same root are harmless; no
/// GC setting is changed.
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
    match create_root(checkout, &reference, anchor) {
        Ok(Root::Holds) => Ok(true),
        Ok(Root::Kept { answer: why, .. }) | Err(why) => {
            Err(format!("cannot retain release anchor {anchor}: {why}"))
        }
    }
}

/// Where a create-only update left a local root ([`create_root`]).
enum Root {
    /// It holds the commit: made now, or already there.
    Holds,
    /// It was there at another value, which it keeps: the commit it holds,
    /// where it is a plain ref that git names one for, and git's answer to
    /// the update.
    Kept { at: Option<String>, answer: String },
}

/// Create `reference` at `commit`, create only (`git update-ref --no-deref
/// <ref> <commit> ""`): a ref already at another value is kept, never
/// overwritten. Concurrent creators of the same root are harmless; no GC
/// setting is changed. `Err` where `reference` is symbolic, a dangling
/// symref included, or cannot be read.
fn create_root(checkout: &Path, reference: &str, commit: &str) -> Result<Root, String> {
    // Git's must-not-exist old value follows a dangling symref, even with
    // --no-deref. Reject that existing ref before attempting create-only CAS.
    let symbolic = bind::git(checkout)
        .args(["symbolic-ref", "--quiet", reference])
        .output()
        .map_err(|error| format!("cannot read {reference}: {error}"))?;
    if symbolic.status.code() != Some(1) {
        return Err(format!("{reference} is symbolic or unreadable"));
    }
    let mut update = bind::git(checkout);
    ref_lock::git_messages_in_english(&mut update);
    let created = update
        .args(["update-ref", "--no-deref", reference, commit, ""])
        .output()
        .map_err(|error| error.to_string())?;
    if created.status.success() {
        return Ok(Root::Holds);
    }
    let existing = bind::git(checkout)
        .args([
            "for-each-ref",
            "--format=%(objectname)%09%(symref)%09%(refname)",
            reference,
        ])
        .output()
        .map_err(|error| format!("cannot read {reference}: {error}"))?;
    let existing_text = String::from_utf8_lossy(&existing.stdout);
    let mut fields = existing_text.trim_end_matches('\n').split('\t');
    let (at, symref, name) = (fields.next(), fields.next(), fields.next());
    let plain = existing.status.success()
        && symref == Some("")
        && name == Some(reference)
        && fields.next().is_none();
    if plain && at == Some(commit) {
        return Ok(Root::Holds);
    }
    let mut answer = String::from_utf8_lossy(&created.stderr).trim().to_owned();
    ref_lock::append_from_stderr(&mut answer, || {
        ref_lock::common_dir(&mut bind::git(checkout))
    });
    Ok(Root::Kept {
        at: at.filter(|_| plain).map(str::to_owned),
        answer,
    })
}
