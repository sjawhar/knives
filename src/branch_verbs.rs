//! The branch verbs after `start`: `finish` and `track`.
//!
//! `finish` hands a claimed branch back and removes its workspace; `track`
//! states which pull request a branch belongs to, overriding inference.
//! Each records one ledger event, and a statement rides on that event;
//! `finish` also writes the released claim to the state file. `depends`, the
//! third statement verb, is [`crate::depends`].
//!
//! On a fork that shares its ledger, the ledger's claim ref says who holds
//! the branch, on every machine that shares it. `finish` reads it under the
//! branch's lock, decides from it as `start` does, and releases it with one
//! push, leased on the claim commit it read, that carries the entry
//! recording the release. That push comes once the workspace is disposed
//! of, and the state file is written only once the ledger took it, so a
//! release the ledger did not take leaves the claim held, here and on the
//! ledger, for the next `finish` to release.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use knives::bind::Fork;
use knives::cli::Exit;
use knives::commands::claim::{
    Bound, ClaimContext, ClaimDecision, Identity, SharedClaims, Sighting, change_on_ledger,
    claimed_on, copy_of, current_identity, decide, git_dir_of, possession_permits_release,
    refusing, render_claim_context, sighting_provenance, unapplied_cause, unread_claim,
    unreadable_activity, unreadable_holder, unwritten,
};
use knives::commands::start::{collides_with_checkout, possesses, workspace_path};
use knives::config::Registry;
use knives::ids::{BranchName, BranchTarget, CommitId, RepoName, UpstreamName, is_release_name};
use knives::jj::{
    JjError, Repo, StaleRegistration, WorkingCopySnapshot, WorkspaceIdentity, path_occupant,
    remove_finished_worktree,
};
use knives::ledger::{
    ClaimChange, Displaced, Draft, Entry, LedgerError, Scribe, Stated, default_ledger_root,
    inline_human_text, problem_human_text,
};
use knives::ledger_git::{ClaimError, ClaimRef, HeldClaim};
use knives::ledger_sweep::{self, ClaimOutcome, NotApplied, SharedFork};
use knives::liveness::Taken;
use knives::seen::LastSeen;
use knives::spelling::FileId;
use knives::statement::{Statement, StatementKind};
use knives::store::{BranchLock, Claim, ForkLock, Store, WorkspaceStamp, default_state_path};

use super::release_edit::{release_writes, report_abandoned_earlier, report_hidden};
use super::scribe_for;

/// What a `finish` did, or nothing when it did nothing.
///
/// Releasing a claim and recording a supersession are two acts and either can
/// happen alone: a `finish` on an unheld branch releases no claim, and one with
/// `--superseded-by` still records where the work went.
///
/// The reason `--why` gave is recorded whatever the finish did. Where a claim
/// was released it is the released claim's own field (`claim_change_why`),
/// so the text does not repeat it; where none was, the text carries it: a
/// supersession ends with it, and a finish that did neither records it on
/// an entry of its own, which changes no claim.
fn release_event(had: bool, superseded_by: Option<&str>, why: Option<&str>) -> Option<String> {
    match (had, superseded_by, why) {
        (true, Some(replacement), _) => {
            Some(format!("claim released; superseded by {replacement}"))
        }
        (true, None, _) => Some("claim released".to_owned()),
        (false, Some(replacement), None) => Some(format!("superseded by {replacement}")),
        (false, Some(replacement), Some(why)) => {
            Some(format!("superseded by {replacement}: {why}"))
        }
        (false, None, Some(why)) => Some(format!("finished with no claim held: {why}")),
        (false, None, None) => None,
    }
}

/// The durable provenance required when a claim is released by force: whose
/// claim it was, how its owner was named, when it was taken, and its
/// `sighting` ([`sighting_provenance`]).
fn forced_release_event(claim: &Claim, sighting: &str, why: &str) -> String {
    format!(
        "released {}'s claim by force ({}, claimed {}, {sighting}): {why}",
        claim.owner,
        knives::commands::claim::owner_kind_label(claim.kind),
        claim.started,
    )
}

pub(crate) struct FinishOptions<'a> {
    pub(crate) superseded_by: Option<&'a str>,
    pub(crate) cleanup: bool,
    pub(crate) force: bool,
    pub(crate) why: Option<&'a str>,
}

enum FinishClaimGate {
    Continue(Released),
    /// Nobody holds the branch now, though the caller had a claim on it:
    /// another owner took or released the caller's own claim, or the ledger
    /// no longer holds the claim this machine's state file keeps a copy of.
    /// The caller has been told so; its own workspace is still disposed of,
    /// and the finish exits with the worse of a finding and what that
    /// disposal gives: `2` where a live process refuses the removal, `3`
    /// where jj cannot read the workspace state or snapshot the working
    /// copy. The finish releases no claim: what the state file holds of the
    /// branch, if anything, is no claim of the caller's now.
    Lost,
    /// The ledger holds another owner's claim in place of the caller's own,
    /// which this machine's state file still keeps a copy of. The caller has
    /// been told who holds it; the copy is removed, nothing else changes,
    /// and the finish exits 1.
    StaleCopy,
    /// The gate has said everything there is to say; exit with this.
    Refuse(Exit),
}

/// What the claim gate leaves for the entry `finish` writes and the release
/// it makes.
///
/// The gate is the one place that reads the claim before `release_claim`
/// removes it, and the one place that looks up its last sighting, so what
/// the entry records about the displaced holder travels from here rather
/// than being read a second time.
#[derive(Default)]
struct Released {
    /// The prose a release carries in place of the plain `claim released`:
    /// what forced it, or why a claim taken in another place needed no force
    /// ([`place_gate`]); absent when neither applies.
    text: Option<String>,
    /// The holder this release displaced, where another owner name held the
    /// claim.
    displaced: Option<Displaced>,
    /// On a fork that shares its ledger, the commit of the ledger's claim
    /// this finish releases, as the gate read it: the release is leased on
    /// it, so it lands only on the claim the gate decided from.
    on_ledger: Option<CommitId>,
}

/// What a `finish` was asked, of which branch: the fork, the branch, the
/// options and the cwd binding, and where the fork shares its ledger, the
/// branch's claim ref there.
#[derive(Clone, Copy)]
struct Finishing<'a> {
    fork: &'a Fork<'a>,
    target: &'a BranchTarget,
    options: &'a FinishOptions<'a>,
    bound: Bound<'a>,
    ledger: Option<&'a Ledgered<'a>>,
}

/// A fork that shares its ledger, and the claim ref on it of the branch a
/// `finish` is for.
struct Ledgered<'a> {
    shared: SharedFork,
    claim: ClaimRef,
    target: &'a BranchTarget,
}

/// Hand a branch back and remove its workspace. The inverse of `start`.
///
/// Removing the directory loses no work: the working copy is snapshotted into its commit
/// first, and a snapshot that fails or leaves a file out keeps the directory exactly as
/// it is, for the next `start` of this branch to adopt, while the claim still comes back.
/// What does not survive a removal is anything jj never tracks, which is what
/// `--no-cleanup` is for. Another process still using the workspace, or a claim taken in
/// a place whose processes this one cannot see, refuses it unless `--force`.
/// A release that displaced another owner removes nothing and forgets
/// nothing: that directory is the displaced owner's, and so is the work in
/// it jj never tracked.
/// On a fork that shares its ledger the claim is the ledger's, and it is
/// released there once the workspace is disposed of ([`release_on_ledger`]):
/// a release the ledger did not take leaves the claim and the state file as
/// they were, and the next `finish` releases it.
/// `bound` is the registry and the fork the current directory is inside, by
/// the name its claims are kept under, which names a terminal user acting
/// from a fork's workspace.
pub(crate) fn run_finish(
    fork: &Fork<'_>,
    branch: &BranchName,
    options: &FinishOptions<'_>,
    bound: Bound<'_>,
) -> anyhow::Result<Exit> {
    let target = &BranchTarget::new(fork.upstream.clone(), branch.clone());
    // Without this, `finish` would forget the primary workspace and delete the
    // checkout itself.
    if let Some(line) = collides_with_checkout(fork, branch) {
        eprintln!("{}: {line}", fork.name);
        return Ok(Exit::Usage);
    }
    let workspace = knives::commands::wip::workspace_for(branch.as_str());
    // The branch's lock is taken first and held to the end: between the
    // snapshot and the removal, a `start` of this branch would otherwise
    // adopt the workspace and write in it, and this removal would take that
    // work with it. A `start` or `finish` of this branch waits for the
    // removal, which a workspace with a build tree in it can make seconds
    // long; one of any other branch does not ([`BranchLock`]), and neither
    // waits on this finish's reads and push of the ledger.
    //
    // A fork ledger that cannot be read does not fail the open: a caller the
    // claim gate refuses needs the ledger only to search it for who ended
    // its own claim, and the refusal it gets must not turn into a failure
    // because that search cannot run ([`read_ledger`]). The fork's lock is
    // held for the open alone, so that the open reads the ledger whole,
    // before or after `knives ledger migrate` moves it under every fork's
    // lock ([`Store::migrated`]).
    let _branch = BranchLock::acquire(&fork.upstream, branch)?;
    let store = {
        let _fork = ForkLock::acquire(&fork.upstream)?;
        Store::open_each(
            default_state_path(),
            &bound.registry.former_names(),
            &[&fork.upstream],
        )?
    };
    // A fork that shares its ledger hands back the ledger's claim, which is
    // read under the branch's lock by the gate below.
    let ledger = match ledgered(fork, target, bound.registry)? {
        Ok(ledger) => ledger,
        Err(exit) => return Ok(exit),
    };
    let finishing = Finishing {
        fork,
        target,
        options,
        bound,
        ledger: ledger.as_ref(),
    };
    // Who may hand the claim back is settled before anything is read from the
    // workspace: a caller the gate refuses reads no directory and scans no
    // process table, and a workspace whose state jj cannot read no longer
    // hides the claim question from a caller that does not hold the claim.
    let gate = claim_gate(&finishing, &store)?;
    let (released, lost) = match gate {
        FinishClaimGate::Continue(released) => (released, false),
        FinishClaimGate::Lost => (Released::default(), true),
        FinishClaimGate::StaleCopy => return forget_stale_copy(store, target),
        FinishClaimGate::Refuse(exit) => return Ok(exit),
    };
    // Everything past the gate reads the ledger's statements and writes an
    // entry to it, so a ledger that could not be read fails the finish here,
    // with the one line naming it, before the workspace is read or the claim
    // touched.
    let mut store = store.all_read()?;
    // A release that displaced another owner disposes of nothing: the
    // directory and its registration stay theirs.
    let disposes = released.displaced.is_none();
    let (directory, cleared) = match read_workspace(&finishing, &store, disposes) {
        Ok(read) => read,
        Err(exit) => return Ok(exit),
    };
    let place = Place {
        checkout: &fork.checkout.path,
        workspace: &workspace,
        directory: &directory,
    };
    // What that release does not do is write in the directory: the displaced
    // owner's working copy is theirs to snapshot, as the disposal below is
    // theirs to run.
    let kept = if released.displaced.is_some() {
        Ok(None)
    } else {
        keep_working_copy(fork, branch, cleared.working_copy.as_deref())
    };
    // The live-process gate is the one force the claim gate does not see, so
    // its prose joins the gate's.
    let released = Released {
        text: joined(released.text, cleared.over_live_users.clone()),
        ..released
    };
    let empty = match kept {
        Ok(empty) => empty,
        Err(refused) => {
            return release_unsnapshotted(&finishing, &mut store, (&released, lost), &refused);
        }
    };
    let done = released.displaced.as_ref().map_or_else(
        || ordinary_disposal(&place, &cleared, options.cleanup),
        |displaced| Disposal {
            line: left_to_its_owner(&place, &displaced.owner),
            unregistered: false,
            remains: false,
            gone: false,
        },
    );
    // An empty, undescribed working copy is named only now, and only where jj
    // still keeps it.
    if let Some(empty) = empty {
        name_if_still_visible(fork, branch, &empty);
    }
    // A directory still there after its removal keeps its registration, the
    // record of which directory `start` opened, and the claim: the finish is
    // not done, nothing of it is written, and the exit says so. The next
    // finish removes that directory and no other.
    if done.remains {
        let claim = if lost { "was not held" } else { "kept" };
        println!("{}/{branch}: claim {claim}; {}", fork.name, done.line);
        return Ok(Exit::Incomplete);
    }
    let had = match record_finish(&finishing, &mut store, &released, lost)? {
        Ok(had) => had,
        Err(exit) => {
            println!("{}/{branch}: {}", fork.name, done.line);
            return Ok(exit);
        }
    };
    store.save()?;
    let claim = if had { "released" } else { "was not held" };
    // What `start` recorded of the directory is done with once the directory
    // is gone.
    if disposes && done.gone {
        forget_stamp(&mut store, fork, target);
    }
    println!("{}/{branch}: claim {claim}; {}", fork.name, done.line);
    // With no workspace of a release claim left in jj, nothing of it holds a
    // release commit any more: sweep as the next release write would.
    if done.unregistered && is_release_name(branch, &fork.entry.release_scheme()) {
        sweep_earlier_writes(fork, branch.as_str());
    }
    Ok(if lost { Exit::Findings } else { Exit::Ok })
}

/// Releases the claim over a working copy jj could not snapshot, and keeps
/// the workspace exactly as it is. The release does not wait on the working
/// copy: a snapshot jj refuses would otherwise keep the claim, and the
/// branch with it, with a session that has already walked away; the next
/// `start` of this branch adopts the directory untouched.
///
/// The path is the one jj recorded for the workspace and the refusal is
/// jj's own text, which prints more than one line, so they reach the
/// terminal escaped ([`inline_human_text`] and
/// [`knives::ledger::problem_human_text`]).
fn release_unsnapshotted(
    finishing: &Finishing<'_>,
    store: &mut Store,
    (released, lost): (&Released, bool),
    refused: &NotSnapshotted,
) -> anyhow::Result<Exit> {
    let (fork, branch) = (finishing.fork, &finishing.target.branch);
    let had = match record_finish(finishing, store, released, lost)? {
        Ok(had) => had,
        Err(exit) => return Ok(exit),
    };
    store.save()?;
    let claim = if had { "released" } else { "was not held" };
    eprintln!(
        "{}/{branch}: claim {claim}; jj could not snapshot all of the working copy at {}, so \
         the workspace is kept exactly as it is and the next `knives start {}` adopts that \
         directory without touching what is in it\n{}",
        fork.name,
        inline_human_text(&refused.at.display().to_string()),
        knives::ledger::shell_word(branch.as_str()),
        knives::ledger::problem_human_text(&refused.refused.to_string()),
    );
    Ok(Exit::Incomplete)
}

/// Clears what `start` recorded of `target`'s workspace directory, once that
/// directory is gone. A record that cannot be saved is said on stderr and
/// changes no exit: the directory is gone, a finish that finds the record
/// finds nothing it names, and the next `start` records the directory it
/// opens. The error is the system's, which prints more than one line, so it
/// goes out escaped ([`problem_human_text`]).
fn forget_stamp(store: &mut Store, fork: &Fork<'_>, target: &BranchTarget) {
    store.stamp_workspace(target, None);
    if let Err(error) = store.save() {
        eprintln!(
            "{}/{}: could not clear the record of which directory its workspace was: {}",
            fork.name,
            target.branch,
            problem_human_text(&error.to_string())
        );
    }
}

/// Sweep the earlier writes of release `name` once `finish` has left jj no
/// workspace of the release claim, as `knives release adopt` sweeps them
/// after it records a write, and under the fork's lock, as a release write
/// holds it, since a sweep must not meet a write: the one `finish` holds is
/// its branch's ([`BranchLock`]). A sweep that fails, its wait for that lock
/// included, says so on stderr, and changes no exit.
///
/// jj abandons a forgotten workspace's working copy where it is empty and
/// undescribed, so a release commit a write replaced and kept for that
/// working copy is now a head nothing rests on, which `audit` reports as an
/// orphan commit. A working copy with changes stays and holds what it rests
/// on, as every other workspace's does; each earlier write something keeps
/// is named with what keeps it ([`kept_lines`]). While the release in hand
/// holds conflicts, its earlier writes are the record of their last
/// resolution, so nothing is swept, as a write sweeps nothing then.
///
/// The release name is the caller's argument and the reasons name
/// bookmarks, tags and jj workspaces, so each line goes out escaped
/// ([`inline_human_text`]).
fn sweep_earlier_writes(fork: &Fork<'_>, name: &str) {
    if let Err(error) = sweep(fork, name) {
        eprintln!(
            "{}: could not sweep the earlier {} commits: {}",
            fork.name,
            inline_human_text(name),
            problem_human_text(&format!("{error:#}"))
        );
    }
}

/// What [`sweep_earlier_writes`] reads, abandons in one jj operation, and
/// says. Once the abandon is done and said, a failure to name what keeps
/// the rest has its own line on stderr ([`naming_failure`]).
fn sweep(fork: &Fork<'_>, name: &str) -> anyhow::Result<()> {
    let _fork = ForkLock::acquire(&fork.upstream)?;
    let (repo, checkout) = (&fork.name, &fork.checkout.path);
    let opened = Repo::open(checkout)?;
    let writes = release_writes(fork, &opened, name)?;
    let release = opened
        .local_bookmark_tip(name)
        .ok_or_else(|| anyhow::anyhow!("{name} has no local bookmark"))?;
    if !opened.conflicted_files(release.as_str())?.is_empty() {
        println!(
            "{repo}: swept no earlier {} commit: the release holds conflicts, and its earlier \
             writes are the record of their last resolution",
            inline_human_text(name)
        );
        return Ok(());
    }
    let swept = knives::jj::abandon_unheld_writes(
        checkout,
        writes.commits(),
        Some(&release),
        &format!("knives: {name}: finish abandons earlier writes nothing rests on"),
    )?;
    report_abandoned_earlier(repo, name, &swept.abandoned);
    report_hidden(repo, name, &swept.hidden);
    match kept_after_sweep(
        (repo, checkout, name),
        opened,
        (writes.commits(), &release),
        &swept.abandoned,
    ) {
        Ok(kept) => {
            for line in kept {
                println!("{line}");
            }
        }
        Err(error) => eprintln!("{}", naming_failure(repo, name, &error)),
    }
    Ok(())
}

/// The `note: kept` lines of the earlier writes `writes` of release `name`
/// that the abandon left and something keeps ([`kept_lines`]), read once
/// the abandon of `abandoned` is done. `opened` is the repository as
/// [`sweep`] read it before the abandon.
fn kept_after_sweep(
    (repo, checkout, name): (&RepoName, &Path, &str),
    opened: Repo,
    (writes, release): (&[CommitId], &CommitId),
    abandoned: &[CommitId],
) -> anyhow::Result<Vec<String>> {
    // An abandon that abandoned nothing committed no operation, so the
    // repository is still as `opened` read it.
    let reopened = if abandoned.is_empty() {
        opened
    } else {
        Repo::open(checkout)?
    };
    let mut left = Vec::new();
    for write in writes {
        let in_release = write == release || reopened.is_ancestor(write, release)?;
        if in_release || reopened.is_visible(write)? {
            left.push((write.clone(), in_release));
        }
    }
    Ok(kept_lines(repo, name, &left, |write| {
        reopened.what_keeps_earlier_write(write)
    })?)
}

/// The line on stderr where the sweep of release `name` abandoned what
/// nothing holds, and then could not name what keeps the rest of its
/// earlier writes: `error`. The release name is the caller's argument and
/// the error can quote jj, so each goes out escaped.
fn naming_failure(repo: &RepoName, name: &str, error: &anyhow::Error) -> String {
    format!(
        "{repo}: abandoned what nothing holds; could not name what keeps the rest of the \
         earlier {} commits: {}",
        inline_human_text(name),
        problem_human_text(&format!("{error:#}"))
    )
}

/// The `note: kept` line of each earlier write of `release` in `writes`
/// that something keeps, with what keeps it (`keeps`,
/// [`Repo::what_keeps_earlier_write`]). `writes` pairs each visible earlier
/// write with whether the release descends from it: the release's own
/// commit, a carrier, or a commit behind one. The release holds each of
/// those itself, so none is named, and `keeps` is never asked about one.
fn kept_lines(
    repo: &RepoName,
    release: &str,
    writes: &[(CommitId, bool)],
    mut keeps: impl FnMut(&CommitId) -> Result<Option<String>, JjError>,
) -> Result<Vec<String>, JjError> {
    let shown = inline_human_text(release);
    let mut lines = Vec::new();
    for (write, in_release) in writes {
        if *in_release {
            continue;
        }
        if let Some(reason) = keeps(write)? {
            lines.push(format!(
                "{repo}: note: kept {}, an earlier {shown} commit: {}",
                write.short(),
                inline_human_text(&reason)
            ));
        }
    }
    Ok(lines)
}

/// Where a `finish` of `target` releases its claim on the ledger, when its
/// fork shares one: the destination that carries the fork, a ledger no git
/// directory here reaches joined first, and the branch's claim ref. `Err`
/// is the exit after saying why nothing was released: a ledger that cannot
/// be joined is no ledger to release a claim on.
///
/// A branch no claim ref can name ([`ClaimRef::new`]: its claim ref would
/// be longer than the ledger's remote holds, or git refuses it as a ref
/// name) is one `start` refuses on a shared fork, so it has never been
/// claimed on any ledger, and its finish is that of a fork that shares none.
fn ledgered<'a>(
    fork: &Fork<'_>,
    target: &'a BranchTarget,
    registry: &Registry,
) -> anyhow::Result<Result<Option<Ledgered<'a>>, Exit>> {
    let Some(ledger) = ledger_sweep::ledger_of(registry, &fork.upstream) else {
        return Ok(Ok(None));
    };
    let shared =
        match ledger_sweep::shared_fork(&default_ledger_root(), registry, &fork.upstream, ledger) {
            Ok(shared) => shared,
            Err(error) => {
                eprintln!(
                    "nothing was released: {}",
                    problem_human_text(&error.to_string())
                );
                return Ok(Err(Exit::Incomplete));
            }
        };
    match ClaimRef::new(&target.repo, &target.branch) {
        Ok(claim) => Ok(Ok(Some(Ledgered {
            shared,
            claim,
            target,
        }))),
        Err(ClaimError::TooLong { .. } | ClaimError::Refused { .. }) => Ok(Ok(None)),
        Err(error) => Err(error.into()),
    }
}

/// Remove this machine's copy of the caller's claim, which the ledger holds
/// another owner's claim in place of ([`FinishClaimGate::StaleCopy`]), and
/// nothing else: exit 1.
fn forget_stale_copy(mut store: Store, target: &BranchTarget) -> anyhow::Result<Exit> {
    store.release_claim(target);
    store.save()?;
    Ok(Exit::Findings)
}

/// Release the claim the gate let go of, and write the entry a `finish`
/// leaves where it has one to leave; whether a claim was released, or the
/// exit after saying why nothing was, with the state file left unsaved.
///
/// The immutable explanation goes before the mutable claim state: a failed
/// append leaves the old claim in place instead of silently releasing or
/// seizing work without the provenance that explains why. Where the gate
/// found the ledger's claim, the entry goes in the one push that deletes it
/// ([`release_on_ledger`]); anywhere else it is appended here, and the send
/// before the command exits carries it to a ledger the fork shares.
///
/// `lost` is whether the gate found the caller's claim lost
/// ([`FinishClaimGate::Lost`]): what the state file holds of the branch
/// then is no claim of the caller's, and removing it releases none.
fn record_finish(
    finishing: &Finishing<'_>,
    store: &mut Store,
    released: &Released,
    lost: bool,
) -> anyhow::Result<Result<bool, Exit>> {
    let Finishing {
        fork,
        target,
        options,
        bound,
        ledger,
    } = *finishing;
    let removed = store.release_claim(target);
    let had = released.on_ledger.is_some() || (removed && !lost);
    let pr = store.tracked_pull(target);
    let Some(text) = finish_provenance(
        released.text.as_deref(),
        had,
        options.superseded_by,
        options.why,
    ) else {
        return Ok(Ok(had));
    };
    // `--superseded-by` always leaves provenance to carry it: the replacement
    // rides on the one entry that already names it.
    let draft = Draft {
        statement: options.superseded_by.map(|replacement| Stated {
            statement: Statement {
                kind: StatementKind::Superseded,
                value: Some(replacement.to_owned()),
            },
            replaces: store.statement_stamp(target, StatementKind::Superseded),
        }),
        ..Draft::event(Some(target.branch.as_str()), text, pr).about_claim(
            had.then_some(ClaimChange::Released),
            options.why,
            released.displaced.as_ref(),
        )
    };
    let scribe = scribe_for(fork, bound)?;
    if let (Some(ledger), Some(commit)) = (ledger, released.on_ledger.as_ref()) {
        return Ok(release_on_ledger(ledger, commit, &scribe, &draft).map(|()| had));
    }
    scribe.record(&draft)?;
    Ok(Ok(had))
}

/// Delete the ledger's claim of the branch, leased on `commit`, the claim
/// commit the gate read, in one push with the entry `draft` that `scribe`
/// writes; `Err` is the exit after saying why nothing was released, with
/// this machine's state file left as it was. What became of the workspace,
/// which a `finish` disposes of before this, is the caller's to say.
///
/// A claim another machine changed meanwhile is read again and named, as
/// the gate names it, and one it released meanwhile is named as no claim
/// with no read, since the push already found none (exit 1). A ledger that
/// could not be written releases nothing (exit 3). A push whose outcome is
/// unknown may have landed or not, so it leaves the state file, with its
/// copy of the claim, as it was, and the next `finish` reads the claim
/// again (exit 3).
fn release_on_ledger(
    ledger: &Ledgered<'_>,
    commit: &CommitId,
    scribe: &Scribe,
    draft: &Draft<'_>,
) -> Result<(), Exit> {
    let change = ledger_sweep::ClaimChange {
        shared: &ledger.shared,
        claim: &ledger.claim,
        expected: Some(commit),
        becomes: ledger_sweep::NoClaim,
    };
    let branch = &ledger.target.branch;
    match change_on_ledger(change, scribe, draft) {
        ClaimOutcome::Landed(()) => Ok(()),
        ClaimOutcome::NotApplied {
            why: NotApplied::Lost { held },
            ..
        } => Err(changed_meanwhile(ledger, held)),
        ClaimOutcome::NotApplied { why, failure } => {
            eprintln!(
                "nothing was released: {}; run `knives finish {}` again",
                unwritten(
                    &ledger.shared,
                    &unapplied_cause(&ledger.shared, &why, &failure)
                ),
                knives::ledger::shell_word(branch.as_str())
            );
            Err(Exit::Incomplete)
        }
        ClaimOutcome::Unknown { failure } => {
            eprintln!(
                "the release of the claim of {branch} was pushed to the ledger {} ({}), and \
                 whether it landed is unknown: {}; this machine's state file, with its copy of \
                 the claim, is left as it was, and `knives finish {}` reads the claim again",
                ledger.shared.ledger,
                git_dir_of(&ledger.shared),
                problem_human_text(&failure.cause),
                knives::ledger::shell_word(branch.as_str())
            );
            Err(Exit::Incomplete)
        }
    }
}

/// A lost lease: the ledger's claim changed between this `finish`'s read
/// and its push, so nothing was released. Where another claim
/// holds the branch now (`held`), it is read again and named, as the gate
/// names it; where none does, that is said with no read (exit 1).
fn changed_meanwhile(ledger: &Ledgered<'_>, held: bool) -> Exit {
    let target = ledger.target;
    let here = ledger.shared.destination.machine.as_str();
    let read = if held {
        ledger_sweep::read_claim(&ledger.shared, &ledger.claim)
    } else {
        Ok(None)
    };
    let now = match read {
        Err(failure) => {
            eprintln!(
                "nothing was released: {}",
                unread_claim(&target.branch, &ledger.shared, &failure)
            );
            return Exit::Incomplete;
        }
        Ok(None) => no_claim_now(&target.branch),
        Ok(Some(HeldClaim {
            commit,
            record: Err(cause),
        })) => unreadable_holder(target, &ledger.claim, &commit, &cause),
        // Changed after this config home read it, so it recorded nothing of
        // it: its activity cannot be read here.
        Ok(Some(HeldClaim {
            commit,
            record: Ok(record),
        })) => {
            let claim = copy_of(target, &commit, record);
            shared_holder(&claim, claimed_on(&claim, here), here, None)
        }
    };
    eprintln!(
        "nothing was released: the claim of {} changed on the ledger while this finish ran\n{now}",
        target.branch
    );
    Exit::Findings
}

/// What `finish` says where the ledger holds no claim of `branch` now,
/// though this machine recorded one or this finish read one: another
/// machine ended it, and a sweep brings that machine's entries here.
fn no_claim_now(branch: &BranchName) -> String {
    format!(
        "the ledger holds no claim of {branch} now; it was released or taken on another \
         machine; run `knives ledger sweep` then `knives notch {}` to read by whom",
        knives::ledger::shell_word(branch.as_str())
    )
}

/// `claim`, taken on machine `machine`, as `finish` names its holder on a
/// fork that shares its ledger, `here` being this machine: in `start`'s
/// words ([`render_claim_context`]), with its sighting where its
/// activity can be read here (`last_seen`), else with why it cannot
/// ([`unreadable_activity`]).
fn shared_holder(claim: &Claim, machine: &str, here: &str, last_seen: Option<LastSeen>) -> String {
    let context = render_claim_context(claim, Some(machine), last_seen, jiff::Timestamp::now());
    if last_seen.is_some() {
        context
    } else {
        format!("{context}\n{}", unreadable_activity(claim, machine, here))
    }
}

/// What `finish` says where the ledger holds another owner's claim,
/// `holder` ([`shared_holder`]), in place of the caller's own, which this
/// machine's state file keeps a copy of.
fn copy_superseded(branch: &BranchName, holder: &str) -> String {
    format!(
        "the ledger holds another owner's claim of {branch} in place of yours\n{holder}\nthis \
         machine's record of your claim is removed, and nothing else was changed: the \
         workspace and its registration stay as they are\nuse `knives start {} --force \
         --why \"…\"` to take the branch back",
        knives::ledger::shell_word(branch.as_str())
    )
}

/// What [`ordinary_disposal`] did: the line a terminal reads, whether jj now
/// holds no workspace of the name (it forgot it, or never had it), whether
/// the directory it set out to remove is still there, and whether the
/// directory is gone: removed, or nothing was there.
struct Disposal {
    line: String,
    unregistered: bool,
    remains: bool,
    gone: bool,
}

/// Removes this branch's workspace directory, then forgets its registration,
/// and says what became of each.
///
/// The registration goes only once the directory is gone: a directory that
/// is still there after its removal (a mount point, a file it may not
/// delete) keeps its registration, so that jj and the next `finish` still
/// know where it is, and the finish keeps the claim and says it is not done
/// ([`run_finish`]). A forget that fails
/// once the directory is gone leaves a registration with no directory,
/// which a later `finish` forgets and a later `start` clears before it adds
/// the workspace again (`clear_vanished_workspace`, `src/commands/start.rs`).
fn ordinary_disposal(place: &Place<'_>, cleared: &Cleared, cleanup: bool) -> Disposal {
    let plan = plan_registration(
        place.checkout,
        place.workspace,
        place.directory,
        cleared.present,
    );
    let removal = remove_workspace(place, cleared, &plan, cleanup);
    let remains = matches!(removal, Removal::Remains(_));
    let gone = matches!(
        removal,
        Removal::Absent | Removal::Removed | Removal::LinkRemoved(_)
    );
    let registration = match plan {
        _ if remains => Registration::Kept,
        Planned::Forget => match knives::jj::forget_workspace(place.checkout, place.workspace) {
            Ok(()) => Registration::Forgotten,
            Err(error) => Registration::Failed(error.to_string()),
        },
        Planned::Settled(registration) => registration,
    };
    let unregistered = matches!(
        registration,
        Registration::Forgotten | Registration::NotRegistered
    );
    Disposal {
        line: format!(
            "workspace {} {registration}; {}",
            place.workspace,
            removal.note(place)
        ),
        unregistered,
        remains,
        gone,
    }
}

/// Why a release that displaced another owner leaves their workspace exactly
/// as it is.
///
/// What jj never tracked in that directory is the displaced owner's work, and
/// the session that forces a release is not the one to delete it. Its own
/// `knives finish` disposes of both the directory and the registration, which
/// is why the registration has to survive this release too.
///
/// The owner name is the displaced session's own text, copied from the claim
/// it wrote into the state file every session of this machine reads, and the
/// directory is the path jj recorded for the workspace when it has one
/// (`workspace_path`, `src/commands/start.rs`), which whichever session
/// registered that workspace chose, so this line prints both escaped
/// ([`inline_human_text`]): raw, either would let another session choose
/// what the forcing caller's terminal receives.
fn left_to_its_owner(place: &Place<'_>, owner: &str) -> String {
    format!(
        "{} and its `{}` registration are left as they are: the directory is {}'s, and \
         what jj never tracked in it is not this session's to delete",
        inline_human_text(&place.directory.display().to_string()),
        place.workspace,
        inline_human_text(owner),
    )
}

/// Where this branch's workspace lives, by the three names the disposal needs.
struct Place<'a> {
    checkout: &'a Path,
    workspace: &'a str,
    directory: &'a Path,
}

/// What became of the directory at the branch's workspace path.
enum Removal {
    /// Nothing was there.
    Absent,
    /// This branch's workspace was there, was removed, and is gone.
    Removed,
    /// A symbolic link was there, to this branch's workspace at the path
    /// held here; both were removed and are gone.
    LinkRemoved(PathBuf),
    /// What is there stays, as it should; the text says why.
    Left(String),
    /// This branch's workspace was to be removed and is still there, whole
    /// or in part; the text says why.
    Remains(String),
}

impl Removal {
    /// The disposal line's account of the directory, read once its
    /// registration was dealt with: the Git side of a directory that is now
    /// gone is cleared only then ([`stale_worktree_note`]).
    fn note(&self, place: &Place<'_>) -> String {
        let shown = inline_human_text(&place.directory.display().to_string());
        match self {
            Self::Absent => format!(
                "no directory at {shown}{}",
                stale_worktree_note(place.checkout, place.directory)
            ),
            Self::Removed => format!(
                "{shown} removed; its commits remain in the repository{}",
                stale_worktree_note(place.checkout, place.directory)
            ),
            Self::LinkRemoved(target) => format!(
                "{shown} and {}, the directory it links to, removed; its commits remain in the \
                 repository{}",
                inline_human_text(&target.display().to_string()),
                stale_worktree_note(place.checkout, place.directory)
            ),
            Self::Left(text) | Self::Remains(text) => text.clone(),
        }
    }
}

/// Removes the directory, when this branch's own workspace is what sits there
/// and its registration is to be cleared, and says what became of it either
/// way. Only the directory read as the workspace before the claim was
/// touched is removed ([`Cleared::checked`], [`remove_tree`]), and a removal
/// is done only once the directory is gone, which is read again after it.
///
/// Every value here is read off disk: the path jj recorded for the workspace
/// when it has one (`workspace_path`, `src/commands/start.rs`), the checkout
/// found for this fork, the workspace name and the store path jj recorded
/// for what sits at the path, a link's target, and jj's own detail for a
/// working copy it cannot read. All of them reach the terminal escaped
/// ([`inline_human_text`], and [`knives::ledger::problem_human_text`] for
/// jj's detail and the system's error, which print more than one line); the
/// branch's own workspace name is this process's.
fn remove_workspace(
    place: &Place<'_>,
    cleared: &Cleared,
    plan: &Planned,
    cleanup: bool,
) -> Removal {
    let (identity, checked) = (cleared.identity.as_ref(), cleared.checked);
    let shown = inline_human_text(&place.directory.display().to_string());
    let checkout = inline_human_text(&place.checkout.display().to_string());
    let workspace = place.workspace;
    // A registration that will not be forgotten keeps its directory: the
    // name is live elsewhere, or jj could not be asked.
    let removable = cleanup
        && matches!(
            plan,
            Planned::Forget | Planned::Settled(Registration::NotRegistered)
        );
    if let (Some(WorkspaceIdentity::SymbolicLink(_)), Some(target)) = (identity, &cleared.linked) {
        return remove_linked(place, (target, checked, cleared.link), removable);
    }
    match identity {
        None => Removal::Absent,
        Some(WorkspaceIdentity::Ours(name)) if name.as_str() == workspace => {
            if !removable {
                return Removal::Left(format!("{shown} left on disk"));
            }
            // Safe because jj already snapshotted the working copy into a commit:
            // the work is in the repository and reachable by change id. Untracked
            // files are the exception, which is what --no-cleanup is for.
            leave_before_removal(place.directory, place.checkout);
            match remove_tree(place.directory, checked) {
                Ok(()) => Removal::Removed,
                Err(why) => Removal::Remains(format!("{shown} {why}")),
            }
        }
        // What sits at the path is not this branch's workspace, and the forget
        // proves nothing about it: `jj workspace forget` exits 0 for a name it
        // does not know.
        Some(WorkspaceIdentity::Ours(name)) => Removal::Left(format!(
            "{shown} is workspace {} of {checkout}, not {workspace}, left alone",
            inline_human_text(name.as_str())
        )),
        Some(WorkspaceIdentity::Unreadable(detail)) => Removal::Left(format!(
            "{shown} is a workspace of {checkout} whose working-copy state could not be read \
             ({}), left alone",
            knives::ledger::problem_human_text(detail)
        )),
        Some(WorkspaceIdentity::Foreign(store)) => Removal::Left(format!(
            "{shown} belongs to repository {}, not {checkout}, left alone",
            inline_human_text(&store.display().to_string())
        )),
        Some(WorkspaceIdentity::Repository) => Removal::Left(format!(
            "{shown} is a repository in its own right, not a workspace, left alone"
        )),
        Some(WorkspaceIdentity::SymbolicLink(target_path)) => Removal::Left(format!(
            "{shown} is a symbolic link to {}, left alone",
            inline_human_text(&target_path.display().to_string())
        )),
        Some(WorkspaceIdentity::NotAWorkspace) => Removal::Left(format!(
            "{shown} is not a workspace of {checkout}, left alone"
        )),
    }
}

/// Removes `target`, the directory `start` opened as this branch's
/// workspace, which a symbolic link at the branch's path leads to, and then
/// the link: the link first would leave the directory with nothing to find
/// it by. Only the directory read there before the claim was touched
/// (`checked`) is removed ([`remove_tree`]), and only the link read at the
/// path then (`link`), while it is still that link
/// ([`knives::removal::remove_entry`]): anything put at the path since is
/// left there, whole. Each is done only once it is read again as gone. Other
/// links on the way from the path to `target` are not this branch's and
/// stay.
///
/// Both paths are read off disk, so they reach the terminal escaped
/// ([`inline_human_text`], and [`knives::ledger::problem_human_text`] for
/// the system's error).
fn remove_linked(
    place: &Place<'_>,
    (target, checked, link_id): (&Path, Option<FileId>, Option<FileId>),
    removable: bool,
) -> Removal {
    use knives::removal::{Entry, Unremoved};
    let link = inline_human_text(&place.directory.display().to_string());
    let shown = inline_human_text(&target.display().to_string());
    if !removable {
        return Removal::Left(format!(
            "{link}, a symbolic link to {shown}, and that directory left on disk"
        ));
    }
    // Safe for the reason the directory at the path is: jj already
    // snapshotted the working copy into a commit.
    leave_before_removal(target, place.checkout);
    if let Err(why) = remove_tree(target, checked) {
        return Removal::Remains(format!(
            "{shown}, which the symbolic link {link} leads to, {why}"
        ));
    }
    let Some(link_id) = link_id else {
        return Removal::Remains(format!(
            "{shown} removed, but the symbolic link {link} to it could not be read before the \
             claim was touched, so it is left"
        ));
    };
    match knives::removal::remove_entry(place.directory, link_id, Entry::SymbolicLink) {
        Ok(()) => Removal::LinkRemoved(target.to_owned()),
        Err(Unremoved::PutBack(left)) => Removal::Remains(format!(
            "{shown} removed, but {link} is no longer the symbolic link to it: what was put \
             there since is left whole{}",
            left.map_or_else(String::new, |at| format!(
                ", at {}",
                inline_human_text(&at.display().to_string())
            ))
        )),
        Err(Unremoved::MovedAway) => Removal::Remains(format!(
            "{shown} removed, but the symbolic link {link} to it is no longer there to remove"
        )),
        Err(Unremoved::Refused(_, error)) => Removal::Remains(format!(
            "{shown} removed, but the symbolic link {link} to it could not be removed ({})",
            knives::ledger::problem_human_text(&error.to_string())
        )),
        Err(_) => Removal::Remains(format!(
            "{shown} removed, but {link} is still there after the link's removal"
        )),
    }
}

/// Removes the directory at `path` where it is still `checked`, the
/// directory read there as this branch's workspace before the claim was
/// touched, through a descriptor held on it
/// ([`knives::removal::remove_checked`]): another directory put at the path
/// since is left whole, before the removal or at its last step, no mount
/// inside is entered, nor a directory whose mount the system does not name,
/// and nothing is removed where the directory itself could not go. `Err`
/// says, after the path, why it is still there; the paths and the system's
/// error go out escaped ([`inline_human_text`],
/// [`knives::ledger::problem_human_text`]).
fn remove_tree(path: &Path, checked: Option<FileId>) -> Result<(), String> {
    use knives::removal::Unremoved;
    let Some(checked) = checked else {
        return Err(
            "could not be read before the claim was touched, so nothing in it was removed"
                .to_owned(),
        );
    };
    knives::removal::remove_checked(path, checked).map_err(|unremoved| match unremoved {
        Unremoved::Replaced => "is not the directory checked as the workspace: another was put \
                                in its place since, and nothing in it was removed"
            .to_owned(),
        Unremoved::MountPoint => {
            "could not be removed: it is a mount point; nothing in it was removed".to_owned()
        }
        Unremoved::Held(parent, error) => format!(
            "could not be removed: {} does not let it go ({}); nothing in it was removed",
            inline_human_text(&parent.display().to_string()),
            knives::ledger::problem_human_text(&error.to_string())
        ),
        Unremoved::MovedAway => "was emptied, but its path no longer leads to it, so the \
                                 directory is left where it is now"
            .to_owned(),
        Unremoved::PutBack(left) => format!(
            "was emptied, but another entry was put at its path before the directory itself \
             went: that entry is left whole{}, and the emptied directory is left where it was \
             moved",
            left.map_or_else(String::new, |at| format!(
                ", at {}",
                inline_human_text(&at.display().to_string())
            ))
        ),
        Unremoved::UnknownMount(at) if at == path => format!(
            "could not be removed: the system does not say which mount {} is on, so nothing in \
             it was removed",
            inline_human_text(&at.display().to_string())
        ),
        Unremoved::UnknownMount(at) => format!(
            "holds {}, which the system does not say the mount of, so it is not entered; what is \
             left of it stays",
            inline_human_text(&at.display().to_string())
        ),
        Unremoved::Mount(at) => format!(
            "holds a mount at {}, which is not entered; what is left of it stays",
            inline_human_text(&at.display().to_string())
        ),
        Unremoved::Refused(at, error) => format!(
            "could not be removed ({}, at {}); what is left of it stays",
            knives::ledger::problem_human_text(&error.to_string()),
            inline_human_text(&at.display().to_string())
        ),
        Unremoved::StillThere => "is still there after its removal".to_owned(),
    })
}

/// Two optional provenance texts as one.
fn joined(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first}; {second}")),
        (first, second) => first.or(second),
    }
}

/// The prose the one entry a `finish` writes carries, or nothing when it has
/// nothing to record: what forced the finish, or why its release needed no
/// force ([`Released::text`]), what the branch was superseded by, whether a
/// claim was released at all, and the reason `why` where no claim was
/// released ([`release_event`]). Forced prose already ends with the reason
/// that forced it; the release of a claim taken in a boot that has ended
/// carries `why` as the released claim's own field.
fn finish_provenance(
    forced: Option<&str>,
    had: bool,
    superseded_by: Option<&str>,
    why: Option<&str>,
) -> Option<String> {
    forced
        .map(|text| {
            superseded_by.map_or_else(
                || text.to_owned(),
                |replacement| format!("{text}; superseded by {replacement}"),
            )
        })
        .or_else(|| release_event(had, superseded_by, why))
}

/// What is at the branch's workspace path, and what the read-only checks
/// before the claim is touched allow `finish` to go on with.
struct Cleared {
    /// What sits at the path, when anything does.
    identity: Option<WorkspaceIdentity>,
    /// Whether that is this branch's own workspace, at the path or behind a
    /// symbolic link there ([`Self::linked`]).
    present: bool,
    /// Where this branch's working copy is, when `finish` will forget it: the
    /// path itself, or the directory a symbolic link there points at.
    working_copy: Option<PathBuf>,
    /// The directory a symbolic link at the path leads to, where that is the
    /// one `start` opened as this branch's workspace: the disposal removes it,
    /// then the link.
    linked: Option<PathBuf>,
    /// The device and inode of the directory read at the path, through any
    /// symbolic link there: the one directory the disposal may remove
    /// ([`remove_tree`]).
    checked: Option<FileId>,
    /// The device and inode of the symbolic link itself at the path, where
    /// one is there: the one link the disposal may remove ([`remove_linked`]).
    link: Option<FileId>,
    /// The forced finish's provenance, when `--force` went over a live process.
    over_live_users: Option<String>,
}

/// The directory this finish reads as the branch's workspace, and what the
/// read-only checks found there, before the claim is touched: a refusal
/// leaves everything as it was. Where it `disposes` of the workspace, the
/// directory is the one jj's record names, held to the one `start` opened
/// where it recorded that ([`finish_directory`]). A release over another
/// owner's claim reads their workspace at its path too: `knives start`
/// refuses to adopt a workspace whose state jj cannot read, so releasing
/// the claim over one would leave the branch closed to everybody.
fn read_workspace(
    finishing: &Finishing<'_>,
    store: &Store,
    disposes: bool,
) -> Result<(PathBuf, Cleared), Exit> {
    let (fork, target) = (finishing.fork, finishing.target);
    let stamp = store.workspace_stamp(target);
    let directory = if disposes {
        finish_directory(fork, &target.branch, stamp)?
    } else {
        workspace_path(fork, &target.branch)
    };
    let cleared = clear_workspace(finishing, &directory, (disposes, stamp))?;
    Ok((directory, cleared))
}

/// Which directory this finish disposes of: the one jj's record leads to
/// (`workspace_path`, `src/commands/start.rs`), held to the one `start`
/// opened as the branch's workspace where it recorded that (`stamp`). `Err`
/// carries the exit after the refusal is printed, before anything changed.
///
/// jj's record names one directory read through each spelling of the
/// checkout (`recorded_workspaces`, `src/commands/start.rs`). Where `start`
/// recorded its directory, that directory is the workspace wherever the
/// record finds it, and a directory the record leads to in its place is not:
/// a copy, or one made since, is refused, as a record that leads away from
/// the directory `start` opened while that directory is still there. Where
/// `start` recorded nothing (a claim an older knives took), two directories
/// the record leads to are refused, since nothing says which is the claim's.
///
/// The paths are jj's record and `start`'s, which whichever session made the
/// workspace chose, so the refusals print them escaped
/// ([`inline_human_text`]).
fn finish_directory(
    fork: &Fork<'_>,
    branch: &BranchName,
    stamp: Option<&WorkspaceStamp>,
) -> Result<PathBuf, Exit> {
    let located = workspace_path(fork, branch);
    let recorded = knives::commands::start::recorded_workspaces(fork, branch);
    let shown = |path: &Path| inline_human_text(&path.display().to_string());
    let Some(stamp) = stamp else {
        if let [_, _, ..] = recorded.as_slice() {
            let listed: Vec<String> = recorded.iter().map(|path| shown(path)).collect();
            eprintln!(
                "{}/{branch}: jj's record of its workspace, read through each path of the \
                 checkout {}, leads to {} directories that are each this checkout's workspace \
                 {}: {}; nothing says which is the claim's, so nothing was changed\nremove the \
                 copies that are not, then finish again",
                fork.name,
                shown(&fork.checkout.path),
                recorded.len(),
                knives::commands::wip::workspace_for(branch.as_str()),
                listed.join(", ")
            );
            return Err(Exit::Incomplete);
        }
        return Ok(located);
    };
    let is_stamped = |path: &Path| FileId::of(path).is_some_and(|id| stamp.names(id));
    if let Some(stamped) = recorded.iter().find(|path| is_stamped(path)) {
        return Ok(stamped.clone());
    }
    if is_stamped(&located) {
        return Ok(located);
    }
    // A symbolic link at the path is judged where it is read, with the
    // directory it leads to named ([`clear_workspace`]).
    if std::fs::symlink_metadata(&located).is_ok_and(|found| found.file_type().is_symlink()) {
        return Ok(located);
    }
    let refusal = if is_stamped(&stamp.path) {
        Some(format!(
            "jj's record of its workspace leads to {}, not to {}, the directory `knives start` \
             opened as its workspace, which is still there",
            shown(&located),
            shown(&stamp.path)
        ))
    } else {
        let name =
            knives::ids::WorkspaceName::new(knives::commands::wip::workspace_for(branch.as_str()));
        knives::jj::is_workspace_named(&located, &fork.checkout.path, &name)
            .then(|| not_the_one_opened(&located, stamp))
    };
    let Some(refusal) = refusal else {
        return Ok(located);
    };
    refuse_other_directory(fork, branch, &refusal);
    Err(Exit::Incomplete)
}

/// Why `directory`, this branch's workspace by name, is not the one `start`
/// opened as its workspace (`stamp`). The paths are jj's record and
/// `start`'s, so they are escaped ([`inline_human_text`]).
fn not_the_one_opened(directory: &Path, stamp: &WorkspaceStamp) -> String {
    format!(
        "{} is not the directory `knives start` opened as its workspace at {}: it is a copy of \
         it, or one made since",
        inline_human_text(&directory.display().to_string()),
        inline_human_text(&stamp.path.display().to_string())
    )
}

/// Prints the refusal of a directory other than the one `start` opened as
/// this branch's workspace, which says why (`refusal`), and how to go on.
fn refuse_other_directory(fork: &Fork<'_>, branch: &BranchName, refusal: &str) {
    eprintln!(
        "{}/{branch}: {refusal}; nothing was changed\n`knives start {}` from the directory to \
         keep takes it as the workspace, and finish then disposes of that one",
        fork.name,
        knives::ledger::shell_word(branch.as_str())
    );
}

/// Reads what is at `directory` and finds this branch's working copy there,
/// then checks that no other process still works in it. A workspace of this
/// repository whose state cannot be read is refused: it cannot be snapshotted,
/// so it must not be forgotten. Where this finish `disposes` of the workspace
/// (it displaced no other owner), the mount table is read first: a directory
/// that holds a mount is refused, as removing it would delete what is
/// mounted there ([`refuse_mounts_within`]), and so is a missing one a
/// covered mount may hide ([`refuse_covered`]), or one `start` recorded
/// that is not known to be gone ([`refuse_unless_gone`]). The directory read
/// here is the one the disposal removes ([`Cleared::checked`]), so where
/// `start` recorded which directory it opened (`stamp`), any other at the
/// path is refused, as [`finish_directory`] refuses one. A symbolic link
/// there is followed only to the directory `start` opened as the workspace,
/// which the disposal removes with the link; a link to any other directory
/// is refused ([`refuse_link`]). `Err` carries the exit after the refusal is
/// printed.
fn clear_workspace(
    finishing: &Finishing<'_>,
    directory: &Path,
    (disposes, stamp): (bool, Option<&WorkspaceStamp>),
) -> Result<Cleared, Exit> {
    let (fork, options) = (finishing.fork, finishing.options);
    let branch = &finishing.target.branch;
    let checkout = &fork.checkout.path;
    let workspace =
        knives::ids::WorkspaceName::new(knives::commands::wip::workspace_for(branch.as_str()));
    // Read what is at the path before writing anything to the repository: a jj
    // that refused to load a forgotten workspace's state would otherwise leave
    // the directory forgotten and unremovable. A path this code cannot even
    // look at is not an empty one: something may be there with work in it.
    let read = std::fs::metadata(directory);
    let checked = read.as_ref().ok().map(|found| FileId {
        device: found.dev(),
        inode: found.ino(),
    });
    let link = link_at(directory);
    let identity = match read {
        Ok(_) => Some(knives::jj::workspace_identity(directory, checkout)),
        // Nothing there, or a link to nothing: neither holds work, and the
        // link is reported where the registration it leaves behind is.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => Some(WorkspaceIdentity::Unreadable(error.to_string())),
    };
    // When the workspace at the path is this branch's own, the directory is the
    // evidence: jj's record of where it lives can be missing (made before jj
    // recorded paths) or stale (moved by hand).
    let present = identity.as_ref() == Some(&WorkspaceIdentity::Ours(workspace.clone()));
    // The directory read here is the one the disposal removes, so it is the
    // one `start` opened ([`finish_directory`]), and not one put at the path
    // since that was read.
    if let Some(stamp) = stamp
        && disposes
        && present
    {
        refuse_unless_opened(fork, branch, directory, (stamp, checked))?;
    }
    if disposes && identity.is_none() {
        refuse_covered(fork, branch, directory)?;
    }
    if disposes && present && options.cleanup {
        refuse_mounts_within(fork, branch, directory)?;
    }
    // A symbolic link is judged by where the whole chain of links lands: this
    // branch's workspace there is snapshotted there before its name is
    // forgotten, and one whose state cannot be read is refused as if it sat at
    // the path.
    let landed = match &identity {
        Some(WorkspaceIdentity::SymbolicLink(_)) => match directory.canonicalize() {
            Ok(target) => Some((knives::jj::workspace_identity(&target, checkout), target)),
            // A link to nothing has nothing to snapshot. A link this code
            // cannot follow for any other reason may lead to work.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => Some((
                WorkspaceIdentity::Unreadable(error.to_string()),
                directory.to_owned(),
            )),
        },
        _ => None,
    };
    let (resolved, at) = match &landed {
        Some((resolved, target)) => (Some(resolved), target.as_path()),
        None => (identity.as_ref(), directory),
    };
    let working_copy = match resolved {
        Some(WorkspaceIdentity::Ours(name)) if *name == workspace => Some(at.to_owned()),
        Some(WorkspaceIdentity::Unreadable(detail)) => {
            // The path is where the workspace landed on disk, the checkout is
            // the one found for this fork, and the detail is jj's own, which
            // prints more than one line: all three go out escaped
            // ([`inline_human_text`] and
            // [`knives::ledger::problem_human_text`]).
            eprintln!(
                "{}/{branch}: {} is a workspace of {} whose working-copy state could not be read \
                 ({}); it cannot be snapshotted, so it is not forgotten; nothing was changed",
                fork.name,
                inline_human_text(&at.display().to_string()),
                inline_human_text(&checkout.display().to_string()),
                knives::ledger::problem_human_text(detail),
            );
            return Err(Exit::Incomplete);
        }
        _ => None,
    };
    // With nothing of the workspace at the path, it is forgotten only where
    // nothing says that the directory `start` opened survives.
    if let Some(stamp) = stamp
        && disposes
        && !present
        && !matches!(identity, Some(WorkspaceIdentity::SymbolicLink(_)))
    {
        refuse_unless_gone(fork, branch, directory, stamp)?;
    }
    // A link at the path leads to the workspace `start` opened, which goes
    // with the link, or it is refused: no finish forgets a workspace and
    // leaves its directory behind a link.
    let linked = match (&identity, &landed) {
        (Some(WorkspaceIdentity::SymbolicLink(_)), Some((_, target))) if disposes => {
            let opened = working_copy.is_some()
                && checked.is_some_and(|id| stamp.is_some_and(|stamp| stamp.names(id)));
            if !opened {
                refuse_link(
                    fork,
                    branch,
                    (directory, target),
                    (stamp, working_copy.is_some()),
                );
                return Err(Exit::Incomplete);
            }
            if options.cleanup {
                refuse_mounts_within(fork, branch, target)?;
            }
            Some(target.clone())
        }
        _ => None,
    };
    let over_live_users = match &working_copy {
        Some(working_copy) => live_users_gate(fork, branch, working_copy, options)?,
        None => None,
    };
    Ok(Cleared {
        identity,
        present: present || linked.is_some(),
        working_copy,
        linked,
        checked,
        link,
        over_live_users,
    })
}

/// The device and inode of the symbolic link itself at `path`, where one is
/// there.
fn link_at(path: &Path) -> Option<FileId> {
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|found| found.file_type().is_symlink())
        .map(|found| FileId {
            device: found.dev(),
            inode: found.ino(),
        })
}

/// Refuses `directory`, this branch's workspace by name, read there as
/// `checked`, unless it is the directory `start` opened as the workspace
/// (`stamp`). `Err` carries the exit after the refusal is printed.
fn refuse_unless_opened(
    fork: &Fork<'_>,
    branch: &BranchName,
    directory: &Path,
    (stamp, checked): (&WorkspaceStamp, Option<FileId>),
) -> Result<(), Exit> {
    if checked.is_some_and(|id| stamp.names(id)) {
        return Ok(());
    }
    refuse_other_directory(fork, branch, &not_the_one_opened(directory, stamp));
    Err(Exit::Incomplete)
}

/// Refuses to remove `directory`, this branch's workspace, while the mount
/// table lists a mount at or below it other than the one it is reached
/// through ([`knives::spelling::mounts_within`]): a recursive removal would
/// descend into it and delete the files of another filesystem, or of another
/// owner's directory bound there, before the kernel refused the mount point
/// itself. A table that cannot be read is refused too: nothing then says
/// that no mount is there.
///
/// The paths are jj's record and the mount table's, which other sessions
/// and the system wrote, so the refusal prints them escaped
/// ([`inline_human_text`], and [`knives::ledger::problem_human_text`] for the
/// system's error).
fn refuse_mounts_within(
    fork: &Fork<'_>,
    branch: &BranchName,
    directory: &Path,
) -> Result<(), Exit> {
    let shown = inline_human_text(&directory.display().to_string());
    let reason = match knives::spelling::mounts_within(directory) {
        Ok(mounts) if mounts.is_empty() => return Ok(()),
        Ok(mounts) => format!(
            "{shown} holds a mount at {}: removing the directory would delete what is mounted \
             there",
            mounts
                .iter()
                .map(|mount| inline_human_text(&mount.display().to_string()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Err(error) => format!(
            "the mount table could not be read to see whether {shown} holds a mount ({})",
            knives::ledger::problem_human_text(&error.to_string())
        ),
    };
    eprintln!(
        "{}/{branch}: {reason}; nothing was changed\nunmount it and finish again, or use \
         `knives finish {} --no-cleanup` to keep the directory",
        fork.name,
        knives::ledger::shell_word(branch.as_str())
    );
    Err(Exit::Incomplete)
}

/// Refuses to forget this branch's workspace for a `directory` that is
/// missing where the mount table lists a mount at, above or below it that a
/// later mount covers ([`knives::spelling::covered_mounts`]): the directory
/// may be on disk under the covered mount, out of this process's sight, and
/// a forget would leave it there with no registration and no claim. A
/// mount table that cannot be read refuses too: nothing then says whether a
/// mount covers it ([`table_unread`]).
///
/// The paths are jj's record and the mount table's, so the refusal prints
/// them escaped ([`inline_human_text`]).
fn refuse_covered(fork: &Fork<'_>, branch: &BranchName, directory: &Path) -> Result<(), Exit> {
    let shown = inline_human_text(&directory.display().to_string());
    let covered = match knives::spelling::covered_mounts(directory) {
        Ok(covered) => covered,
        Err(error) => {
            eprintln!(
                "{}/{branch}: nothing is at {shown}, and {}; the workspace is not forgotten, and \
                 nothing was changed\n{TABLE_HINT}",
                fork.name,
                table_unread("what holds it", &error)
            );
            return Err(Exit::Incomplete);
        }
    };
    if covered.is_empty() {
        return Ok(());
    }
    eprintln!(
        "{}/{branch}: nothing is at {}, but the mount at {} that may hold it is covered by a \
         later mount and cannot be reached from here; the workspace is not forgotten, and \
         nothing was changed",
        fork.name,
        shown,
        covered
            .iter()
            .map(|mount| inline_human_text(&mount.display().to_string()))
            .collect::<Vec<_>>()
            .join(", ")
    );
    Err(Exit::Incomplete)
}

/// How a refusal goes on where the mount table could not be read.
const TABLE_HINT: &str = "finish again where `/proc/self/mountinfo` can be read";

/// Why a finish cannot tell whether a mount made since covers `place`: the
/// mount table says that, and its read failed with `error`, the system's
/// text, which goes out escaped ([`inline_human_text`]).
fn table_unread(place: &str, error: &std::io::Error) -> String {
    format!(
        "the mount table could not be read ({}), so whether a mount made since covers {place} \
         is not known",
        inline_human_text(&error.to_string())
    )
}

/// Refuses to forget this branch's workspace where nothing of it is at
/// `directory`, the path jj's record leads to, while the directory `start`
/// opened as the workspace (`stamp`) is not known to be gone: it is still
/// where it was, which a link at the path no longer leads to, or a mount
/// made at or above where it was may cover it, since that place now lies
/// elsewhere on disk ([`knives::spelling::placement`]), or the mount table
/// that says where it lies cannot be read ([`table_unread`]). A forget would
/// leave it with no registration and no claim. Where the path leads to that
/// directory itself, it is judged there as before.
///
/// The paths are jj's record, `start`'s and the mount table's, which other
/// sessions and the system wrote, so the refusal prints them escaped
/// ([`inline_human_text`]).
fn refuse_unless_gone(
    fork: &Fork<'_>,
    branch: &BranchName,
    directory: &Path,
    stamp: &WorkspaceStamp,
) -> Result<(), Exit> {
    let shown = |path: &Path| inline_human_text(&path.display().to_string());
    let opened_at = |path: &Path| FileId::of(path).is_some_and(|id| stamp.names(id));
    if opened_at(directory) {
        return Ok(());
    }
    let opened = stamp.resolved.as_deref().unwrap_or(&stamp.path);
    let (reason, hint) = if opened_at(opened) {
        (
            format!(
                "{} does not lead to {}, the directory `knives start` opened as its workspace, \
                 which is still there",
                shown(directory),
                shown(opened)
            ),
            format!(
                "make {} lead to it again (link it there, or move it back), then finish again",
                shown(directory)
            ),
        )
    } else {
        match knives::spelling::placement(opened) {
            Err(error) => (
                format!(
                    "nothing of its workspace is at {}, and {}",
                    shown(directory),
                    table_unread(
                        &format!("{}, where `knives start` opened it,", shown(opened)),
                        &error
                    )
                ),
                TABLE_HINT.to_owned(),
            ),
            Ok(Some((now, point))) => match covering(fork, branch, stamp, (&now, &point)) {
                Some((why, hint)) => (
                    format!(
                        "nothing of its workspace is at {}, and {}, where `knives start` opened \
                         it, {why}",
                        shown(directory),
                        shown(opened),
                    ),
                    hint,
                ),
                None => return Ok(()),
            },
            Ok(None) => return Ok(()),
        }
    };
    eprintln!(
        "{}/{branch}: {reason}; the workspace is not forgotten, and nothing was changed\n{hint}",
        fork.name
    );
    Err(Exit::Incomplete)
}

/// Why the mount at `point`, which the directory `start` opened (`stamp`) is
/// reached through now, at `now` on its filesystem, may cover that
/// directory, and how to go on ([`uncover_hint`]); `None` where nothing says
/// it does. Where `start` recorded where the directory lay, a mount made at
/// or above it since has moved that place. Where it recorded nothing (the
/// mount table could not be read), the place is on a mount other than the
/// checkout's, which may be one made since.
///
/// The mount point and the checkout are the mount table's and the
/// registry's, so they are escaped ([`inline_human_text`]).
fn covering(
    fork: &Fork<'_>,
    branch: &BranchName,
    stamp: &WorkspaceStamp,
    (now, point): (&knives::spelling::Placement, &Path),
) -> Option<(String, String)> {
    let shown = |path: &Path| inline_human_text(&path.display().to_string());
    match stamp.placed_as(now) {
        Some(true) => None,
        Some(false) => Some((
            format!(
                "is reached through the mount at {} now, which may cover it",
                shown(point)
            ),
            uncover_hint(branch),
        )),
        None => {
            let checkout = knives::spelling::placement(&fork.checkout.path)
                .ok()
                .flatten();
            let beside = checkout
                .is_some_and(|(there, served)| there.device == now.device && served == point);
            (!beside).then(|| {
                (
                    format!(
                        "is reached through the mount at {}, not the one the checkout {} is on, \
                         and `knives start` recorded no mount for it, so that mount may cover it",
                        shown(point),
                        shown(&fork.checkout.path)
                    ),
                    uncover_hint(branch),
                )
            })
        }
    }
}

/// How a refusal goes on where a mount may cover the directory `start`
/// opened: unmount what covers it; or, where nothing does and the directory
/// is gone, rebuild the workspace, which `start` records with where it lies,
/// so that `finish` disposes of that one. A plain `start` records nothing
/// for a workspace that is not at its path, and leaves the record as it is.
fn uncover_hint(branch: &BranchName) -> String {
    format!(
        "unmount what covers it, then finish again; where nothing covers it, `knives start {} \
         --force --why \"…\"` rebuilds the workspace and records where it is, and finish then \
         disposes of it",
        knives::ledger::shell_word(branch.as_str())
    )
}

/// Refuses to dispose of the workspace behind the symbolic link `link`,
/// which leads to `target`, a directory other than the one `start` opened as
/// this branch's workspace (`stamp`), or where `start` recorded none: what
/// the link leads to is not known to be the claim's, and a finish that
/// forgot the workspace would leave it on disk. `workspace` says whether
/// `target` is this branch's workspace, which `knives start` can take.
///
/// The paths are jj's record, the link's target and `start`'s record, which
/// whichever session made them chose, so the refusal prints them escaped
/// ([`inline_human_text`]).
fn refuse_link(
    fork: &Fork<'_>,
    branch: &BranchName,
    (link, target): (&Path, &Path),
    (stamp, workspace): (Option<&WorkspaceStamp>, bool),
) {
    let shown = |path: &Path| inline_human_text(&path.display().to_string());
    let opened = stamp.map_or_else(
        || {
            "known to be its workspace: `knives start` recorded no directory for this claim"
                .to_owned()
        },
        |stamp| {
            format!(
                "the directory `knives start` opened as its workspace at {}",
                shown(&stamp.path)
            )
        },
    );
    let hint = if workspace {
        format!(
            "`knives start {}` takes the directory the link leads to as the workspace, and \
             finish then removes it and the link",
            knives::ledger::shell_word(branch.as_str())
        )
    } else {
        "remove the link, then finish again".to_owned()
    };
    eprintln!(
        "{}/{branch}: {} is a symbolic link to {}, which is not {opened}; the workspace is not \
         forgotten, and nothing was changed\n{hint}",
        fork.name,
        shown(link),
        shown(target)
    );
}

/// A working copy jj would not snapshot whole, and where it sits.
struct NotSnapshotted {
    at: PathBuf,
    refused: knives::jj::JjError,
}

/// Snapshots this branch's working copy into jj before it is forgotten. A
/// working copy with changes or a description is named at once, before
/// anything can fail on the way to removing it: jj keeps it when it forgets
/// the workspace. An empty, undescribed one holds no work, and jj abandons it
/// at the forget unless something else holds it, so it is returned to be
/// named once the disposal is done, and only where it is still visible
/// ([`name_if_still_visible`]). A snapshot that fails or leaves something out
/// leaves the workspace as it is and the disposal undone; what jj did
/// snapshot stays in its commit, and the claim is handed back either way.
fn keep_working_copy(
    fork: &Fork<'_>,
    branch: &BranchName,
    working_copy: Option<&Path>,
) -> Result<Option<WorkingCopySnapshot>, NotSnapshotted> {
    let Some(working_copy) = working_copy else {
        return Ok(None);
    };
    match knives::jj::snapshot_workspace(working_copy) {
        Ok(kept) if kept.discardable => Ok(Some(kept)),
        Ok(kept) => {
            println!("{}/{branch}: its working copy is kept as {kept}", fork.name);
            Ok(None)
        }
        Err(refused) => Err(NotSnapshotted {
            at: working_copy.to_owned(),
            refused,
        }),
    }
}

/// Names `empty`, this branch's empty, undescribed working copy, as kept
/// where it is still visible once the disposal is done: where a bookmark,
/// another workspace or a commit on it held it when jj forgot the workspace,
/// or where the workspace was not forgotten. Where jj abandoned it, nothing is
/// said: it held no work. A read that fails names nothing, says so on stderr,
/// and changes no exit; jj's detail prints more than one line, so it goes out
/// escaped ([`problem_human_text`]).
fn name_if_still_visible(fork: &Fork<'_>, branch: &BranchName, empty: &WorkingCopySnapshot) {
    let commit = CommitId::new(empty.commit.as_str());
    match Repo::open(&fork.checkout.path).and_then(|repo| repo.is_visible(&commit)) {
        Ok(true) => println!(
            "{}/{branch}: its working copy is kept as {empty}",
            fork.name
        ),
        Ok(false) => {}
        Err(error) => eprintln!(
            "{}/{branch}: could not read whether its empty working copy, {empty}, is kept: {}",
            fork.name,
            problem_human_text(&error.to_string())
        ),
    }
}

/// Moves this process's current directory to `checkout` where it is inside
/// `directory`, which `finish` is about to remove (`finish` run from inside
/// the workspace it hands back): every later step, the sweep of a release's
/// earlier writes among them ([`sweep_earlier_writes`]), then runs in a
/// directory that exists, as it does when `finish` runs from the checkout.
/// As where the send of the ledger entries finds its directory gone
/// (`src/main.rs`), a move that fails is no error of its own: a later step
/// that then cannot open the repository says so. Both directories are spelled
/// canonically ([`knives::spelling::canonical`]): the current one is spelled by
/// whichever mount the caller entered through.
fn leave_before_removal(directory: &Path, checkout: &Path) {
    let inside = match (
        std::env::current_dir(),
        knives::spelling::canonical(directory),
    ) {
        (Ok(current), Ok(directory)) => knives::spelling::canonical(&current)
            .unwrap_or(current)
            .starts_with(directory),
        _ => false,
    };
    if inside {
        let _ = std::env::set_current_dir(checkout);
    }
}

/// Whether anything else on this machine still works in `directory`: a
/// process (not this one, its ancestors, or its own harness's) with its working
/// directory or an open file there. `Ok` to go on, carrying the forced finish's
/// provenance when `--force` went over one.
///
/// The same list of processes goes two ways, and only one of them is escaped:
/// a command line comes from `/proc/<pid>/cmdline` of a process this caller
/// did not start, so the refusal a terminal reads escapes it
/// ([`inline_human_text`]), as `knives start`'s refusal escapes these same
/// lines (`claim_evidence`, `src/commands/start.rs`), while the forced
/// finish's provenance keeps it raw as [`forced_release_event`] keeps the raw
/// owner, because the entry is the durable record and its reader escapes it
/// when it prints it.
///
/// The directory is where this branch's working copy landed on disk: the
/// path jj recorded for the workspace when it has one (`workspace_path`,
/// `src/commands/start.rs`), or what a symbolic link there points at. Either
/// way another session chose it, so the refusal prints it escaped too.
fn live_users_gate(
    fork: &Fork<'_>,
    branch: &BranchName,
    directory: &Path,
    options: &FinishOptions<'_>,
) -> Result<Option<String>, Exit> {
    let users = knives::liveness::others_using(directory);
    if users.is_empty() {
        return Ok(None);
    }
    let list = users
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    if let Some(why) = options.why.filter(|_| options.force) {
        return Ok(Some(format!(
            "finished by force while in use by {list}: {why}"
        )));
    }
    let shown = inline_human_text(&list);
    eprintln!(
        "{}/{branch}: {} is in use by {shown}; finishing would take the directory from under \
         it\nuse `knives finish {} --force --why \"…\"` once it is done",
        fork.name,
        inline_human_text(&directory.display().to_string()),
        knives::ledger::shell_word(branch.as_str())
    );
    Err(Exit::Usage)
}

/// The Git side of a workspace whose directory is now gone: `jj workspace
/// forget` unlinks the worktree it registered, but a directory that vanished
/// before the forget leaves git's `.git/worktrees/<name>` entry behind, locked
/// or prunable, and the next `start` at that path would fail on it. One that
/// stays because something else now sits at the path is named, with what is
/// there, so the failing `start` is not a surprise.
///
/// This note goes on the disposal line a terminal reads: the directory is
/// the path jj recorded for the workspace when it has one (`workspace_path`,
/// `src/commands/start.rs`), what sits there is read off disk, a link's
/// target among it, and the failure is git's own text, which prints more
/// than one line, so all three go out escaped ([`inline_human_text`] and
/// [`knives::ledger::problem_human_text`]).
fn stale_worktree_note(checkout: &Path, directory: &Path) -> String {
    match remove_finished_worktree(checkout, directory) {
        Ok(StaleRegistration::Removed) => "; stale Git worktree registration removed".to_owned(),
        Ok(StaleRegistration::None | StaleRegistration::Locked) => String::new(),
        Ok(StaleRegistration::Occupied) => format!(
            "; {} is {}, so its stale Git worktree registration was not cleared",
            inline_human_text(&directory.display().to_string()),
            inline_human_text(&path_occupant(directory))
        ),
        Err(error) => format!(
            "; Git worktree registration not cleared ({})",
            knives::ledger::problem_human_text(&error.to_string())
        ),
    }
}

/// What became of the branch's workspace registration.
enum Registration {
    Forgotten,
    /// jj never knew the name; `jj workspace forget` would have exited 0 anyway,
    /// and saying "forgotten" would let a reader believe a registration was cleared.
    NotRegistered,
    /// jj recorded the name at another path, where a same-named workspace is
    /// live; forgetting the name would take that one over, so it is kept.
    Elsewhere(PathBuf),
    /// The forget failed, or the checkout could not be opened to ask. Reported,
    /// not an error: the claim is already released by the time this runs, and the
    /// ownership decision never needed the checkout.
    Failed(String),
    /// Kept because the directory is still there after its removal: jj and
    /// the next `finish` still need to know where it is.
    Kept,
}

/// The disposal line a terminal reads. The path is the one jj recorded for
/// the name and the detail is jj's own text, which prints more than one line,
/// so both go out escaped ([`inline_human_text`] and
/// [`knives::ledger::problem_human_text`]).
impl std::fmt::Display for Registration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forgotten => f.write_str("forgotten"),
            Self::NotRegistered => f.write_str("was not registered"),
            Self::Elsewhere(path) => write!(
                f,
                "not forgotten (it is registered at {}; finish or forget it there)",
                inline_human_text(&path.display().to_string())
            ),
            Self::Failed(detail) => write!(
                f,
                "not forgotten ({})",
                knives::ledger::problem_human_text(detail)
            ),
            Self::Kept => f.write_str(
                "not forgotten (its directory is still there; finish again once it can be \
                 removed)",
            ),
        }
    }
}

/// What `finish` is to do with the branch's workspace registration, read
/// before anything is removed: forget it, or leave it as it is for the
/// reason given.
enum Planned {
    Forget,
    Settled(Registration),
}

/// Whether to forget `workspace` in jj. Unless `present` — this branch's
/// workspace sits at `directory` — the name is forgotten only where jj
/// recorded it at `directory`: elsewhere it is a live same-named workspace,
/// and a record jj cannot give is not proof either way.
fn plan_registration(checkout: &Path, workspace: &str, directory: &Path, present: bool) -> Planned {
    match Repo::open(checkout).and_then(|repo| repo.workspaces()) {
        Err(error) => Planned::Settled(Registration::Failed(error.to_string())),
        Ok(names) if !names.iter().any(|(name, _)| name.as_str() == workspace) => {
            Planned::Settled(Registration::NotRegistered)
        }
        Ok(_) => {
            let elsewhere = if present {
                Ok(None)
            } else {
                knives::jj::workspace_recorded_elsewhere(checkout, workspace, directory)
            };
            match elsewhere {
                Err(error) => Planned::Settled(Registration::Failed(error.to_string())),
                Ok(Some(elsewhere)) => Planned::Settled(Registration::Elsewhere(elsewhere)),
                Ok(None) => Planned::Forget,
            }
        }
    }
}

/// The claim gate of a fork that shares no ledger, where the claim is this
/// machine's state file's alone.
fn finish_claim_gate(finishing: &Finishing<'_>, store: &Store) -> anyhow::Result<FinishClaimGate> {
    let Finishing {
        fork,
        target,
        options,
        bound,
        ..
    } = *finishing;
    let Some(claim) = store.claim_of(target) else {
        return unheld_gate(finishing, store);
    };
    let cwd = std::env::current_dir()?;
    let identity = current_identity(bound)?;
    let (decision, refused) = release_decision(&ClaimContext {
        held: vec![claim],
        identity: &identity,
        in_claimed_workspace: possesses(&cwd, fork, &target.branch),
        machine: None,
    });
    let Some(refused) = refused else {
        return Ok(holder_place_gate(finishing, store, claim, Lease::default()));
    };
    let last_seen = knives::seen::last_seen_in(refused, &fork.checkout.path, &knives::seen::load());
    if !options.force {
        return Ok(refuse_held(&Refusal {
            target,
            ledger: read_ledger(store, &target.repo),
            identity: &identity,
            claim: refused,
            context: render_claim_context(refused, None, Some(last_seen), jiff::Timestamp::now()),
            anonymous: decision == ClaimDecision::RefuseAnonymous,
        }));
    }
    let why = forced_why(options)?;
    Ok(FinishClaimGate::Continue(forced_release(
        refused,
        &identity,
        Sighting::Seen(last_seen),
        why,
    )))
}

/// What the release of a claim goes through, where the fork shares its
/// ledger: the ledger's claim commit as the gate read it, which the release
/// is leased on where it holds one, and the machine name of the ledger git
/// directory the claim is read through. Neither, on a fork that keeps its
/// claims to itself.
#[derive(Default)]
struct Lease<'m> {
    commit: Option<CommitId>,
    machine: Option<&'m str>,
}

/// The gate of the claim's own holder handing it back: refused where it
/// was taken in a place whose processes this one cannot see ([`place_gate`]).
/// Where it goes on, the release is leased on the claim commit of `lease`.
fn holder_place_gate(
    finishing: &Finishing<'_>,
    store: &Store,
    claim: &Claim,
    lease: Lease<'_>,
) -> FinishClaimGate {
    // The holder's finish is a release, which writes the ledger: with the
    // fork's ledger unreadable here it goes on only to fail on that in
    // `run_finish`, naming it as it always has, rather than being refused
    // for the place first.
    if store.unreadable(&finishing.target.repo).is_some() {
        return FinishClaimGate::Continue(Released {
            on_ledger: lease.commit,
            ..Released::default()
        });
    }
    place_gate(claim, finishing.target, finishing.options, lease)
}

/// The reason a forced finish gives, which `--force` requires.
fn forced_why<'o>(options: &FinishOptions<'o>) -> anyhow::Result<&'o str> {
    options
        .why
        .ok_or_else(|| anyhow::anyhow!("--force requires --why"))
}

/// [`decide`] for a caller handing back the claims `weighed` holds, with
/// the claim that refuses it, where one does.
///
/// Standing in the directory is evidence enough to take work up again,
/// never to hand back a claim taken under another name: after a takeover
/// the directory belongs to the new holder, and the finish an agent runs
/// from inside it would otherwise release that holder's claim and remove
/// the directory under it ([`possession_permits_release`]).
fn release_decision<'a>(weighed: &ClaimContext<'a>) -> (ClaimDecision, Option<&'a Claim>) {
    match decide(weighed) {
        ClaimDecision::Resume { possession: true } => weighed
            .held
            .iter()
            .copied()
            .find(|claim| !possession_permits_release(claim, weighed.identity))
            .map_or(
                (ClaimDecision::Resume { possession: true }, None),
                |claim| (ClaimDecision::RefuseHeld, Some(claim)),
            ),
        decision @ (ClaimDecision::RefuseAnonymous | ClaimDecision::RefuseHeld) => {
            (decision, refusing(weighed))
        }
        decision @ (ClaimDecision::Resume { possession: false } | ClaimDecision::Take) => {
            (decision, None)
        }
    }
}

/// What a forced release of `claim`, another owner's, leaves for the
/// entry: whose claim it ended, with its `sighting` ([`sighting_provenance`]),
/// and the holder it displaced, with that sighting only where its activity
/// can be read here.
fn forced_release(
    claim: &Claim,
    identity: &Identity,
    sighting: Sighting<'_>,
    why: &str,
) -> Released {
    Released {
        text: Some(forced_release_event(
            claim,
            &sighting_provenance(sighting),
            why,
        )),
        displaced: Displaced::over(claim, identity, sighting.last_seen()),
        ..Released::default()
    }
}

/// The claim gate of a `finish`. On a fork that shares no ledger it is that
/// of this machine's state file ([`finish_claim_gate`]); on one that shares
/// its ledger, it weighs the ledger's claim, read under the branch's lock,
/// and a local claim an older knives left in this machine's state file, as
/// `start` weighs them ([`SharedClaims`], [`release_decision`]).
///
/// A read that fails releases and removes nothing (exit 3). This machine's
/// copy of a ledger claim decides nothing: where the ledger holds no claim
/// now, the copy is removed and the caller's workspace disposed of, as for
/// a claim another owner ended; where the ledger holds another owner's
/// claim in place of the caller's own copy, the caller is told who holds
/// it and only the copy is removed. A holder is named as `start` names it
/// ([`shared_holder`]).
fn claim_gate(finishing: &Finishing<'_>, store: &Store) -> anyhow::Result<FinishClaimGate> {
    let Finishing {
        fork,
        target,
        options,
        bound,
        ledger,
    } = *finishing;
    let Some(ledger) = ledger else {
        return finish_claim_gate(finishing, store);
    };
    let held = match ledger_sweep::read_claim(&ledger.shared, &ledger.claim) {
        Ok(held) => held,
        Err(failure) => {
            eprintln!(
                "nothing was released: {}",
                unread_claim(&target.branch, &ledger.shared, &failure)
            );
            return Ok(FinishClaimGate::Refuse(Exit::Incomplete));
        }
    };
    let claims = SharedClaims::new(target, held, store.claim_of(target).cloned());
    let lease = claims.commit();
    let stale = claims.recorded.as_ref().filter(|copy| {
        copy.ledger_commit.is_some() && copy.ledger_commit.as_deref() != lease.map(CommitId::as_str)
    });
    if stale.is_some() && lease.is_none() {
        eprintln!("{}", no_claim_now(&target.branch));
        return Ok(FinishClaimGate::Lost);
    }
    if let Some((commit, Err(cause))) = &claims.ledger
        && !options.force
    {
        eprintln!(
            "{}\nuse `knives finish {} --force --why \"…\"` to release the claim",
            unreadable_holder(target, &ledger.claim, commit, cause),
            knives::ledger::shell_word(target.branch.as_str())
        );
        return Ok(FinishClaimGate::Refuse(Exit::Usage));
    }
    let here = ledger.shared.destination.machine.as_str();
    let identity = current_identity(bound)?;
    let cwd = std::env::current_dir()?;
    let (decision, refused) = release_decision(&ClaimContext {
        held: claims.present(),
        identity: &identity,
        in_claimed_workspace: possesses(&cwd, fork, &target.branch),
        machine: Some(here),
    });
    let Some(claim) = refused else {
        return holder_gate(finishing, store, &claims, ledger);
    };
    let machine = claimed_on(claim, here);
    let last_seen = claims
        .readable(claim, here)
        .then(|| knives::seen::last_seen_in(claim, &fork.checkout.path, &knives::seen::load()));
    if options.force {
        let why = forced_why(options)?;
        let sighting = last_seen.map_or(Sighting::Elsewhere(machine), Sighting::Seen);
        return Ok(FinishClaimGate::Continue(Released {
            on_ledger: lease.cloned(),
            ..forced_release(claim, &identity, sighting, why)
        }));
    }
    if claim.ledger_commit.is_some() && stale.is_some_and(|copy| copy.owner == identity.owner) {
        eprintln!(
            "{}",
            copy_superseded(
                &target.branch,
                &shared_holder(claim, machine, here, last_seen)
            )
        );
        return Ok(FinishClaimGate::StaleCopy);
    }
    Ok(refuse_held(&Refusal {
        target,
        ledger: read_ledger(store, &target.repo),
        identity: &identity,
        claim,
        context: shared_holder(claim, machine, here, last_seen),
        anonymous: decision == ClaimDecision::RefuseAnonymous,
    }))
}

/// The gate of a caller that every claim present on a fork that shares its
/// ledger permits to hand back: the holder's own finish, judged by where
/// the ledger's claim was taken, or the local claim where only that is
/// present ([`place_gate`]). With no claim whose holder can be read, a
/// claim commit on the ledger whose record does not read is released by
/// force, which the gate asked for, and with no claim at all this is a
/// finish of nothing ([`unheld_gate`]). A release it lets go on is leased
/// on the ledger's claim commit as the gate read it.
fn holder_gate(
    finishing: &Finishing<'_>,
    store: &Store,
    claims: &SharedClaims,
    ledger: &Ledgered<'_>,
) -> anyhow::Result<FinishClaimGate> {
    let Some(claim) = claims.on_ledger().or_else(|| claims.local()) else {
        let Some(commit) = claims.commit() else {
            return unheld_gate(finishing, store);
        };
        let why = forced_why(finishing.options)?;
        return Ok(FinishClaimGate::Continue(Released {
            text: Some(format!(
                "released the claim {} at {}, whose holder could not be read, by force: {why}",
                ledger.claim,
                commit.as_str()
            )),
            on_ledger: Some(commit.clone()),
            ..Released::default()
        }));
    };
    let machine = ledger.shared.destination.machine.as_str();
    let lease = Lease {
        commit: claims.commit().cloned(),
        machine: Some(machine),
    };
    let mut gate = holder_place_gate(finishing, store, claim, lease);
    // A local claim beside the ledger's, which an older knives left, goes
    // with the release ([`record_finish`]), so its own place must let it go
    // too: the ledger's claim taken in a boot that has ended says nothing of
    // a local one taken in another place of this boot. What its release
    // needed, `--force` too, is said beside the ledger claim's.
    if let FinishClaimGate::Continue(released) = &mut gate
        && claims.on_ledger().is_some()
        && let Some(local) = claims.local()
    {
        let lease = Lease {
            commit: None,
            machine: Some(machine),
        };
        match holder_place_gate(finishing, store, local, lease) {
            refused @ FinishClaimGate::Refuse(_) => return Ok(refused),
            FinishClaimGate::Continue(Released {
                text: Some(beside), ..
            }) => {
                released.text = Some(released.text.take().map_or_else(
                    || format!("of the claim an older knives kept here beside it: {beside}"),
                    |text| {
                        format!(
                            "{text}; of the claim an older knives kept here beside it: {beside}"
                        )
                    },
                ));
            }
            _ => {}
        }
    }
    Ok(gate)
}

/// A branch nobody holds: an ordinary finish of nothing, unless this fork's
/// ledger says another owner ended the caller's own claim on it. The caller
/// is told that first, because the claim it believed it still held is why it
/// is finishing at all; its own workspace is disposed of all the same.
///
/// A ledger that could not be read answers nothing here: the finish goes on
/// to fail on it in `run_finish`, naming it, before anything is touched. The
/// search is what would tell the caller that its claim was ended, and a
/// finish of nothing without it would report a claim that "was not held" and
/// remove the workspace of an owner that was never told why.
fn unheld_gate(finishing: &Finishing<'_>, store: &Store) -> anyhow::Result<FinishClaimGate> {
    let Finishing {
        target,
        options,
        bound,
        ..
    } = *finishing;
    if options.force {
        return Ok(FinishClaimGate::Continue(Released::default()));
    }
    let Ok(entries) = read_ledger(store, &target.repo) else {
        return Ok(FinishClaimGate::Continue(Released::default()));
    };
    let identity = current_identity(bound)?;
    let Some((change, lost)) = claim_ended(entries, &target.branch, &identity.owner) else {
        return Ok(FinishClaimGate::Continue(Released::default()));
    };
    eprintln!(
        "{}\nnobody holds {} now\nuse `knives start {}` to claim it again",
        displacement(target, &identity.owner, change, lost),
        target.key(),
        knives::ledger::shell_word(target.branch.as_str()),
    );
    Ok(FinishClaimGate::Lost)
}

/// `repo`'s ledger as the store read it, oldest first, or why it could not
/// be read. `run_finish` opens its store keeping a ledger it cannot read
/// ([`Store::open_each`]), on which every other ledger accessor
/// of the store panics, so the claim gate asks for the ledger only this way.
fn read_ledger<'a>(store: &'a Store, repo: &UpstreamName) -> Result<&'a [Entry], &'a LedgerError> {
    store
        .unreadable(repo)
        .map_or_else(|| Ok(store.ledger_entries(repo)), Err)
}

/// What a refusal of a claim this caller does not hold is decided from.
struct Refusal<'a> {
    target: &'a BranchTarget,
    /// This fork's ledger as the store read it, oldest first: what became of
    /// the caller's own claim is in it ([`claim_ended`]). Why it could not
    /// be read, where it could not: the refusal is given without the search.
    ledger: Result<&'a [Entry], &'a LedgerError>,
    identity: &'a Identity,
    claim: &'a Claim,
    /// The claim's holder as the refusal names it, with its last sighting:
    /// [`render_claim_context`] on a fork that shares no ledger, and on one
    /// that does, the words `start` names it in ([`shared_holder`]).
    context: String,
    /// Both sides resolved to an OS user name, which can never match.
    anonymous: bool,
}

/// Refuse a finish of a claim the caller does not hold, and say what to do
/// instead.
///
/// An owner whose own claim the ledger says was taken or released is told
/// that, and is never offered the `finish --force` line: that command would
/// release the live claim of whoever holds the branch now and leave it
/// claimed by nobody. Taking the branch back is `start --force`, which
/// records the change; releasing a gone agent's claim is what the other
/// refusal is for.
///
/// A ledger that could not be read is not searched: the caller gets the
/// refusal it would get with nothing found there, and one line saying the
/// ledger could not be read and why. The reason is text this process did not
/// write: a path, the operating system's error, or what a parser said of an
/// entry file the ledger pull may have brought from another machine, and it
/// can run over more than one line, so it goes out escaped
/// ([`knives::ledger::problem_human_text`]).
fn refuse_held(refusal: &Refusal<'_>) -> FinishClaimGate {
    let context = &refusal.context;
    let branch = &refusal.target.branch;
    // The branch is one shell word inside each command a person pastes.
    let word = knives::ledger::shell_word(branch.as_str());
    // The notice belongs to a caller another owner name displaced. A caller
    // whose own name holds the claim lost it to nobody: it is refused because
    // two identities of that name cannot be told apart, and telling it that
    // its claim was taken would name the branch it holds as somebody else's.
    if refusal.claim.owner != refusal.identity.owner
        && let Ok(entries) = refusal.ledger
        && let Some((change, lost)) = claim_ended(entries, branch, &refusal.identity.owner)
    {
        eprintln!(
            "{}\n{context}\nnothing was changed here: the workspace and its registration are \
             the holder's\nuse `knives start {word} --force --why \"…\"` to take the branch back",
            displacement(refusal.target, &refusal.identity.owner, change, lost),
        );
        return FinishClaimGate::Refuse(Exit::Findings);
    }
    let anonymous_note = if refusal.anonymous {
        "both sides are anonymous identities, so they can never match; "
    } else {
        ""
    };
    let unread = refusal.ledger.err().map_or_else(String::new, |error| {
        format!(
            "the fork's ledger could not be read, so it was not searched for who ended a claim \
             of yours on {branch} ({})\n",
            knives::ledger::problem_human_text(&error.to_string())
        )
    });
    eprintln!(
        "{anonymous_note}{context}\n{unread}use `knives finish {word} --force --why \"…\"` to \
         release the claim"
    );
    FinishClaimGate::Refuse(Exit::Usage)
}

/// What this fork's ledger says became of `owner`'s claim: who ended it,
/// how, when, and the reason that owner gave for ending it.
///
/// `change` is the change the entry recorded, as [`claim_ended`] matched it,
/// so each word here is the one its own change carries and a later search
/// cannot make this print a verb the entry never recorded.
///
/// Both owner names and the reason are text this process did not write, so
/// all three go to the terminal escaped ([`inline_human_text`]). `lost.owner`
/// and the reason come off a ledger entry, which the ledger pull may have
/// brought from another machine: an entry naming this caller as the owner it
/// displaced would otherwise send terminal control sequences to the caller's
/// own terminal. `owner` is this run's identity, and with no harness variable
/// set that name is read back from a claim in the state file
/// (`crate::commands::hook::owner_for`), which another session wrote. The
/// timestamp is escaped too: a ledger read already rejects an entry whose
/// `ts` no timestamp can be parsed from, but the `ts` is text another machine
/// wrote, and the escape keeps this line safe without depending on that parser.
fn displacement(target: &BranchTarget, owner: &str, change: ClaimChange, lost: &Entry) -> String {
    let verb = match change {
        ClaimChange::Taken => "took",
        ClaimChange::Released => "released",
        ClaimChange::Claimed => "claimed",
        ClaimChange::Resumed => "resumed",
    };
    let why = lost
        .claim_change_why
        .as_deref()
        .map_or_else(String::new, |why| format!(": {}", inline_human_text(why)));
    format!(
        "{} {verb} {}'s claim on {} at {}{why}",
        inline_human_text(&lost.owner),
        inline_human_text(owner),
        target.key(),
        inline_human_text(&lost.ts),
    )
}

/// The entry that ended `owner`'s claim on `branch`, read newest first, with
/// the change it recorded, or nothing where this fork's ledger records no
/// such end.
///
/// The search stops at the newest claim or release `owner` itself wrote,
/// which closed the chapter before it: an owner that claimed the branch
/// again, or handed it back itself, is not told about a takeover it has
/// already answered. An entry that records no claim change — every entry an
/// older knives wrote — neither stops the search nor answers it, and neither
/// does a resume, so an owner that took its work up again in the directory it
/// had lost is still told who took the branch.
fn claim_ended<'a>(
    entries: &'a [Entry],
    branch: &BranchName,
    owner: &str,
) -> Option<(ClaimChange, &'a Entry)> {
    for entry in entries.iter().rev() {
        if entry.subject.as_deref() != Some(branch.as_str()) {
            continue;
        }
        match entry.claim_change() {
            Some(ClaimChange::Claimed | ClaimChange::Released) if entry.owner == owner => {
                return None;
            }
            Some(change @ (ClaimChange::Taken | ClaimChange::Released))
                if entry.previous_owner.as_deref() == Some(owner) =>
            {
                return Some((change, entry));
            }
            _ => {}
        }
    }
    None
}

/// The claim's own holder finishing from another place: a host or agent box
/// whose processes this one cannot see, so whether the workspace is still in
/// use there cannot be checked. A duplicate harness of the same session in
/// another box is the case: the identity matches and the claim cannot tell
/// them apart. Refused without `--force`; a forced finish records the reason.
///
/// A place on this host in a boot that has ended is not such a place: its
/// PID namespace, and every process in it, ended with that boot
/// ([`knives::liveness::taken`]). A session whose pod was made again after
/// a restart finishes the claims it took before the restart without
/// `--force`, and the release says why it needed none.
///
/// The owner and the place are the text of whatever session took the claim,
/// held in a state file every session of this machine reads, so the refusal
/// prints both escaped ([`inline_human_text`]): raw, that session would
/// choose what this caller's terminal receives.
fn place_gate(
    claim: &knives::store::Claim,
    target: &BranchTarget,
    options: &FinishOptions<'_>,
    lease: Lease<'_>,
) -> FinishClaimGate {
    let here = knives::liveness::this_place();
    let Some(taken) = claim.place.as_deref() else {
        return FinishClaimGate::Continue(Released {
            on_ledger: lease.commit,
            ..Released::default()
        });
    };
    let text = match claim.taken(lease.machine).unwrap_or(Taken::Elsewhere) {
        Taken::Here => None,
        Taken::EndedBoot => Some(format!(
            "claim released; it was taken in {taken} during boot {}, which has ended: this host \
             now runs boot {}",
            claim.boot.as_deref().unwrap_or_default(),
            knives::liveness::this_boot().unwrap_or_default(),
        )),
        Taken::Elsewhere => {
            let Some(why) = options.why.filter(|_| options.force) else {
                eprintln!(
                    "{} was claimed by {} in {}; this finish runs in {here}, which cannot see \
                     whether a process there still works in the workspace\nuse `knives finish {} \
                     --force --why \"…\"` once nothing there uses it",
                    claim.key(),
                    inline_human_text(&claim.owner),
                    inline_human_text(taken),
                    knives::ledger::shell_word(target.branch.as_str()),
                );
                return FinishClaimGate::Refuse(Exit::Usage);
            };
            Some(format!(
                "finished by force from {here}, not {taken} where the claim was taken: {why}"
            ))
        }
    };
    FinishClaimGate::Continue(Released {
        text,
        on_ledger: lease.commit,
        ..Released::default()
    })
}

/// Pull `fork`'s ledger before a write built from what it states, and say
/// why it will not write when the pull failed.
///
/// A forget erases the statement before it, and the newest statement wins on
/// every machine, so built from a ledger missing another machine's newer
/// statement it would erase that statement everywhere, as a release write
/// would check its drop guard against the wrong cut; a `depends --forget`
/// restates the list it leaves, which would drop another machine's newer
/// requirement. A `depends` that only adds erases nothing, since the live list
/// is every requirement stated since the last forget, but it records that the
/// branch must wait from what this machine last pulled, and says "now
/// requires …" from it: from a ledger it knows is stale, that would tell the
/// caller a list other machines may already have changed. So each refuses,
/// like a release write, rather than write from what this machine happens to
/// have.
pub(crate) fn pulled_before_replacing(fork: &Fork<'_>, bound: Bound<'_>, what: &str) -> bool {
    let problems =
        knives::ledger_sweep::pull(bound.registry, &[&fork.upstream]).problems_for(&fork.upstream);
    for problem in &problems {
        eprintln!("!! {}", knives::ledger::problem_human_text(problem));
    }
    if !problems.is_empty() {
        eprintln!(
            "{what} not recorded: it is built from what the ledger states, and another \
             machine's newer statement may be among what could not be pulled"
        );
    }
    problems.is_empty()
}

/// State or forget which pull request a branch belongs to.
///
/// A forget pulls first ([`pulled_before_replacing`]) and writes a statement
/// only when one is stated: a forget of nothing would erase, everywhere, a
/// statement another machine made that this one has not seen. A stated
/// number must be a pull request on the fork's upstream
/// ([`crate::depends::upstream_pull`]), asked before the fork's lock is
/// taken.
#[allow(
    clippy::too_many_arguments,
    reason = "the fork, the branch, the three ways to state its pull request and the cwd binding are independent inputs"
)]
pub(crate) fn run_track(
    fork: &Fork<'_>,
    branch: &BranchName,
    pr: Option<u64>,
    fork_only: bool,
    forget: bool,
    bound: Bound<'_>,
) -> anyhow::Result<Exit> {
    let target = &BranchTarget::new(fork.upstream.clone(), branch.clone());
    if let Some(number) = pr
        && let Err(exit) = crate::depends::upstream_pull(fork, number)
    {
        return Ok(exit);
    }
    if forget && !pulled_before_replacing(fork, bound, "the forget") {
        return Ok(Exit::Incomplete);
    }
    // Opened for update to hold the fork's lock while the statement is read and
    // the next one appended: a concurrent `track` then reads this one's
    // statement rather than the one before it. Nothing here writes the state
    // file.
    let store = Store::open_for_update(
        default_state_path(),
        &bound.registry.former_names(),
        &[&fork.upstream],
    )?;
    // Read before the change, so a withdrawal is still filed under the number it
    // withdrew.
    let stated = store.tracked_pull(target);
    // Each branch stamps the number its entry is ABOUT, not whatever happened to
    // be stated a moment earlier. The event that creates an association is the
    // one `knives notch --pr <n>` most needs to find, and stamping the prior
    // value there — usually nothing — would hide it from the only filter the
    // field exists for.
    let (text, stamped, statement) = if fork_only {
        (
            "stated as having no upstream pull request".to_owned(),
            stated,
            Some(Statement {
                kind: StatementKind::ForkOnly,
                value: Some("stated with `knives track --fork-only`".to_owned()),
            }),
        )
    } else if forget {
        match stated {
            Some(_) => (
                "pull request statement forgotten".to_owned(),
                stated,
                Some(Statement {
                    kind: StatementKind::Pull,
                    value: None,
                }),
            ),
            None => ("no pull request statement to forget".to_owned(), None, None),
        }
    } else {
        let Some(number) = pr else {
            eprintln!("give --pr <number>, or --forget");
            return Ok(Exit::Usage);
        };
        (
            format!("stated as #{number}"),
            Some(number),
            Some(Statement {
                kind: StatementKind::Pull,
                value: Some(number.to_string()),
            }),
        )
    };
    let statement = statement.map(|statement| Stated {
        replaces: store.statement_stamp(target, statement.kind),
        statement,
    });
    scribe_for(fork, bound)?.record(&Draft {
        statement,
        ..Draft::event(Some(branch.as_str()), text.clone(), stamped)
    })?;
    drop(store);
    println!("{}/{branch} {}", fork.name, spoken(&text));
    Ok(Exit::Ok)
}

/// The prose form of a `track` outcome, which reads about the branch rather than
/// about the statement.
fn spoken(text: &str) -> String {
    match text {
        "stated as having no upstream pull request" => {
            "deliberately has no upstream pull request".to_owned()
        }
        "pull request statement forgotten" => "is back to inferring its pull request".to_owned(),
        "no pull request statement to forget" => "had no stated pull request".to_owned(),
        stated => stated.replacen("stated as ", "is ", 1),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        Cleared, Place, Planned, Registration, copy_superseded, finish_provenance, kept_lines,
        left_to_its_owner, naming_failure, no_claim_now, remove_workspace, shared_holder, spoken,
    };
    use knives::ids::BranchName;
    use knives::jj::WorkspaceIdentity;
    use knives::store::{Claim, OwnerKind};

    #[test]
    fn track_prose_preserves_the_established_human_output() {
        for (event, expected) in [
            ("stated as #4545", "is #4545"),
            (
                "stated as having no upstream pull request",
                "deliberately has no upstream pull request",
            ),
            (
                "pull request statement forgotten",
                "is back to inferring its pull request",
            ),
            (
                "no pull request statement to forget",
                "had no stated pull request",
            ),
        ] {
            assert_eq!(spoken(event), expected);
        }
    }

    /// The disposal line `finish` prints names the path jj recorded for the
    /// workspace and quotes jj's own failure text, which runs to more than one
    /// line; neither may carry a terminal control sequence.
    #[test]
    fn a_control_character_in_a_registration_reaches_the_terminal_escaped() {
        assert_eq!(
            Registration::Elsewhere(PathBuf::from("/forks/work/feat\u{7}-a")).to_string(),
            "not forgotten (it is registered at /forks/work/feat\u{fffd}-a; finish or forget it \
             there)"
        );
        assert_eq!(
            Registration::Failed("Error: a\u{1b}[31mb\nand more".to_owned()).to_string(),
            "not forgotten (Error: a\u{fffd}[31mb and more)"
        );
    }

    /// The directory of the disposal line is the path jj recorded for the
    /// workspace, which whichever session registered it chose, and what sits
    /// there is read off disk; neither may drive the terminal of the session
    /// that runs `finish`.
    #[test]
    fn a_control_character_in_a_registered_workspace_path_reaches_the_disposal_line_escaped() {
        let directory = PathBuf::from("/forks/work/feat-a\u{1b}]0;held\u{9b}7m");
        let checkout = PathBuf::from("/forks/work/default");
        let place = Place {
            checkout: &checkout,
            workspace: "feat-a",
            directory: &directory,
        };
        let cleared = Cleared {
            identity: Some(WorkspaceIdentity::Foreign(PathBuf::from(
                "/other/re\u{7}po",
            ))),
            present: false,
            working_copy: None,
            linked: None,
            checked: None,
            link: None,
            over_live_users: None,
        };
        let note = remove_workspace(&place, &cleared, &Planned::Forget, true).note(&place);
        assert!(!note.contains('\u{1b}'), "{note}");
        assert!(
            note.contains("/forks/work/feat-a\u{fffd}]0;held\u{fffd}7m"),
            "{note}"
        );
        assert!(note.contains("/other/re\u{fffd}po"), "{note}");
    }

    /// The line a forced release prints for the displaced owner names the same
    /// registered path beside that owner's own name.
    #[test]
    fn a_control_character_in_a_displaced_owners_workspace_path_reaches_the_terminal_escaped() {
        let directory = PathBuf::from("/forks/work/feat-b\u{1b}[31m");
        let checkout = PathBuf::from("/forks/work/default");
        let place = Place {
            checkout: &checkout,
            workspace: "feat-b",
            directory: &directory,
        };
        let line = left_to_its_owner(&place, "agent\u{7}-two");
        assert!(!line.contains('\u{1b}'), "{line}");
        assert!(!line.contains('\u{7}'), "{line}");
        assert!(line.contains("/forks/work/feat-b\u{fffd}[31m"), "{line}");
        assert!(line.contains("agent\u{fffd}-two"), "{line}");
    }

    #[test]
    fn a_released_claim_carries_the_reason_in_its_field_and_the_text_stays_as_it_was() {
        // Given: a finish that released a claim, with a reason
        // When: its entry's text is written, with and without a supersession
        let plain = finish_provenance(None, true, None, Some("the port landed"));
        let superseded = finish_provenance(None, true, Some("feat/next"), Some("the port landed"));

        // Then: the text is what a finish with no reason writes, since the
        // reason is the released claim's own field
        assert_eq!(plain.as_deref(), Some("claim released"));
        assert_eq!(
            superseded.as_deref(),
            Some("claim released; superseded by feat/next")
        );
    }

    #[test]
    fn a_finish_that_released_no_claim_ends_its_text_with_the_reason() {
        // Given: a finish of a branch nobody held, with a reason
        // When: its entry's text is written, with and without a supersession
        let superseded = finish_provenance(None, false, Some("feat/next"), Some("moved on"));
        let plain = finish_provenance(None, false, None, Some("moved on"));

        // Then: the supersession ends with the reason, and a finish that did
        // nothing else records the reason on its own entry
        assert_eq!(
            superseded.as_deref(),
            Some("superseded by feat/next: moved on")
        );
        assert_eq!(
            plain.as_deref(),
            Some("finished with no claim held: moved on")
        );
    }

    #[test]
    fn a_finish_with_no_reason_writes_what_it_always_wrote() {
        assert_eq!(
            finish_provenance(None, true, None, None).as_deref(),
            Some("claim released")
        );
        assert_eq!(
            finish_provenance(None, false, Some("feat/next"), None).as_deref(),
            Some("superseded by feat/next")
        );
        assert_eq!(finish_provenance(None, false, None, None), None);
    }

    #[test]
    fn forced_prose_already_carries_the_reason_that_forced_it() {
        let forced = "finished by force while in use by pid 7 (sleep 120): the box is gone";
        assert_eq!(
            finish_provenance(Some(forced), false, None, Some("the box is gone")).as_deref(),
            Some(forced)
        );
        assert_eq!(
            finish_provenance(
                Some(forced),
                true,
                Some("feat/next"),
                Some("the box is gone")
            )
            .as_deref(),
            Some(
                "finished by force while in use by pid 7 (sleep 120): the box is gone; \
                 superseded by feat/next"
            )
        );
    }

    /// Owner one's claim on the ledger, taken on machine one, its owner and
    /// reason holding terminal control characters.
    fn ledger_claim() -> Claim {
        Claim {
            repo: "acme/demo".into(),
            branch: "feat/alpha".into(),
            owner: "owner\u{1b}[2J-one".into(),
            kind: OwnerKind::HarnessSession,
            why: "port\u{7} the parser".into(),
            started: "2026-11-16T08:00:00Z".into(),
            files: Vec::new(),
            place: Some("box-one 4026531836".into()),
            boot: None,
            machine: Some("machine-one".into()),
            ledger_commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
        }
    }

    #[test]
    fn a_holder_whose_activity_cannot_be_read_here_is_named_with_its_machine_and_when_taken() {
        // Given: owner one's claim, taken on machine one
        let claim = ledger_claim();

        // When: a finish on machine two names its holder
        let holder = shared_holder(&claim, "machine-one", "machine-two", None);

        // Then: owner, machine, when it was taken and its reason, escaped,
        // then why its activity cannot be read here, and no sighting
        let (context, unreadable) = holder.split_once('\n').expect("two lines");
        assert!(
            context.starts_with(
                "acme/demo/feat/alpha is claimed by owner\u{fffd}[2J-one (harness-session) on \
                 machine machine-one, taken 2026-11-16T08:00:00Z ("
            ),
            "{holder}"
        );
        assert!(
            context.ends_with("ago): port\u{fffd} the parser"),
            "{holder}"
        );
        assert_eq!(
            unreadable,
            "its activity cannot be read from this machine (machine-two): its sightings and its \
             processes are on machine machine-one"
        );
        assert!(!holder.contains("no activity observed"), "{holder}");
    }

    #[test]
    fn a_branch_the_shell_reads_apart_is_one_quoted_word_in_the_notch_a_finish_offers() {
        // Given: a branch whose name holds a `$`, which a shell expands
        let branch = BranchName::new("feat/a$b");

        // When: a finish says the ledger holds no claim of it now
        let said = no_claim_now(&branch);

        // Then: the `notch` it offers names the branch as one quoted word,
        // and the prose names it as it is
        assert_eq!(
            said,
            "the ledger holds no claim of feat/a$b now; it was released or taken on another \
             machine; run `knives ledger sweep` then `knives notch 'feat/a$b'` to read by whom"
        );
    }

    #[test]
    fn a_branch_the_shell_reads_apart_is_one_quoted_word_in_the_start_a_finish_offers() {
        // Given: a branch whose name holds a `$`, which a shell expands, and
        // the holder of the claim that replaced the caller's
        let branch = BranchName::new("feat/a$b");
        let holder = "acme/demo/feat/a$b is claimed by owner-two";

        // When: a finish says another owner's claim replaced the caller's
        let said = copy_superseded(&branch, holder);

        // Then: the `start --force` it offers names the branch as one quoted
        // word, and the prose names it as it is
        assert_eq!(
            said,
            "the ledger holds another owner's claim of feat/a$b in place of yours\n\
             acme/demo/feat/a$b is claimed by owner-two\n\
             this machine's record of your claim is removed, and nothing else was changed: the \
             workspace and its registration stay as they are\n\
             use `knives start 'feat/a$b' --force --why \"…\"` to take the branch back"
        );
    }

    mod release_claim_finish {
        use knives::ids::{CommitId, RepoName};

        use super::{kept_lines, naming_failure};

        #[test]
        fn kept_lines_never_name_a_write_the_release_descends_from() {
            // Given: four visible earlier writes of a release, each of which
            // something keeps: the release's own commit, a carrier, an older
            // carrier behind it, and a replaced commit that a working copy
            // rests on
            let commit = |digit: &str| CommitId::new(digit.repeat(40));
            let (own, carrier, older) = (commit("a"), commit("b"), commit("c"));
            let replaced = commit("d");
            let writes = [
                (own, true),
                (carrier, true),
                (older, true),
                (replaced.clone(), false),
            ];
            let reason = "it has descendants, whose heads are eeeeeeeeeeee, the working copy of \
                          default";
            let mut asked = Vec::new();

            // When: finish names the earlier writes something keeps
            let lines = kept_lines(
                &RepoName::new("demo"),
                "release/2026-08-04",
                &writes,
                |write| {
                    asked.push(write.clone());
                    Ok(Some(reason.to_owned()))
                },
            )
            .expect("name the kept writes");

            // Then: only the replaced commit is named, with what keeps it,
            // and what keeps the others is never read
            assert_eq!(
                lines,
                [format!(
                    "demo: note: kept {}, an earlier release/2026-08-04 commit: {reason}",
                    replaced.short()
                )]
            );
            assert_eq!(asked, [replaced]);
        }

        #[test]
        fn a_failure_after_the_abandon_says_the_abandon_is_done_and_the_naming_failed() {
            // Given: a sweep that abandoned what nothing holds, and then got
            // jj's two-line error, which holds a control character, when it
            // read what keeps the rest
            let error = anyhow::anyhow!(
                "Concurrent modification detected\nError: \u{1b}[31mno such commit"
            );

            // When: finish says so
            let line = naming_failure(&RepoName::new("demo"), "release/2026-08-04", &error);

            // Then: the line says that the abandon is done and that the naming
            // failed, not that the sweep failed, with the error on one line
            // and escaped
            assert_eq!(
                line,
                "demo: abandoned what nothing holds; could not name what keeps the rest of the \
                 earlier release/2026-08-04 commits: Concurrent modification detected; Error: \
                 \u{fffd}[31mno such commit"
            );
        }
    }
}
