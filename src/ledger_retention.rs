//! Git reachability roots for commits recorded by release cuts, edits and
//! adopts: in the checkout, and on the fork's publish remote.
//!
//! Before a release write's ledger event is appended, its commit is kept
//! under `refs/knives/<namespace>/<commit>` in the checkout ([`local_ref`]),
//! so Git's garbage collection keeps it, and, for a release command, pushed
//! to the fork's publish remote as `refs/knives-kept/<namespace>/<commit>`
//! ([`kept_ref`]), so a clone of the fork that never made the write can
//! fetch it ([`fetch_kept`]). A ledger event travels to every machine that
//! shares the ledger; without the push, the commit it names stayed on the
//! one clone that made it, and a cut on any other clone could not read that
//! write. Nothing else moves on the remote: no branch, no tag, no release
//! name.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::Serialize;

use crate::bind;
use crate::ids::CommitId;
use crate::ledger::{Entry, Kind, Ledger};

/// Where the checkout keeps a recorded write's commit ([`local_ref`]).
const LOCAL: &str = "refs/knives/";

/// Where the fork's publish remote keeps a recorded write's commit
/// ([`kept_ref`]).
///
/// Outside `refs/heads/` and `refs/tags/`, which are all that a fetch of the
/// fork's branches and tags takes (`jj git fetch`, a consumer's lock
/// resolution), so the release's consumers never see it. Outside
/// `refs/knives/` too, where a shared ledger's repository keeps each
/// machine's ref and every ledger fetch reads one machine's entries from
/// each: a fork whose ledger is its own repository reads none of these as a
/// machine's.
const KEPT: &str = "refs/knives-kept/";

/// The namespace a cut's commit is kept under.
pub(crate) const CUTS: &str = "cuts";
/// The namespace an edit's commit is kept under: an `include`, `drop`,
/// `advance` or `rebase`.
pub(crate) const EDITS: &str = "edits";
/// The namespace an `adopt`'s commit is kept under.
const ADOPTS: &str = "adopts";

/// Every namespace a recorded write's commit is kept under, each one that
/// [`release_anchor`] gives.
const NAMESPACES: [&str; 3] = [CUTS, EDITS, ADOPTS];

/// How long one push of a kept commit, or one ask or fetch of kept
/// commits, may run before it is ended.
///
/// Not the ledger's minute ([`crate::ledger_git`]): these move fork objects,
/// not a machine's small tree of small files. A push sends the write's
/// commit and every member commit the remote lacks, which for a first write
/// to a newly split `release` remote is the fork's history. A transfer that
/// stalls still fails within seconds, by git's low-speed limit; this ends
/// one that keeps moving too slowly to finish, or a remote that takes the
/// connection and never answers.
const KEPT_DEADLINE: Duration = Duration::from_secs(10 * 60);

/// `refs/knives/<namespace>/<commit>`: the checkout's ref of a recorded
/// write's commit ([`LOCAL`]), which [`retain`] makes.
fn local_ref(namespace: &str, commit: &str) -> String {
    format!("{LOCAL}{namespace}/{commit}")
}

/// `refs/knives-kept/<namespace>/<commit>`: the publish remote's ref of a
/// recorded write's commit ([`KEPT`]), which [`keep_on`] pushes.
fn kept_ref(namespace: &str, commit: &str) -> String {
    format!("{KEPT}{namespace}/{commit}")
}

/// One fork's local backfill. An absent object is reported, not reconstructed.
#[derive(Debug, Serialize)]
pub struct Report {
    pub retained: usize,
    pub absent: Vec<String>,
    pub problems: Vec<String>,
}

/// A release write's event as retention reads it ([`release_anchor`]).
struct Anchor<'a> {
    /// [`CUTS`], [`EDITS`] or [`ADOPTS`].
    namespace: &'static str,
    /// The release the write is of: the event's subject.
    release: &'a str,
    /// The write's full commit id, as the event records it.
    commit: &'a str,
}

/// The retention namespace and recorded commit of a release write's event,
/// including older text-only events: [`CUTS`] for a cut event, [`ADOPTS`]
/// for an edit event whose delta begins `adopted:`, and [`EDITS`] for every
/// other edit event, an `include`, `drop`, `advance` or `rebase`.
fn release_anchor(entry: &Entry) -> Option<Anchor<'_>> {
    if entry.kind != Kind::Event {
        return None;
    }
    let release = entry.subject.as_deref()?;
    let namespace = if entry
        .text
        .strip_prefix("cut ")
        .and_then(|text| text.strip_prefix(release))
        .is_some_and(|text| text.starts_with(" as "))
    {
        CUTS
    } else {
        let delta = entry
            .text
            .strip_prefix("edited ")?
            .strip_prefix(release)?
            .strip_prefix(" as ")?
            .split_once(" parent(s): ")?
            .1;
        if delta.starts_with("adopted:") {
            ADOPTS
        } else {
            EDITS
        }
    };
    let commit = entry
        .evidence
        .first()
        .map(String::as_str)
        .or(entry.anchor.as_deref())?;
    Some(Anchor {
        namespace,
        release,
        commit,
    })
}

/// Proof that one exact write was retained before its jj operation was
/// published. Its private fields prevent a caller from skipping a push
/// without first completing one through [`before_publish`].
#[derive(Debug)]
pub struct KeptWrite {
    checkout: PathBuf,
    remote: String,
    namespace: &'static str,
    commit: String,
}

/// Keep the rebuilt commit before publishing its release operation.
///
/// The commit already exists in Git's object store, but the transaction's
/// bookmark moves and abandonments are not published yet. A failed push
/// therefore leaves the release and ledger unchanged, so retrying the same
/// command repeats all its checks and can complete it. The returned receipt
/// lets the event append avoid a second fallible push after publication.
pub(crate) fn before_publish(
    checkout: &Path,
    remote: &str,
    (namespace, release, commit): (&'static str, &str, &str),
) -> Result<KeptWrite, String> {
    let keep = || {
        if !retain(checkout, namespace, commit)? {
            return Err(format!(
                "cannot retain release anchor {commit}: its commit is absent"
            ));
        }
        keep_on(checkout, remote, namespace, commit)
    };
    keep().map_err(|error| {
        format!(
            "{error}; {release} was not moved and no ledger event was appended: \
             once the push works, rerun the same release command"
        )
    })?;
    Ok(KeptWrite {
        checkout: checkout.to_owned(),
        remote: remote.to_owned(),
        namespace,
        commit: commit.to_owned(),
    })
}

/// Retain before appending the event: a failed ref write must not leave a durable
/// record claiming that its commit was recorded successfully. With `remote`,
/// the fork's publish remote, the ref is kept there too ([`keep_on`]), before
/// the event is appended as well, so the event never names a commit that
/// only this checkout holds: a push that fails refuses the record as a
/// failed ref write does. A receipt from [`before_publish`] proves this
/// exact commit was already kept by this command before the name moved, so
/// the append makes no second push. A record of an existing commit has no
/// publication step; after a failed push it can retry that record command.
pub(crate) fn before_record(
    checkout: &Path,
    remote: Option<&str>,
    entry: &Entry,
    kept: Option<&KeptWrite>,
) -> Result<(), String> {
    let Some(Anchor {
        namespace,
        release,
        commit,
    }) = release_anchor(entry)
    else {
        return Ok(());
    };
    if !retain(checkout, namespace, commit)? {
        return Err(format!(
            "cannot retain release anchor {commit}: its commit is absent"
        ));
    }
    let Some(remote) = remote else {
        return Ok(());
    };
    if kept.is_some_and(|kept| {
        kept.checkout == checkout
            && kept.remote == remote
            && kept.namespace == namespace
            && kept.commit == commit
    }) {
        return Ok(());
    }
    keep_on(checkout, remote, namespace, commit).map_err(|error| {
        format!(
            "{error}; {release} already names {commit} here, and no ledger event records \
             that write: once the push works, rerun the same release record command. \
             Where a recorded write still matches its parents, \
             `knives release adopt {release}` records it"
        )
    })
}

/// Push [`local_ref`], which [`retain`] made, to `remote` as [`kept_ref`],
/// create-only as the local ref is: the lease that the remote has no such
/// ref makes git refuse to move one that names another commit, and one that
/// already names `commit` is up to date, which git reports before it reads
/// the lease. Where git refuses anyway, the remote is asked for the ref
/// ([`kept_on`]), and one that names `commit` keeps it: another clone that
/// recorded a write of the same commit created the ref between git's
/// reading of the remote's refs and its update. No tag follows the push. No
/// hook runs either (`--no-verify`): jj never runs git hooks, so a
/// colocated checkout can carry a `pre-push` hook nobody has seen run, from
/// whatever branch its working copy holds, and a hook that judges a push of
/// a branch has nothing to judge in knives' own ref of a commit already
/// made. A refusal, or a remote that cannot be reached, is git's words in
/// the error.
fn keep_on(checkout: &Path, remote: &str, namespace: &str, commit: &str) -> Result<(), String> {
    let kept = kept_ref(namespace, commit);
    let pushed = kept_transport(remote_git(checkout).args([
        "push",
        "--quiet",
        "--no-verify",
        "--no-follow-tags",
        &format!("--force-with-lease={kept}:"),
        remote,
        &format!("{}:{kept}", local_ref(namespace, commit)),
    ]));
    let Err(error) = pushed else {
        return Ok(());
    };
    match kept_on(checkout, remote, std::slice::from_ref(&kept)) {
        Ok(found) if !found.is_empty() => Ok(()),
        _ => Err(format!(
            "cannot keep release anchor {commit} on {remote} as {kept}: {error}"
        )),
    }
}

/// Refuse a release write whose effective push destinations name another
/// forge repository, before any release operation is published.
///
/// Git expands `pushurl`, `insteadOf` and `pushInsteadOf` itself through
/// `remote get-url --push --all`, using exactly the configuration and
/// credential environment [`remote_git`] gives the retained push. Every
/// destination must pass before Git pushes any of them. Local paths remain
/// supported, as in the fetch-URL check. Diagnostics omit URL userinfo, and
/// omit Git's stderr on lookup failure because it may echo credentials.
pub fn publish_refusal(fork: &bind::Fork<'_>) -> Result<Option<String>, String> {
    if let Some(refusal) = fork.publish_remote_refusal() {
        return Ok(Some(refusal));
    }
    let remote = fork.entry.publish_remote();
    let expected = fork.entry.remote(crate::config::Role::Release);
    let output = remote_git(&fork.checkout.path)
        .args(["remote", "get-url", "--push", "--all", remote])
        .output()
        .map_err(|error| format!("cannot read {remote} push destinations: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cannot read {remote} push destinations: git remote get-url exited {}; \
             check remote.{remote}.url, remote.{remote}.pushurl and URL rewrites",
            output.status
        ));
    }
    let urls = String::from_utf8_lossy(&output.stdout);
    for destination in urls.lines() {
        if crate::remote_url::remote_host(expected).is_some()
            && crate::remote_url::remote_host(destination).is_some()
            && !crate::remote_url::same_remote(destination, expected)
        {
            return Ok(Some(format!(
                "this checkout's {remote} push destination is {}, but repos.toml says {}'s \
                 {remote} is {}; nothing was written: set every remote.{remote}.pushurl and \
                 its URL rewrites to the registered repository",
                crate::remote_url::without_userinfo(destination),
                fork.name,
                crate::remote_url::without_userinfo(expected)
            )));
        }
    }
    Ok(None)
}

/// `git -C checkout` for a fetch or a push to one of the checkout's remotes.
///
/// Discovery stops at the checkout, as for [`bind::git`], and no inherited
/// `GIT_DIR` or its companions point it elsewhere. The configuration the
/// environment hands git is kept, as every `jj git fetch` knives runs keeps
/// it: it is how a session reaches the forge as the identity it acts as. No
/// terminal prompt: a release command has nobody to answer one.
fn remote_git(checkout: &Path) -> Command {
    let mut command = Command::new("git");
    bind::without_repository_variables(&mut command);
    if let Some(parent) = checkout.parent() {
        command.env("GIT_CEILING_DIRECTORIES", parent);
    }
    command
        .arg("-C")
        .arg(checkout)
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}

/// Run `command`, a push, ask or fetch of kept commits, as the ledger runs
/// its own, with git's low-speed limit, until [`KEPT_DEADLINE`].
fn kept_transport(command: &mut Command) -> Result<Vec<u8>, crate::ledger_git::GitError> {
    crate::ledger_git::transport_within(command, KEPT_DEADLINE)
}

/// What [`fetch_kept`] brought, and what it could not ask.
#[derive(Debug, Default)]
pub struct FetchedKept {
    /// Each commit asked for that the checkout now holds, under its
    /// retention ref ([`local_ref`]), once however many namespaces keep it.
    pub kept: Vec<CommitId>,
    /// Each remote that could not be read or fetched from, or a fetched
    /// commit that could not be retained, with git's words.
    pub problems: Vec<String>,
}

/// Fetch from `remotes`, in their order, each commit of `absent` that one of
/// them keeps ([`kept_ref`]), and keep each here under its retention ref
/// ([`retain`]).
///
/// `absent` are the full commit ids of recorded writes the checkout lacks.
/// Each remote is asked with `git ls-remote` for exactly their names in
/// every namespace ([`NAMESPACES`]), and a ref counts only where it names
/// the commit its name spells. One fetch then takes those refs' objects
/// with no name for them, as a claim is read: no `FETCH_HEAD`, and, since
/// `--refmap=` sets aside the refspecs the remote is configured with, no
/// remote-tracking ref. Only [`retain`] names each commit, create-only, in
/// each namespace the remote keeps it under, and each is listed once among
/// those brought, as a commit two writes recorded is, such as a fixed cut
/// that records an adopt's commit. A commit an earlier remote brought is
/// not asked of a later one, and a remote that keeps none of them is asked
/// nothing more. A remote that cannot be read, or whose fetch fails, is a
/// problem, and the next remote is still asked.
pub fn fetch_kept(checkout: &Path, remotes: &[&str], absent: &[CommitId]) -> FetchedKept {
    let mut fetched = FetchedKept::default();
    for &remote in remotes {
        let wanted: Vec<String> = absent
            .iter()
            .filter(|commit| !fetched.kept.contains(commit))
            .flat_map(|commit| NAMESPACES.map(|namespace| kept_ref(namespace, commit.as_str())))
            .collect();
        if wanted.is_empty() {
            break;
        }
        let found = match kept_on(checkout, remote, &wanted) {
            Ok(found) => found,
            Err(problem) => {
                fetched.problems.push(problem);
                continue;
            }
        };
        if found.is_empty() {
            continue;
        }
        let names: Vec<String> = found
            .iter()
            .map(|(namespace, commit)| kept_ref(namespace, commit.as_str()))
            .collect();
        let taken = kept_transport(
            remote_git(checkout)
                .args([
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--refmap=",
                    remote,
                ])
                .args(&names),
        );
        if let Err(error) = taken {
            fetched.problems.push(format!(
                "cannot fetch the kept commits of recorded writes from {remote}: {error}"
            ));
            continue;
        }
        for (namespace, commit) in found {
            match retain(checkout, namespace, commit.as_str()) {
                Ok(true) if fetched.kept.contains(&commit) => {}
                Ok(true) => fetched.kept.push(commit),
                Ok(false) => fetched.problems.push(format!(
                    "fetched {} from {remote}, but its commit is absent",
                    kept_ref(namespace, commit.as_str())
                )),
                Err(problem) => fetched.problems.push(problem),
            }
        }
    }
    fetched
}

/// Each of `wanted`, names under [`KEPT`] ([`kept_ref`]), that `remote`
/// holds at the commit its name spells, as its namespace and commit.
/// `ls-remote` also lists a ref whose name merely ends in one of them, and a
/// ref of such a name at another commit keeps no recorded write: neither
/// counts.
fn kept_on(
    checkout: &Path,
    remote: &str,
    wanted: &[String],
) -> Result<Vec<(&'static str, CommitId)>, String> {
    let listed = kept_transport(
        remote_git(checkout)
            .args(["ls-remote", "--refs", remote])
            .args(wanted),
    )
    .map_err(|error| {
        format!("cannot ask {remote} for the kept commits of recorded writes: {error}")
    })?;
    Ok(String::from_utf8_lossy(&listed)
        .lines()
        .filter_map(|line| {
            let (id, name) = line.split_once('\t')?;
            if !wanted.iter().any(|wanted| wanted == name) {
                return None;
            }
            let (namespace, commit) = name.strip_prefix(KEPT)?.split_once('/')?;
            let namespace = NAMESPACES.into_iter().find(|known| *known == namespace)?;
            (commit == id).then(|| (namespace, CommitId::new(commit)))
        })
        .collect())
}

/// Backfill every distinct cut, edit and adopt anchor in this checkout,
/// without changing entries, release refs, Jujutsu visibility, the cut's
/// preservation decisions, or any remote.
pub fn backfill(checkout: &Path, ledger: &Ledger) -> Result<Report, crate::ledger::LedgerError> {
    let read = ledger.read()?;
    let mut report = Report {
        retained: 0,
        absent: Vec::new(),
        problems: read.problems.iter().map(ToString::to_string).collect(),
    };
    let anchors: BTreeSet<(&str, &str)> = read
        .entries
        .iter()
        .filter_map(release_anchor)
        .map(|anchor| (anchor.namespace, anchor.commit))
        .collect();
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
fn retain(checkout: &Path, namespace: &str, anchor: &str) -> Result<bool, String> {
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
    let reference = local_ref(namespace, anchor);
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
