//! Stage recording writes under the fork lock, push their roots without it,
//! then re-run the command's checks under the lock before landing and recording.

use std::cell::RefCell;
use std::fmt::Debug;

use knives::bind::Fork;
use knives::cli::Exit;
use knives::ids::CommitId;
use knives::jj::{Landed, Staged, WriteFacts};
use knives::ledger::inline_human_text;
use knives::ledger_retention::{Namespace, Publication};
use knives::output::{self, Hold, Line};
use knives::store::ForkLock;

/// A fork lock that a command can release before asking the network again.
pub(crate) struct ForkHold(RefCell<Option<ForkLock>>);

impl ForkHold {
    /// Wrap an optional lock, including a read-only command's absent lock.
    pub(crate) const fn of(held: Option<ForkLock>) -> Self {
        Self(RefCell::new(held))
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
    pub(crate) landed: Option<Landed>,
}

/// One execution of a command body, owned by the shared driver.
pub(crate) struct Recording<'f, T> {
    lock: &'f ForkHold,
    building: bool,
    prepared: Option<Prepared<T>>,
    hold: Option<Hold>,
    confirmed: bool,
    changed: Vec<String>,
}

impl<T> Recording<'_, T> {
    /// The lock this body holds; a report that asks the network can release it.
    pub(crate) const fn lock(&self) -> &ForkHold {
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
        let landed = match &prepared.staged {
            Some(staged) => match staged.land(description)? {
                Ok(landed) => Some(landed),
                Err(moved) => {
                    self.changed = moved.iter().map(knives::jj::Moved::line).collect();
                    if let Some(hold) = self.hold.take() {
                        hold.discard();
                    }
                    return Ok(None);
                }
            },
            None => None,
        };
        if let Some(hold) = self.hold.take() {
            hold.discard();
        }
        self.confirmed = true;
        Ok(self.prepared.take().map(|prepared| Confirmed {
            carried: prepared.carried,
            report: prepared.report,
            landed,
        }))
    }
}

/// Run a recording body twice with the network push strictly between locks.
/// The first pass may finish without preparing anything, as for an existing
/// refusal or an edit with nothing to do. A second-pass refusal always exits 3.
pub(crate) fn record_in_two_passes<T>(
    fork: &Fork<'_>,
    verb: &str,
    body: impl Fn(&mut Recording<'_, T>) -> anyhow::Result<Exit>,
) -> anyhow::Result<Exit> {
    let lock = ForkHold::of(Some(ForkLock::acquire(&fork.upstream)?));
    let mut recording = Recording {
        lock: &lock,
        building: true,
        prepared: None,
        hold: None,
        confirmed: false,
        changed: Vec::new(),
    };
    let first = body(&mut recording)?;
    let Some(prepared) = recording.prepared.take() else {
        return Ok(first);
    };
    for (namespace, commit) in &prepared.writes {
        Publication::of(fork, *namespace).root(commit)?;
    }
    recording.lock().release();
    for (namespace, commit) in &prepared.writes {
        Publication::of(fork, *namespace).push(commit)?;
    }
    let lock = match ForkLock::acquire(&fork.upstream) {
        Ok(lock) => ForkHold::of(Some(lock)),
        Err(error) => {
            changed_fork(
                fork,
                verb,
                &prepared.writes,
                &[format!("could not take the fork's lock again: {error}")],
            );
            return Ok(Exit::Incomplete);
        }
    };
    let mut recording = Recording {
        lock: &lock,
        building: false,
        prepared: Some(prepared),
        hold: Some(output::hold()),
        confirmed: false,
        changed: Vec::new(),
    };
    let result = body(&mut recording);
    if recording.confirmed {
        return result;
    }
    // A refused check's own lines explain its changed answer; CAS failures
    // already discarded those lines because the checks themselves agreed.
    drop(recording.hold.take());
    if let Err(error) = result {
        knives::say!("{}: {error}", fork.name);
    }
    if recording.changed.is_empty() {
        recording
            .changed
            .push("a check gave another answer, as said above".to_owned());
    }
    if let Some(prepared) = &recording.prepared {
        changed_fork(fork, verb, &prepared.writes, &recording.changed);
    }
    Ok(Exit::Incomplete)
}

/// Explain the orphan publication and the unchanged bookmarks and ledger.
fn changed_fork(fork: &Fork<'_>, verb: &str, writes: &[(Namespace, CommitId)], changes: &[String]) {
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
    knives::say!(
        "{}: {verb} wrote nothing: the fork changed while {commits} {pushed} pushed to {remote} \
         as {refs}: {}; this command moved no bookmark and appended no event, and {remote} keeps \
         {refs} as a write that no event records, which no reader takes for a recorded write; \
         the same command can run again",
        fork.name,
        changes.join("; "),
    );
}
