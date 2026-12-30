//! Stage recording writes under the fork lock, push their roots without it,
//! then re-run the command's checks under the lock before landing and recording.

use std::cell::RefCell;
use std::fmt::Debug;

use knives::bind::Fork;
use knives::cli::Exit;
use knives::ids::CommitId;
use knives::jj::{Landed, Staged, WriteFacts};
use knives::ledger::{Entry, Ledger, inline_human_text};
use knives::ledger_retention::{Namespace, Publication};
use knives::output::{self, Hold, Line};
use knives::store::ForkLock;

/// A fork lock that a command can release before asking the network again,
/// through the shared reference that the driver and a refusal's read of the
/// remotes each hold ([`Recording::lock`]); `None` once released.
pub(crate) struct ForkHold(RefCell<Option<ForkLock>>);

impl ForkHold {
    /// Hold `lock` until [`Self::release`] lets it go.
    pub(crate) const fn of(lock: ForkLock) -> Self {
        Self(RefCell::new(Some(lock)))
    }

    /// Release the lock once, wherever the command's last local write ended.
    pub(crate) fn release(&self) {
        drop(self.0.borrow_mut().take());
    }
}

/// Named answers from one pass. Commit ids of scratch candidates are not
/// compared: the checks read their parents, complete tree and message instead.
#[derive(Debug, Default)]
pub(crate) struct Verdict(Vec<(&'static str, String)>);

impl Verdict {
    /// Add an answer with the label a changed-fork refusal will name.
    pub(crate) fn fact(mut self, label: &'static str, value: &impl Debug) -> Self {
        self.0.push((label, format!("{value:?}")));
        self
    }

    /// Record exactly the candidate content the checks read.
    pub(crate) fn write(self, facts: &WriteFacts) -> Self {
        self.fact("the write's parents", &facts.parents)
            .fact("the write's tree", &facts.tree)
            .fact("the write's message", &facts.description)
    }

    /// Labels whose answers differ, in the first pass's order.
    fn changed(&self, other: &Self) -> Vec<&'static str> {
        let mut changed = Vec::new();
        for (label, answer) in &self.0 {
            if !other
                .0
                .iter()
                .any(|(now, value)| now == label && value == answer)
            {
                changed.push(*label);
            }
        }
        for (label, _) in &other.0 {
            if !self.0.iter().any(|(before, _)| before == label) {
                changed.push(*label);
            }
        }
        changed
    }
}

/// Everything held between passes, with roots pushed in order before any event.
pub(crate) struct Prepared<T> {
    pub(crate) writes: Vec<(Namespace, CommitId)>,
    pub(crate) staged: Option<Staged>,
    pub(crate) verdict: Verdict,
    pub(crate) report: Vec<Line>,
    pub(crate) carried: T,
}

/// Which pass the command body is executing.
pub(crate) enum Pass<'p, T> {
    Build,
    Confirm(&'p Prepared<T>),
}

/// A confirmed write, ready for its events and reports.
pub(crate) struct Confirmed<T> {
    pub(crate) carried: T,
    pub(crate) report: Vec<Line>,
    pub(crate) landed: Landed,
}

/// One execution of a command body, owned by the shared driver.
pub(crate) struct Recording<'f, T> {
    lock: &'f ForkHold,
    building: bool,
    prepared: Option<Prepared<T>>,
    hold: Option<Hold>,
    completed: bool,
    changed: Vec<String>,
}

impl<'f, T> Recording<'f, T> {
    /// The lock this body holds; a report that asks the network can release
    /// it. It outlives each borrow of the recording, so a gate can hold it
    /// while the body prepares or confirms its write.
    pub(crate) const fn lock(&self) -> &'f ForkHold {
        self.lock
    }

    /// Borrow the staged write when confirming, or begin building it.
    pub(crate) const fn pass(&self) -> Pass<'_, T> {
        match &self.prepared {
            Some(prepared) if !self.building => Pass::Confirm(prepared),
            _ => Pass::Build,
        }
    }

    /// Save a first pass's result; the driver roots it before releasing the lock.
    pub(crate) fn prepare(&mut self, prepared: Prepared<T>) {
        self.prepared = Some(prepared);
    }

    /// Finish without another write when its prepared commit is already recorded.
    ///
    /// The confirming pass must find the same name at that commit under the
    /// lock. The caller first checks its normal already-recorded outcome.
    /// Keep the held lines: the driver emits that outcome and returns the
    /// body's exit without a changed-fork note or another event.
    pub(crate) fn complete_if_recorded(
        &mut self,
        name: &str,
        commit: &CommitId,
        ledger: &[Entry],
    ) -> bool {
        let Some(prepared) = &self.prepared else {
            return false;
        };
        if self.building
            || self.lock.0.borrow().is_none()
            || prepared.writes.len() != 1
            || prepared
                .writes
                .first()
                .is_none_or(|(_, written)| written != commit)
            || !ledger
                .iter()
                .any(|event| event.subject.as_deref() == Some(name) && event_records(event, commit))
        {
            return false;
        }
        self.completed = true;
        true
    }

    /// Refuse a confirming pass that takes another path than the first pass
    /// took, as one does where the fork changed while the first pass's write
    /// was pushed: `change` says which path changed, and the driver names it
    /// among what changed. Nothing is written: the body returns this exit
    /// before it confirms anything.
    pub(crate) fn changed_path(&mut self, change: String) -> Exit {
        self.changed.push(change);
        Exit::Incomplete
    }

    /// Compare the repeated checks, then compare-and-swap the tentative landing.
    /// No event is appended here. On success only, discard repeated check output
    /// before the body prints its write's report.
    pub(crate) fn confirm(
        &mut self,
        now: &Verdict,
        description: &str,
    ) -> anyhow::Result<Option<Confirmed<T>>> {
        let Some(prepared) = &self.prepared else {
            anyhow::bail!("a recording confirmation has no prepared write");
        };
        self.changed = prepared
            .verdict
            .changed(now)
            .into_iter()
            .map(|label| format!("{label} changed"))
            .collect();
        if !self.changed.is_empty() {
            return Ok(None);
        }
        // Every write lands, if only to read Git's refs once more and check
        // what it watches ([`knives::jj::Stage::watch`]): a first pass that
        // staged nothing and watched nothing would record without that read.
        let Some(staged) = &prepared.staged else {
            anyhow::bail!(
                "a prepared write has no landing: its first pass staged nothing and watched no \
                 name"
            );
        };
        let landed = match staged.land(description)? {
            Ok(landed) => landed,
            Err(moved) => {
                self.changed = moved.iter().map(knives::jj::Moved::line).collect();
                if let Some(hold) = self.hold.take() {
                    hold.discard();
                }
                return Ok(None);
            }
        };
        if let Some(hold) = self.hold.take() {
            hold.discard();
        }
        self.completed = true;
        Ok(self.prepared.take().map(|prepared| Confirmed {
            carried: prepared.carried,
            report: prepared.report,
            landed,
        }))
    }
}

/// Run a recording body twice with the network push strictly between locks.
///
/// The first pass may finish without preparing anything. A confirming pass
/// can finish through [`Recording::complete_if_recorded`] when the same name
/// at the very commit it prepared is already recorded under the lock. The
/// driver emits its held lines and returns its own exit without another write.
/// Every other second-pass outcome without confirmation is a changed fork,
/// which exits 3 naming what changed; an error is none. A confirming pass
/// that returns an error, as a failed read or store does, is told as an
/// error: the driver says which refs it pushed and that nothing moved, then
/// returns that error with its whole chain, which the command fails with.
/// So is a fork's lock that cannot be taken again after the push: the second
/// pass never runs, and the driver returns the lock's error. A body names a
/// path that the fork's change made it take as a changed fork
/// ([`Recording::changed_path`]), never as an error.
///
/// Each pass imports Git's refs under its lock, before the body opens the
/// repository ([`knives::jj::import_git_refs`]), so the view it judges
/// holds a plain `git push` made before that lock, the one made while the
/// lock was let go for the push among them: a confirming pass that reads
/// another commit than the first pass read names a changed fork. An import
/// that fails after the push is told as a confirming pass's error is. The
/// lock does not fence Git, so the landing imports once more, just before the
/// write is recorded, and refuses when a remote ref of a branch the write
/// moves, makes, writes or watches, a branch its checks read (a member, a
/// keeper, the trunk, a dated cut of any series), a workspace's working copy
/// on a commit it records or on work it alone kept, or a tag on the history
/// it records, moved since the confirming pass read it ([`knives::jj::Staged::land`]); a
/// write that moves no bookmark watches its branch
/// ([`knives::jj::Stage::watch`]), and every write lands. A plain push made
/// between that import and the record, or one of a branch the write neither
/// moves nor writes, is judged by the next verb.
///
/// Either note calls a pushed ref unrecorded only if the ledger read under
/// the second lock holds no event whose first evidence is that commit.
/// Otherwise it identifies the event. If that locked read is unavailable, the
/// note leaves the ref's recorded status unknown.
pub(crate) fn record_in_two_passes<T>(
    fork: &Fork<'_>,
    verb: &str,
    body: impl Fn(&mut Recording<'_, T>) -> anyhow::Result<Exit>,
) -> anyhow::Result<Exit> {
    let lock = ForkHold::of(ForkLock::acquire(&fork.upstream)?);
    knives::jj::import_git_refs(&fork.checkout.path)?;
    let mut recording = Recording {
        lock: &lock,
        building: true,
        prepared: None,
        hold: None,
        completed: false,
        changed: Vec::new(),
    };
    probe_commit_store(fork)?;
    let first = body(&mut recording)?;
    let Some(mut prepared) = recording.prepared.take() else {
        return Ok(first);
    };
    // A write's checks read the member branches, the keepers of the commits
    // it judges and the releases of the series, so its landing reads each of
    // them again ([`knives::jj::Staged::watch_refs`]).
    if let Some(staged) = prepared.staged.as_mut() {
        staged.watch_refs(std::sync::Arc::new(
            knives::commands::release::ForkRefs::of(fork.entry),
        ));
    }
    for (namespace, commit) in &prepared.writes {
        Publication::of(fork, *namespace).root(commit)?;
    }
    recording.lock().release();
    for (namespace, commit) in &prepared.writes {
        Publication::of(fork, *namespace).push(commit)?;
    }
    let lock = match ForkLock::acquire(&fork.upstream) {
        Ok(lock) => ForkHold::of(lock),
        Err(error) => {
            // No ledger was read under a second lock, so the note leaves
            // each pushed ref's recorded status unknown.
            stopped_on_error(fork, verb, &prepared.writes, None);
            return Err(anyhow::Error::new(error).context(format!(
                "{}: {verb} could not take the fork's lock again after the push",
                fork.name
            )));
        }
    };
    // Capture this under the second lock: a refusing body may release the
    // lock before looking up a fetch remedy on the network.
    let ledger = Ledger::for_fork(fork).read();
    if let Err(error) = knives::jj::import_git_refs(&fork.checkout.path) {
        stopped_on_error(
            fork,
            verb,
            &prepared.writes,
            ledger.as_ref().ok().map(|read| read.entries.as_slice()),
        );
        return Err(anyhow::Error::new(error).context(format!(
            "{}: {verb} could not import Git's refs again after the push",
            fork.name
        )));
    }
    let mut recording = Recording {
        lock: &lock,
        building: false,
        prepared: Some(prepared),
        hold: Some(output::hold()),
        completed: false,
        changed: Vec::new(),
    };
    let result = probe_commit_store(fork).and_then(|()| body(&mut recording));
    if recording.completed {
        drop(recording.hold.take());
        return result;
    }
    // A refused check's own lines explain its changed answer; CAS failures
    // already discarded those lines because the checks themselves agreed.
    drop(recording.hold.take());
    let ledger = ledger.as_ref().ok().map(|read| read.entries.as_slice());
    // Only a confirmation takes the prepared write, and it completes the
    // recording first, so an incomplete pass without it cannot happen: it is
    // an error, the body's own where it returned one.
    let Some(prepared) = &recording.prepared else {
        result?;
        anyhow::bail!("an unconfirmed second recording pass has no prepared write");
    };
    if result.is_err() {
        stopped_on_error(fork, verb, &prepared.writes, ledger);
        return result;
    }
    if recording.changed.is_empty() {
        recording
            .changed
            .push("a check gave another answer, as said above".to_owned());
    }
    changed_fork(fork, verb, &prepared.writes, &recording.changed, ledger);
    Ok(Exit::Incomplete)
}

/// Write one commit to the fork's commit store, under its lock, before a
/// pass's body reads anything ([`knives::jj::Repo::probe_commit_write`]).
///
/// Each recording verb writes its first commit only after its pass has read
/// the plan, the ledger and the repository, which takes minutes on a large
/// fork. Where the commit store takes no write, as where a Git process left
/// `packed-refs.lock` behind, the pass fails here instead, with the error
/// that write would give. In the second pass that error is a confirming
/// pass's error ([`record_in_two_passes`]).
fn probe_commit_store(fork: &Fork<'_>) -> anyhow::Result<()> {
    knives::jj::Repo::open(&fork.checkout.path)?.probe_commit_write()?;
    Ok(())
}

/// Explain the pushed refs and the unchanged bookmarks and ledger.
#[allow(
    clippy::too_many_arguments,
    reason = "the refusal names the command, its writes, changed checks and the ledger read under the second lock"
)]
fn changed_fork(
    fork: &Fork<'_>,
    verb: &str,
    writes: &[(Namespace, CommitId)],
    changes: &[String],
    ledger: Option<&[Entry]>,
) {
    let remote = inline_human_text(fork.entry.publish_remote());
    knives::say!(
        "{}: {verb} wrote nothing: the fork changed while {}: {}; its write moved no bookmark and \
         appended no event, and {remote} keeps {}; the same command can run again",
        fork.name,
        pushed_as(fork, writes),
        changes.join("; "),
        publication_status(writes, ledger),
    );
}

/// Explain the pushed refs and the unchanged bookmarks and ledger where the
/// confirming pass returned an error, or the fork's lock could not be taken
/// again for it, which the command then fails with: no changed fork is
/// claimed, and no run again is promised.
fn stopped_on_error(
    fork: &Fork<'_>,
    verb: &str,
    writes: &[(Namespace, CommitId)],
    ledger: Option<&[Entry]>,
) {
    let remote = inline_human_text(fork.entry.publish_remote());
    knives::say!(
        "{}: {verb} wrote nothing: it stopped on an error after {}; its write moved no \
         bookmark and appended no event, and {remote} keeps {}",
        fork.name,
        pushed_as(fork, writes),
        publication_status(writes, ledger),
    );
}

/// What a note says of the pushed refs: `COMMITS was pushed to REMOTE as
/// REFS`, each write's short commit and its ref on the publish remote.
fn pushed_as(fork: &Fork<'_>, writes: &[(Namespace, CommitId)]) -> String {
    let commits = writes
        .iter()
        .map(|(_, commit)| commit.short())
        .collect::<Vec<_>>()
        .join(", ");
    let refs = writes
        .iter()
        .map(|(namespace, commit)| format!("refs/knives/{}/{commit}", namespace.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let remote = inline_human_text(fork.entry.publish_remote());
    let pushed = if writes.len() == 1 { "was" } else { "were" };
    format!("{commits} {pushed} pushed to {remote} as {refs}")
}

/// Describe each pushed ref using the ledger read under the second lock.
/// An unavailable read proves neither that an event exists nor its absence.
fn publication_status(writes: &[(Namespace, CommitId)], ledger: Option<&[Entry]>) -> String {
    writes
        .iter()
        .map(|(namespace, commit)| {
            let reference = format!("refs/knives/{}/{commit}", namespace.as_str());
            let Some(ledger) = ledger else {
                return format!(
                    "{reference}; whether an event records this write could not be checked \
                     under the fork's lock"
                );
            };
            ledger
                .iter()
                .rev()
                .find(|event| event_records(event, commit))
                .map_or_else(
                    || {
                        format!(
                            "{reference} as a write that no event records, which no reader takes \
                             for a recorded write"
                        )
                    },
                    |event| {
                        format!(
                            "{reference} as the write recorded by the event at {} for {}: {}",
                            inline_human_text(&event.ts),
                            inline_human_text(event.subject.as_deref().unwrap_or("this fork")),
                            inline_human_text(&event.text),
                        )
                    },
                )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Whether an event's first evidence records exactly this commit.
fn event_records(event: &Entry, commit: &CommitId) -> bool {
    event.kind.is_event()
        && event
            .evidence
            .first()
            .is_some_and(|sha| sha == commit.as_str())
}

#[cfg(test)]
mod tests {
    use super::publication_status;
    use knives::ids::CommitId;
    use knives::ledger::Entry;
    use knives::ledger_retention::Namespace;

    /// A recorded cut, or a note carrying the same evidence.
    fn entry(commit: &CommitId, kind: &str) -> Entry {
        serde_json::from_value(serde_json::json!({
            "ts": "2026-08-04T12:00:00Z",
            "owner": "recorder",
            "kind": kind,
            "subject": "release/2026-08-04",
            "text": "cut recorded by another writer",
            "evidence": [commit.as_str()]
        }))
        .expect("a ledger entry")
    }

    #[test]
    fn a_published_ref_without_a_recording_event_is_reported_as_unrecorded() {
        // Given: a note mentions this commit, but no event records it.
        let commit = CommitId::new("0123456789012345678901234567890123456789");
        let ledger = vec![entry(&commit, "note")];
        // When: a second-pass refusal describes the publication.
        let status = publication_status(&[(Namespace::Cuts, commit)], Some(&ledger));
        // Then: a note is no recording event.
        assert!(
            status.contains("as a write that no event records"),
            "{status}"
        );
    }

    #[test]
    fn a_published_ref_recorded_during_the_push_names_its_event() {
        // Given: another writer recorded this commit during the push.
        let commit = CommitId::new("0123456789012345678901234567890123456789");
        let ledger = vec![entry(&commit, "event")];
        // When: a second-pass refusal describes the publication.
        let status = publication_status(&[(Namespace::Cuts, commit)], Some(&ledger));
        // Then: it names the event rather than claiming the write is unrecorded.
        assert!(
            status.contains("event at 2026-08-04T12:00:00Z for release/2026-08-04"),
            "{status}"
        );
        assert!(
            status.contains("cut recorded by another writer"),
            "{status}"
        );
        assert!(!status.contains("no event records"), "{status}");
    }

    #[test]
    fn a_published_ref_without_a_locked_ledger_read_keeps_its_status_unknown() {
        // Given: the fork's second lock, or its locked ledger read, failed.
        let commit = CommitId::new("0123456789012345678901234567890123456789");
        // When: the refusal describes the publication.
        let status = publication_status(&[(Namespace::Cuts, commit)], None);
        // Then: no read proved that this write is unrecorded.
        assert!(
            status.contains("could not be checked under the fork's lock"),
            "{status}"
        );
        assert!(!status.contains("no event records"), "{status}");
    }
}
