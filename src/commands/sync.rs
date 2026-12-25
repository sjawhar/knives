//! `knives sync`: fetch, then classify what happened to each tracked pull request.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::bind::Fork;
use crate::cli::Exit;
use crate::config::Role;
use crate::forge::{Forge, PullFacts, PullSummary};
use crate::ids::{BranchName, BranchTarget, UpstreamName};
use crate::jj::{fetch_all, fetch_pull_ref, pull_heads};
pub use crate::ledger::transitions::PullState;
use crate::ledger::transitions::{transition_of, transition_text};
use crate::ledger::{Entry, Scribe};
use crate::store::Store;

/// Where the forge says a pull request stands. Parsed case-insensitively from
/// the forge's `OPEN`/`MERGED`/`CLOSED` and from the state file, which records
/// what the forge said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgeState {
    Open,
    Merged,
    Closed,
}

impl ForgeState {
    const fn is_settled(self) -> bool {
        matches!(self, Self::Merged | Self::Closed)
    }

    /// The token the state file records: the forge's own spelling.
    pub(crate) const fn as_recorded(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Merged => "MERGED",
            Self::Closed => "CLOSED",
        }
    }
}

impl std::str::FromStr for ForgeState {
    type Err = String;

    fn from_str(state: &str) -> Result<Self, Self::Err> {
        if state.eq_ignore_ascii_case("open") {
            Ok(Self::Open)
        } else if state.eq_ignore_ascii_case("merged") {
            Ok(Self::Merged)
        } else if state.eq_ignore_ascii_case("closed") {
            Ok(Self::Closed)
        } else {
            Err(format!("`{state}` is not a pull request state"))
        }
    }
}

impl fmt::Display for ForgeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Open => "open",
            Self::Merged => "merged",
            Self::Closed => "closed",
        })
    }
}

/// What a `pull_states` record says.
///
/// The record is the forge's own state, except one written before knives#58
/// (2026-09-02), which held the transition sync had classified. `merged` and
/// `closed` spell a forge state either way. `new`, `advanced` and `unchanged`
/// do not: that version read `merged`/`closed` off the forge and substituted
/// `OPEN` when no forge was asked, so a transition label was only ever written
/// for a pull request that run believed open, and it reads as open here.
/// `reopened` never reached a record: that classification arrived with the
/// forge-state record. Anything else is nobody's spelling and an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordedState {
    Forge(ForgeState),
    /// A transition label, spelled as the file spells it.
    Legacy(&'static str),
}

impl std::str::FromStr for RecordedState {
    type Err = String;

    fn from_str(record: &str) -> Result<Self, Self::Err> {
        match record.parse::<ForgeState>() {
            Ok(state) => Ok(Self::Forge(state)),
            Err(error) => match record {
                "new" => Ok(Self::Legacy("new")),
                "advanced" => Ok(Self::Legacy("advanced")),
                "unchanged" => Ok(Self::Legacy("unchanged")),
                _ => Err(error),
            },
        }
    }
}

/// This run's sighting of a pull request: its head, and where the forge said
/// it stood if a forge was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sighting<'a> {
    pub head: &'a str,
    pub state: Option<ForgeState>,
}

/// What the last sync recorded about a pull request.
///
/// The head it saw, and the forge state when that run asked the forge. Either
/// may be absent — older state files carry heads alone — and both absent is a
/// first sighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Recorded<'a> {
    pub head: Option<&'a str>,
    pub state: Option<ForgeState>,
}

/// What happened to a tracked pull request since the last run.
///
/// Nothing recorded means a first sighting, which is always `New`, whatever
/// the current forge state: the forge already holds the history, and replaying
/// a pull request's entire past as one event the moment tracking starts would
/// misdate it: a first run once wrote `merged` events for pull requests settled
/// months before. A head recorded without a state is a prior sighting while
/// open, so its settling or moving is a transition. After that, forge state
/// wins over head movement — a merged pull request whose head also moved is
/// merged, not merely advanced — but a settled pull request (merged or closed)
/// that was already recorded settled is `Unchanged`: the forge repeats a
/// terminal state on every run, and that repetition is not a new event. A run
/// without the forge classifies by head movement alone.
pub fn classify_pull(previous: Recorded<'_>, current: Sighting<'_>) -> PullState {
    if previous.head.is_none() && previous.state.is_none() {
        return PullState::New;
    }
    let previous_state = previous.state.unwrap_or(ForgeState::Open);
    match current.state {
        Some(ForgeState::Merged) if previous_state != ForgeState::Merged => PullState::Merged,
        Some(ForgeState::Closed) if previous_state != ForgeState::Closed => PullState::Closed,
        Some(ForgeState::Merged | ForgeState::Closed) => PullState::Unchanged,
        Some(ForgeState::Open) if previous_state.is_settled() => PullState::Reopened,
        Some(ForgeState::Open) | None => {
            if previous.head.is_some_and(|seen| seen != current.head) {
                PullState::Advanced
            } else {
                PullState::Unchanged
            }
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Row {
    pub number: u64,
    pub label: String,
    pub state: PullState,
    /// The forge's own state, absent when no forge was consulted. `state` names
    /// the transition since the last sync; this names where the pull request
    /// stands now, for a machine reader that only wants the latter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forge_state: Option<ForgeState>,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct Report {
    pub repo: String,
    pub rows: Vec<Row>,
    pub notes: Vec<String>,
    pub problems: Vec<String>,
}

pub struct SyncInput<'a> {
    pub fork: &'a Fork<'a>,
    /// Opened with no lock: [`sync_repo`] takes the fork's lock itself, once
    /// it has asked the network ([`Store::reread_locked`]).
    pub store: &'a mut Store,
    pub forge: Option<&'a dyn Forge>,
    pub scribe: &'a Scribe,
    pub cache: Option<&'a std::path::Path>,
}

impl fmt::Debug for SyncInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncInput")
            .field("has_forge", &self.forge.is_some())
            .field("has_cache", &self.cache.is_some())
            .finish()
    }
}

/// Fetch the objects for foreign pull requests we carry as release parents.
///
/// Ours need nothing: we already have the branch. Theirs cannot be a release
/// parent at all without this, which is the whole reason the design allows a
/// release parent to be any upstream pull request. Extracted from `sync_repo`
/// because that function had grown past what one reviewer holds at once.
fn fetch_foreign(
    repo: &std::path::Path,
    upstream: &str,
    foreign: &BTreeSet<u64>,
    report: &mut Report,
) {
    for number in foreign {
        match fetch_pull_ref(repo, upstream, *number) {
            Ok(commit) => report.notes.push(format!(
                "fetched foreign #{number} as pull/{number} ({})",
                commit.short()
            )),
            Err(error) => report
                .problems
                .push(format!("could not fetch foreign #{number}: {error}")),
        }
    }
}

/// Which pull requests are ours to track.
///
/// Ours means: a pull request whose head is a branch we carry, plus foreign ones
/// we deliberately carry as release parents, plus anything tracked before. Every
/// open pull request on the upstream is not our business and buries the signal:
/// on a real repository that was 10 rows against 83.
pub fn tracked_pull_requests(
    pull_requests: &[PullSummary],
    foreign: &BTreeSet<u64>,
    seen: &BTreeMap<String, String>,
) -> BTreeMap<u64, String> {
    let mut tracked: BTreeMap<u64, String> = BTreeMap::new();
    for pr in pull_requests {
        let _ = tracked.insert(pr.number, pr.head_ref_name.clone());
    }
    for key in seen.keys() {
        if let Ok(number) = key.parse::<u64>() {
            let _ = tracked
                .entry(number)
                .or_insert_with(|| format!("#{number}"));
        }
    }
    for number in foreign {
        let _ = tracked
            .entry(*number)
            .or_insert_with(|| format!("#{number} (foreign)"));
    }
    tracked
}

/// The current head from fetched pull refs, or the live forge fact when no ref exists.
fn current_pull_head<'a>(
    heads: &'a BTreeMap<u64, String>,
    fact: Option<&'a PullFacts>,
    number: u64,
) -> Option<&'a str> {
    heads
        .get(&number)
        .map(String::as_str)
        .or_else(|| fact.map(|fact| fact.pull.head_ref_oid.as_str()))
}

/// Whether `entries`, in stamp order, already hold the transition of pull
/// request `number` that `pr` and `text` describe: the newest transition
/// recorded about it is that one.
///
/// Only the newest counts. A pull request closed, reopened and closed again
/// closed twice, and the second close is a transition the first does not
/// record; two machines that each saw the one merge saw one transition.
fn holds_transition(entries: &[Entry], number: u64, pr: Option<u64>, text: &str) -> bool {
    entries
        .iter()
        .rev()
        .find(|entry| transition_of(entry) == Some(number))
        .is_some_and(|newest| newest.pr == pr && newest.text == text)
}

/// The classified state, the observed head, and the raw forge state for one
/// tracked pull request.
#[derive(Clone, Copy)]
struct PullTransition<'a> {
    number: u64,
    state: PullState,
    head: &'a str,
    /// The forge's own state (`OPEN`/`MERGED`/`CLOSED`), persisted so the next
    /// sync's `classify_pull` can tell a fresh transition into settled from a
    /// settled pull that was already recorded settled. `None` when no forge was
    /// consulted: a state nobody observed is not recorded over one somebody did.
    forge_state: Option<ForgeState>,
}

/// Where one run's transition events go, and what the fork's ledger already
/// records.
///
/// Every machine that syncs compares the forge with its own record, so two
/// machines that both sync after one merge each see `#N merged`. The ledger
/// is pulled before a sync decides, and an event another machine already
/// recorded is not written again. The ledger is read at the first transition
/// a run sees and kept current with each event it writes, so a run with no
/// transition reads nothing.
struct Transitions<'a> {
    scribe: &'a Scribe,
    history: Option<Vec<Entry>>,
}

impl Transitions<'_> {
    /// Append an automatic event when the pull request's observed state
    /// changes, unless the fork's ledger already holds that transition.
    fn record(
        &mut self,
        store: &mut Store,
        summaries: &[PullSummary],
        transition: PullTransition<'_>,
    ) -> Result<(), crate::ledger::LedgerError> {
        let scribe = self.scribe;
        if let Some(text) = transition_text(transition.number, transition.state, transition.head) {
            let subject = summaries
                .iter()
                .find(|summary| summary.number == transition.number)
                .map(|summary| summary.head_ref_name.clone());
            let pr = subject
                .as_deref()
                .map(|branch| BranchTarget::new(scribe.repo().to_owned(), BranchName::new(branch)))
                .and_then(|target| store.tracked_pull(&target));
            // Read here, not taken from the store's read at open: this runs
            // after the forge calls, seconds later, and an entry a concurrent
            // sweep delivered from a peer meanwhile is what stops this
            // transition being written twice. What this read finds wrong the
            // report already carries, from the store's read of the same files.
            let history = match &mut self.history {
                Some(history) => history,
                None => self.history.insert(scribe.ledger().read()?.entries),
            };
            if !holds_transition(history, transition.number, pr, &text) {
                history.push(scribe.event(subject.as_deref(), text, pr)?);
            }
        }
        if let Some(forge_state) = transition.forge_state {
            store.record_pull_state(scribe.repo(), transition.number, forge_state);
        }
        Ok(())
    }
}

struct TrackingInput<'a, 'snapshot> {
    tracked: BTreeMap<u64, String>,
    seen: &'a BTreeMap<String, String>,
    heads: &'a BTreeMap<u64, String>,
    summaries: &'a [PullSummary],
    snapshot: Option<&'a crate::snapshot::CompletedSnapshot<'snapshot>>,
    scribe: &'a Scribe,
    store: &'a mut Store,
}

/// One note naming every pull request whose record an earlier knives wrote and
/// this run replaced.
///
/// One note per pull request would repeat the same explanation dozens of times
/// on the first forge-backed sync after upgrading, and that sync is the only
/// one that sees them: it records the forge's state over each.
fn legacy_records_note(records: &[(u64, &str)]) -> Option<String> {
    if records.is_empty() {
        return None;
    }
    let listed: Vec<String> = records
        .iter()
        .map(|(number, label)| format!("#{number} `{label}`"))
        .collect();
    Some(format!(
        "{}: the transition an earlier knives recorded where the forge state belongs; read as open",
        listed.join(", ")
    ))
}

fn record_tracked_pulls(
    input: TrackingInput<'_, '_>,
    report: &mut Report,
) -> Result<(), crate::ledger::LedgerError> {
    let mut legacy_records = Vec::new();
    let mut transitions = Transitions {
        scribe: input.scribe,
        history: None,
    };
    for (number, label) in input.tracked {
        let fact = input.snapshot.and_then(|snapshot| snapshot.fact(number));
        if input.snapshot.is_some() && fact.is_none() {
            report.problems.push(format!(
                "state of #{number} unavailable: the forge did not report it"
            ));
            continue;
        }
        let current = current_pull_head(input.heads, fact, number).unwrap_or_default();

        if current.is_empty() {
            // Neither the pull refs nor the live forge fact knew this head. Reporting
            // it as moved would be a fabrication, and because the empty head is
            // never recorded, the false "advanced" would repeat on every run.
            report
                .problems
                .push(format!("could not determine the head of #{number}"));
            continue;
        }

        // Without a forge answer the state is unknown, not open: classification
        // falls back to head movement, and nothing is recorded over a state a
        // forge-backed run observed.
        let forge_state = match fact.map(|fact| fact.pull.state.parse::<ForgeState>()) {
            Some(Ok(state)) => Some(state),
            Some(Err(error)) => {
                report
                    .problems
                    .push(format!("state of #{number} unreadable: {error}"));
                continue;
            }
            None => None,
        };
        // A legacy label reads as open, and is noted when a forge answered:
        // only then does this run's record replace it, and a run without one
        // classifies by head movement whatever the record said. A record this
        // version cannot read is a problem, not a reason to skip the row —
        // skipping left the record in place, so the same problem repeated on
        // every run — and is dropped, so the problem is said once and a
        // forge-backed run records its own state in its place.
        let previous_state = match input
            .store
            .pull_state(input.scribe.repo(), number)
            .map(str::parse::<RecordedState>)
        {
            Some(Ok(RecordedState::Forge(state))) => Some(state),
            Some(Ok(RecordedState::Legacy(label))) => {
                if forge_state.is_some() {
                    legacy_records.push((number, label));
                }
                Some(ForgeState::Open)
            }
            Some(Err(error)) => {
                report
                    .problems
                    .push(format!("recorded state of #{number} unreadable: {error}"));
                input.store.forget_pull_state(input.scribe.repo(), number);
                None
            }
            None => None,
        };
        let transition = PullTransition {
            number,
            state: classify_pull(
                Recorded {
                    head: input.seen.get(&number.to_string()).map(String::as_str),
                    state: previous_state,
                },
                Sighting {
                    head: current,
                    state: forge_state,
                },
            ),
            head: current,
            forge_state,
        };
        transitions.record(input.store, input.summaries, transition)?;
        report.rows.push(Row {
            number,
            label,
            state: transition.state,
            forge_state,
        });
        input
            .store
            .record_pull_head(input.scribe.repo(), number, current);

        if forge_state == Some(ForgeState::Open)
            && let Some(newest) = fact.and_then(|fact| fact.newest_comment.as_ref())
        {
            // `gh` emits fixed-width RFC-3339 UTC timestamps, so lexical ordering is chronological.
            let previous = input.store.comment_mark(input.scribe.repo(), number);
            let is_first_observation = previous.is_none();
            let has_advanced = previous.is_some_and(|mark| newest.as_str() > mark);
            if has_advanced {
                report.notes.push(format!(
                    "#{number} has comment activity newer than the last sync"
                ));
            }
            if is_first_observation || has_advanced {
                input
                    .store
                    .record_comment_mark(input.scribe.repo(), number, newest);
            }
        }
    }
    report.notes.extend(legacy_records_note(&legacy_records));
    Ok(())
}

fn pull_heads_or_problem(fork: &Fork<'_>, report: &mut Report) -> BTreeMap<u64, String> {
    match pull_heads(&fork.checkout.path, fork.entry.remote(Role::Upstream)) {
        Ok(found) => found,
        Err(error) => {
            report
                .problems
                .push(format!("could not read pull refs: {error}"));
            BTreeMap::new()
        }
    }
}

fn persist_snapshot(
    snapshot: Option<&crate::snapshot::CompletedSnapshot<'_>>,
    report: &mut Report,
) {
    if let Some(snapshot) = snapshot
        && let Err(note) = snapshot.persist(None)
    {
        report.notes.push(note.to_string());
    }
}

fn select_tracked_numbers(
    discovery: &crate::snapshot::Discovery<'_>,
    context: &(&BTreeSet<u64>, &BTreeMap<String, String>),
) -> Vec<u64> {
    let (foreign, seen) = *context;
    tracked_pull_requests(&discovery.ours(), foreign, seen)
        .keys()
        .copied()
        .collect()
}

/// What the state file recorded of one pull request in one read of it: the
/// head, the forge state and the newest comment's time a sync recorded.
#[derive(Debug, PartialEq, Eq)]
struct PullRecord {
    head: Option<String>,
    state: Option<String>,
    mark: Option<String>,
}

/// What `store` holds for each pull request of `repo` that `tracked` names.
fn pull_records(
    store: &Store,
    repo: &UpstreamName,
    tracked: &BTreeMap<u64, String>,
) -> BTreeMap<u64, PullRecord> {
    let heads = store.pull_heads(repo);
    tracked
        .keys()
        .map(|&number| {
            let record = PullRecord {
                head: heads.get(&number.to_string()).cloned(),
                state: store.pull_state(repo, number).map(str::to_owned),
                mark: store.comment_mark(repo, number).map(str::to_owned),
            };
            (number, record)
        })
        .collect()
}

/// `tracked` without each pull request whose record another writer changed
/// between `read`, what this run read before it asked the forge and the
/// remotes, and `now`, the records under the fork's lock; a note names each.
///
/// Two syncs of one fork take turns under its sync lock
/// ([`crate::store::SyncLock`]), so the other writer is one that takes none:
/// a sync of an older knives. It asked the forge while this one did, so which
/// of the two saw the newer state cannot be told. This run records nothing
/// over it: it neither writes that sync's transition again nor writes an
/// older state over its record, and the next sync compares with what that
/// one recorded.
fn unmoved(
    tracked: BTreeMap<u64, String>,
    read: &BTreeMap<u64, PullRecord>,
    now: &BTreeMap<u64, PullRecord>,
    report: &mut Report,
) -> BTreeMap<u64, String> {
    tracked
        .into_iter()
        .filter(|(number, _)| {
            let moved = read.get(number) != now.get(number);
            if moved {
                report.notes.push(format!(
                    "#{number} was recorded by another sync while this one asked the forge and \
                     the remotes; this run records nothing over it"
                ));
            }
            !moved
        })
        .collect()
}

/// Fetch, ask the forge, then record each tracked pull request's transition.
///
/// The caller holds the fork's sync lock ([`crate::store::SyncLock`]) and
/// opens `store` with no other lock ([`Store::open`]): every wait on the
/// network comes first, and the fork's lock is taken only after the last of
/// them, for the decision and the write ([`Store::reread_locked`]), so a
/// sync stalled on a fetch or on the forge keeps no other writer of the fork
/// waiting. Under the lock, each pull request's record is read again and one
/// another writer changed meanwhile is left as it was left ([`unmoved`]);
/// every other one is decided from the record as it is then.
pub fn sync_repo(input: SyncInput<'_>) -> anyhow::Result<Report> {
    let SyncInput {
        fork,
        store,
        forge,
        scribe,
        cache,
    } = input;
    let entry = fork.entry;
    let path = &fork.checkout.path;
    let name = scribe.repo();
    let mut report = Report {
        repo: fork.name.to_string(),
        ..Report::default()
    };
    // A published write knives' fetch did not take is said, and is no
    // failure of the sync: the gate that reads that write refuses on its own.
    report
        .notes
        .extend(fetch_all(path, fork.declared_publish_remotes())?);

    let seen = store.pull_heads(name);
    let foreign: BTreeSet<u64> = store.foreign_parent_numbers(name).into_iter().collect();
    let opened = if let Some(forge) = forge {
        match crate::snapshot::open(crate::snapshot::SnapshotConfig {
            forge,
            path,
            upstream: entry.remote(Role::Upstream),
            remotes: [entry.remote(Role::Origin), entry.remote(Role::Release)],
            cache_root: cache,
        }) {
            Ok(opened) => Some(opened),
            Err(error) => {
                report
                    .problems
                    .push(format!("pull request state unavailable: {error}"));
                return Ok(report);
            }
        }
    } else {
        report
            .notes
            .push("pull request state was not checked; branch columns are unknown".to_owned());
        None
    };
    let snapshot = match opened.as_ref() {
        Some(opened) => match opened.complete_with(&(&foreign, &seen), select_tracked_numbers) {
            Ok(snapshot) => Some(snapshot),
            Err(error) => {
                report
                    .problems
                    .push(format!("pull request state unavailable: {error}"));
                return Ok(report);
            }
        },
        None => None,
    };
    let tracked = snapshot.as_ref().map_or_else(
        || tracked_pull_requests(&[], &foreign, &seen),
        |snapshot| tracked_pull_requests(snapshot.ours(), &foreign, &seen),
    );
    let heads = pull_heads_or_problem(fork, &mut report);
    let summaries: &[PullSummary] = snapshot
        .as_ref()
        .map_or(&[], crate::snapshot::CompletedSnapshot::rows);
    // The last call that waits on the network; what it says is said after
    // the transitions, where it always was.
    let mut fetched = Report::default();
    fetch_foreign(path, entry.remote(Role::Upstream), &foreign, &mut fetched);

    let read = pull_records(store, name, &tracked);
    let _fork = store.reread_locked()?;
    let now = pull_records(store, name, &tracked);
    let tracked = unmoved(tracked, &read, &now, &mut report);
    record_tracked_pulls(
        TrackingInput {
            tracked,
            seen: &store.pull_heads(name),
            heads: &heads,
            summaries,
            snapshot: snapshot.as_ref(),
            scribe,
            store,
        },
        &mut report,
    )?;

    persist_snapshot(snapshot.as_ref(), &mut report);
    report.notes.extend(fetched.notes);
    report.problems.extend(fetched.problems);

    report.rows.sort_by_key(|row| row.number);
    store.save()?;
    Ok(report)
}

/// The sync's notes and problems, then one line per tracked pull request.
///
/// A note and a problem quote jj, git or the forge, and a row's label is
/// built from what the forge answered and the head ref it named, so each
/// reaches the terminal escaped; the transition and the forge state are this
/// module's own words, and the repository is a registry key.
pub fn render(report: &Report) -> String {
    let mut lines: Vec<String> = report
        .notes
        .iter()
        .map(|note| format!("! {}", crate::ledger::inline_human_text(note)))
        .collect();
    // What could not be answered, so an exit of 3 never arrives unexplained;
    // a problem can name a path from disk or another machine's ledger ref.
    lines.extend(
        report
            .problems
            .iter()
            .map(|problem| format!("? {}", crate::ledger::problem_human_text(problem))),
    );
    if report.rows.is_empty() {
        lines.push(format!("{}: no tracked pull requests", report.repo));
        return lines.join("\n");
    }
    lines.push(format!(
        "{}: {} tracked pull request(s)",
        report.repo,
        report.rows.len()
    ));
    for row in &report.rows {
        lines.push(format!(
            "  #{:<6} {:<10} {:<8} {}",
            row.number,
            row.state,
            row.forge_state
                .map_or_else(|| "unknown".to_owned(), |state| state.to_string()),
            crate::ledger::inline_human_text(&row.label)
        ));
    }
    lines.join("\n")
}

/// A command that could not answer must not report success, or a script gating
/// on it sees green.
pub const fn exit_for(report: &Report) -> Exit {
    if report.problems.is_empty() {
        Exit::Ok
    } else {
        Exit::Incomplete
    }
}

#[cfg(test)]
fn test_pull(number: u64, branch: &str) -> (BranchName, crate::forge::PullRequest) {
    (
        BranchName::new(branch),
        crate::forge::PullRequest {
            number,
            head_ref_name: branch.to_owned(),
            head_ref_oid: "aaaa".to_owned(),
            ..crate::forge::PullRequest::default()
        },
    )
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::*;
    use crate::forge::PullRequest;
    use crate::forge::fake::FakeForge;
    use crate::ids::BranchName;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn select_numbers(_: &crate::snapshot::Discovery<'_>, numbers: &[u64]) -> Vec<u64> {
        numbers.to_vec()
    }

    /// What the last sync recorded, spelled as the state file spells it.
    fn recorded<'a>(head: Option<&'a str>, state: Option<&str>) -> Recorded<'a> {
        Recorded {
            head,
            state: state.map(|state| state.parse().expect("a pull request state")),
        }
    }

    /// This run's sighting, spelled as the forge spells it.
    fn sighting<'a>(head: &'a str, state: Option<&str>) -> Sighting<'a> {
        Sighting {
            head,
            state: state.map(|state| state.parse().expect("a pull request state")),
        }
    }

    #[test]
    fn forge_state_wins_over_head_movement() {
        // Given: a pull request whose head moved AND which merged
        // Then: merged, because calling it advanced keeps us carrying landed work
        assert_eq!(
            classify_pull(
                recorded(Some("a"), Some("OPEN")),
                sighting("b", Some("MERGED"))
            ),
            PullState::Merged
        );
        assert_eq!(
            classify_pull(
                recorded(Some("a"), Some("OPEN")),
                sighting("b", Some("CLOSED"))
            ),
            PullState::Closed
        );
    }

    #[test]
    fn a_moved_head_on_an_open_pull_request_is_advanced() {
        assert_eq!(
            classify_pull(
                recorded(Some("a"), Some("OPEN")),
                sighting("b", Some("OPEN"))
            ),
            PullState::Advanced
        );
    }

    #[test]
    fn an_unmoved_head_is_unchanged() {
        assert_eq!(
            classify_pull(
                recorded(Some("a"), Some("OPEN")),
                sighting("a", Some("OPEN"))
            ),
            PullState::Unchanged
        );
    }

    #[test]
    fn a_head_recorded_without_a_state_is_a_prior_sighting_while_open() {
        // A record this version could not read leaves the head alone, as a run
        // without the forge does: settling and moving are still transitions,
        // and neither is a first sighting.
        assert_eq!(
            classify_pull(recorded(Some("a"), None), sighting("a", Some("MERGED"))),
            PullState::Merged
        );
        assert_eq!(
            classify_pull(recorded(Some("a"), None), sighting("b", Some("OPEN"))),
            PullState::Advanced
        );
    }

    #[test]
    fn a_settled_pull_request_the_forge_calls_open_again_is_reopened() {
        assert_eq!(
            classify_pull(
                recorded(Some("a"), Some("MERGED")),
                sighting("a", Some("OPEN"))
            ),
            PullState::Reopened
        );
        assert_eq!(
            transition_text(9, PullState::Reopened, "head-9").as_deref(),
            Some("#9 reopened")
        );
    }

    #[test]
    fn every_record_an_earlier_knives_wrote_reads_as_a_forge_state_or_a_legacy_label() {
        // The set is closed: the version that recorded transitions had exactly
        // these labels, and `merged`/`closed` already spell a forge state.
        for (record, expected) in [
            ("new", RecordedState::Legacy("new")),
            ("advanced", RecordedState::Legacy("advanced")),
            ("unchanged", RecordedState::Legacy("unchanged")),
            ("merged", RecordedState::Forge(ForgeState::Merged)),
            ("closed", RecordedState::Forge(ForgeState::Closed)),
            ("OPEN", RecordedState::Forge(ForgeState::Open)),
        ] {
            assert_eq!(record.parse::<RecordedState>(), Ok(expected), "{record}");
        }
        assert_eq!(
            "reopened".parse::<RecordedState>(),
            Err("`reopened` is not a pull request state".to_owned())
        );
    }

    #[test]
    fn a_first_sighting_is_new_rather_than_unchanged() {
        // Calling it unchanged made a first run against an empty state file read as
        // "nothing moved since last time", which is indistinguishable from a no-op.
        assert_eq!(
            classify_pull(Recorded::default(), sighting("a", Some("OPEN"))),
            PullState::New
        );
        assert_eq!(
            classify_pull(
                recorded(Some("a"), Some("OPEN")),
                sighting("a", Some("OPEN"))
            ),
            PullState::Unchanged
        );
        assert_eq!(
            classify_pull(
                recorded(Some("a"), Some("OPEN")),
                sighting("b", Some("OPEN"))
            ),
            PullState::Advanced
        );
    }

    #[test]
    fn a_first_sighting_is_new_even_when_the_forge_already_settled_it() {
        // A pull request that merged months before tracking started must not
        // replay as a "merged" event the moment sync first sees it: the forge
        // already holds that history, and the ledger should not.
        assert_eq!(
            classify_pull(Recorded::default(), sighting("a", Some("MERGED"))),
            PullState::New
        );
        assert_eq!(
            classify_pull(Recorded::default(), sighting("a", Some("CLOSED"))),
            PullState::New
        );
    }

    #[test]
    fn a_settled_pull_recorded_settled_before_is_unchanged() {
        // The forge repeats a terminal state on every run; that repetition is
        // not a new event, and parsing case-insensitively tolerates whatever
        // casing a previously recorded state happens to carry.
        assert_eq!(
            classify_pull(
                recorded(Some("a"), Some("MERGED")),
                sighting("a", Some("merged"))
            ),
            PullState::Unchanged
        );
        assert_eq!(
            classify_pull(
                recorded(Some("a"), Some("closed")),
                sighting("a", Some("CLOSED"))
            ),
            PullState::Unchanged
        );
    }

    #[test]
    fn state_matching_is_case_insensitive() {
        assert_eq!(
            classify_pull(
                recorded(Some("a"), Some("OPEN")),
                sighting("a", Some("merged"))
            ),
            PullState::Merged
        );
    }

    #[test]
    fn unchanged_and_new_pulls_have_no_transition_event() {
        // A first sighting and no movement are not facts this run observed.
        assert_eq!(transition_text(12, PullState::Unchanged, "head-12"), None);
        assert_eq!(transition_text(13, PullState::New, "head-13"), None);
    }

    #[test]
    fn a_row_serializes_both_the_transition_and_the_forge_state() {
        // `state` names what changed since the last sync; `forge_state` names
        // where the pull request stands now. A machine reader that only wants
        // the terminal state must not have to re-derive it from the transition.
        let row = Row {
            number: 1234,
            label: "feat/foo".to_owned(),
            state: PullState::Unchanged,
            forge_state: Some(ForgeState::Merged),
        };
        let value = serde_json::to_value(&row).unwrap();
        assert_eq!(value["state"], "unchanged");
        assert_eq!(value["forge_state"], "merged");
    }

    #[test]
    fn a_report_with_a_problem_does_not_exit_zero() {
        let blocked = Report {
            problems: vec!["forge unavailable".to_owned()],
            ..Report::default()
        };
        assert_eq!(exit_for(&blocked), Exit::Incomplete);
    }

    #[test]
    fn a_multi_line_problem_renders_on_one_readable_line() {
        // jj and git print more than one line ("Concurrent modification
        // detected" before the error; git's second "Another git process" line).
        let report = Report {
            repo: "demo".to_owned(),
            problems: vec![
                "could not sync: command `jj` failed (exit status: 1): \
                 Concurrent modification detected, resolving automatically.\n\
                 Error: Failed to update refs: refs/remotes/origin/main\r\n\n\
                 Hint: run \u{1b}[31mit\u{1b}[0m again"
                    .to_owned(),
            ],
            ..Report::default()
        };

        let text = render(&report);
        let problem = text.lines().next().unwrap_or_default();
        assert_eq!(
            problem,
            "? could not sync: command `jj` failed (exit status: 1): \
             Concurrent modification detected, resolving automatically.; \
             Error: Failed to update refs: refs/remotes/origin/main; \
             Hint: run \u{fffd}[31mit\u{fffd}[0m again"
        );
    }

    #[test]
    fn a_rows_label_and_a_note_render_with_control_characters_escaped() {
        // A label carries the head ref and the state the forge answered; a
        // note quotes jj, git or the forge.
        let report = Report {
            repo: "demo".to_owned(),
            rows: vec![Row {
                number: 1234,
                label: "feat/\u{1b}]0;pwned\u{7}foo".to_owned(),
                state: PullState::Unchanged,
                forge_state: Some(ForgeState::Merged),
            }],
            notes: vec!["fetched \u{1b}[2J".to_owned()],
            problems: Vec::new(),
        };

        let text = render(&report);

        assert!(!text.contains('\u{1b}'), "was: {text:?}");
        assert!(!text.contains('\u{7}'), "was: {text:?}");
        assert!(text.contains("! fetched \u{fffd}[2J"), "was: {text:?}");
        assert!(
            text.contains("feat/\u{fffd}]0;pwned\u{fffd}foo"),
            "was: {text:?}"
        );
    }

    #[test]
    fn a_wrapped_sentence_in_a_problem_stays_one_sentence() {
        // git wraps its advice at about 60 columns; a line that continues a
        // sentence starts lower-case and joins with a space, not "; ".
        let report = Report {
            repo: "demo".to_owned(),
            problems: vec![
                "could not fetch foreign #7: command `git` failed (exit status: 1): \
                 error: cannot lock ref 'refs/heads/pull/7': Unable to create \
                 '/r/.git/refs/heads/pull/7.lock': File exists.\n\n\
                 Another git process seems to be running in this repository, e.g.\n\
                 an editor opened by 'git commit'. Please make sure all processes\n\
                 are terminated then try again. If it still fails, a git process\n\
                 may have crashed in this repository earlier:\n\
                 remove the file manually to continue.\n\
                 From /r/upstream\n \
                 ! c242436..08646eb  refs/pull/7/head -> pull/7  (unable to update local ref)"
                    .to_owned(),
            ],
            ..Report::default()
        };

        let text = render(&report);
        let problem = text.lines().next().unwrap_or_default();
        assert_eq!(
            problem,
            "? could not fetch foreign #7: command `git` failed (exit status: 1): \
             error: cannot lock ref 'refs/heads/pull/7': Unable to create \
             '/r/.git/refs/heads/pull/7.lock': File exists.; \
             Another git process seems to be running in this repository, e.g. \
             an editor opened by 'git commit'. Please make sure all processes \
             are terminated then try again. If it still fails, a git process \
             may have crashed in this repository earlier: \
             remove the file manually to continue.; \
             From /r/upstream; \
             ! c242436..08646eb  refs/pull/7/head -> pull/7  (unable to update local ref)"
        );
    }

    #[test]
    fn a_lower_case_message_prefix_starts_a_new_message() {
        // git prints each `fatal:`/`error:` line as its own message; only its
        // wrapped advice ("and the repository exists.") continues a sentence.
        let report = Report {
            repo: "demo".to_owned(),
            problems: vec![
                "could not fetch foreign #7: command `git` failed (exit status: 128): \
                 fatal: '/r/upstream.git' does not appear to be a git repository\n\
                 fatal: Could not read from remote repository.\n\n\
                 Please make sure you have the correct access rights\n\
                 and the repository exists."
                    .to_owned(),
            ],
            ..Report::default()
        };

        let text = render(&report);
        let problem = text.lines().next().unwrap_or_default();
        assert_eq!(
            problem,
            "? could not fetch foreign #7: command `git` failed (exit status: 128): \
             fatal: '/r/upstream.git' does not appear to be a git repository; \
             fatal: Could not read from remote repository.; \
             Please make sure you have the correct access rights \
             and the repository exists."
        );
    }
    #[test]
    fn cache_write_failure_is_a_note_and_does_not_make_sync_incomplete() {
        // A cache write happens after the live batch; losing it must not change
        // the successful run into an incomplete one.
        let cache = tempfile::tempdir().expect("cache directory");
        std::fs::write(cache.path().join("forge"), "not a directory")
            .expect("block the cache parent");
        let forge = FakeForge {
            pull_requests: BTreeMap::from([(
                BranchName::new("feat/alpha"),
                PullRequest {
                    number: 7,
                    head_ref_name: "feat/alpha".to_owned(),
                    ..PullRequest::default()
                },
            )]),
            ..FakeForge::default()
        };
        let opened = crate::snapshot::open(crate::snapshot::SnapshotConfig {
            forge: &forge,
            path: Path::new("/fake"),
            upstream: "https://forge.invalid/fake-owner/fake-repo",
            remotes: ["origin", "release"],
            cache_root: Some(cache.path()),
        })
        .expect("open snapshot");
        let snapshot = opened
            .complete_with(&[7_u64][..], select_numbers)
            .expect("fetch pull request");
        let mut report = Report::default();

        persist_snapshot(Some(&snapshot), &mut report);

        assert!(
            report
                .notes
                .iter()
                .any(|note| note.starts_with("forge cache not saved:")),
            "was: {report:?}"
        );
        assert!(report.problems.is_empty(), "was: {report:?}");
        assert_eq!(exit_for(&report), Exit::Ok);
    }

    #[test]
    fn an_informational_note_alone_still_exits_zero() {
        // Notes describe; problems mean the command could not answer.
        let chatty = Report {
            notes: vec!["nothing tracked yet".to_owned()],
            ..Report::default()
        };
        assert_eq!(exit_for(&chatty), Exit::Ok);
    }
}

#[cfg(test)]
mod tracking_tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::{test_pull, *};
    use crate::forge::PullSummary;

    #[test]
    fn every_listed_pull_request_is_tracked_even_with_no_local_bookmark() {
        // Scoping now happens upstream, by head repository, so everything reaching
        // here is ours. It used to additionally require a local bookmark, which hid
        // any branch we had pushed but did not have checked out in this clone: the
        // The forge reported 13 open pull requests for a real repository and knives reported
        // 12, and the missing one was the single most actionable of them.
        let pull_requests: Vec<PullSummary> = [
            test_pull(1, "feat/checked-out"),
            test_pull(2, "feat/pushed-only"),
        ]
        .map(|(_, pull_request)| PullSummary::of(&pull_request))
        .into();
        let foreign: BTreeSet<u64> = BTreeSet::new();

        let tracked = tracked_pull_requests(&pull_requests, &foreign, &BTreeMap::new());

        let mut numbers: Vec<u64> = tracked.keys().copied().collect();
        numbers.sort_unstable();
        assert_eq!(numbers, vec![1, 2], "tracked the wrong set: {tracked:?}");
    }

    #[test]
    fn a_previously_tracked_number_stays_tracked_after_it_closes() {
        // It is absent from the list, and telling merged from closed is exactly
        // what the next step needs to do.
        let seen: BTreeMap<String, String> =
            std::iter::once(("99".to_owned(), "aaaa".to_owned())).collect();
        let tracked = tracked_pull_requests(&[], &BTreeSet::new(), &seen);
        assert!(tracked.contains_key(&99));
    }

    #[test]
    fn a_foreign_parent_is_tracked_without_a_listed_pull_request() {
        let foreign: BTreeSet<u64> = std::iter::once(4677).collect();
        let tracked = tracked_pull_requests(&[], &foreign, &BTreeMap::new());
        assert!(tracked[&4677].contains("foreign"));
    }
}

#[cfg(test)]
mod repeated_transition_tests {
    use super::*;
    use crate::ledger::Kind;

    fn event(text: &str, pr: Option<u64>) -> Entry {
        Entry {
            ts: "2026-10-10T00:00:00Z".to_owned(),
            owner: "a-test".to_owned(),
            email: None,
            subject: Some("feat/alpha".to_owned()),
            kind: Kind::Event,
            disposition: None,
            statement: None,
            text: text.to_owned(),
            evidence: Vec::new(),
            anchor: None,
            anchor_ref: None,
            pr,
            parents: Vec::new(),
            fix_files: Vec::new(),
            decided_files: Vec::new(),
            resolution_files: Vec::new(),
            loss_references: Vec::new(),
            claim_change: None,
            claim_change_why: None,
            previous_owner: None,
            previous_kind: None,
            previous_started: None,
            previous_last_seen: None,
            previous_why: None,
            historical: None,
            inherited_predecessor: None,
        }
    }

    #[test]
    fn the_ledger_holds_a_transition_only_when_it_is_the_newest_about_that_pull() {
        let merged = event("#632 merged", Some(632));
        let reopened = event("#632 reopened", Some(632));
        let closed = event("#632 closed", Some(632));
        assert!(holds_transition(
            std::slice::from_ref(&merged),
            632,
            Some(632),
            "#632 merged"
        ));
        // The same text stated against another pull request is not the same
        // transition.
        assert!(!holds_transition(
            std::slice::from_ref(&merged),
            632,
            None,
            "#632 merged"
        ));
        // Closed, reopened, closed again: the second close is a transition.
        assert!(!holds_transition(
            &[closed, reopened],
            632,
            Some(632),
            "#632 closed"
        ));
        // Another pull request's events do not hide this one's.
        assert!(holds_transition(
            &[merged, event("#633 closed", Some(633))],
            632,
            Some(632),
            "#632 merged"
        ));
    }
}

#[cfg(test)]
mod comment_activity_tests {
    use super::{test_pull, *};
    use crate::forge::{
        Forge, ForgeError, PullFacts, PullRequest, PullSummary, RepoIdentity, SweepEntry,
        SweepPage, TimelineEvent,
    };
    use crate::ids::UpstreamName;
    use crate::store::Store;
    use std::path::Path;
    use std::process::Command;
    use tempfile::TempDir;

    #[derive(Debug)]
    struct ErroringForge {
        pull_requests: Vec<PullRequest>,
        newest_comments: BTreeMap<u64, String>,
        error_on_comment: Option<u64>,
    }

    impl Forge for ErroringForge {
        fn repo_identity(
            &self,
            _repo: &Path,
            _upstream: &str,
            _origin: &str,
        ) -> Result<RepoIdentity, ForgeError> {
            Ok(RepoIdentity {
                name_with_owner: "fake-owner/fake-repo".to_owned(),
                id: "FAKEID".to_owned(),
            })
        }

        fn list_pull_requests(
            &self,
            _repo: &Path,
            _target: &RepoIdentity,
            _authors: &[String],
        ) -> Result<Vec<PullSummary>, ForgeError> {
            Ok(self.pull_requests.iter().map(PullSummary::of).collect())
        }

        fn sweep(&self, _repo: &Path, _target: &RepoIdentity) -> Result<SweepPage, ForgeError> {
            let mut entries = self
                .pull_requests
                .iter()
                .map(|pull| SweepEntry {
                    number: pull.number,
                    updated_at: pull.updated_at.clone(),
                    state: pull.state.clone(),
                })
                .collect::<Vec<_>>();
            entries.sort_unstable_by(|left, right| {
                right
                    .updated_at
                    .cmp(&left.updated_at)
                    .then_with(|| left.number.cmp(&right.number))
            });
            Ok(SweepPage {
                entries,
                has_next_page: false,
            })
        }

        fn pull_facts(
            &self,
            _repo: &Path,
            _target: &RepoIdentity,
            numbers: &[u64],
        ) -> Result<BTreeMap<u64, PullFacts>, ForgeError> {
            if self
                .error_on_comment
                .is_some_and(|number| numbers.contains(&number))
            {
                return Err(ForgeError::Query {
                    detail: "comment fetch failed".to_owned(),
                });
            }
            Ok(numbers
                .iter()
                .filter_map(|number| {
                    self.pull_requests
                        .iter()
                        .find(|pull| pull.number == *number)
                        .map(|pull| {
                            (
                                *number,
                                PullFacts {
                                    pull: pull.clone(),
                                    details: crate::forge::PullDetails::default(),
                                    newest_comment: self.newest_comments.get(number).cloned(),
                                },
                            )
                        })
                })
                .collect())
        }

        fn pull_timeline(
            &self,
            _repo: &Path,
            _target: &RepoIdentity,
            _number: u64,
        ) -> Result<Vec<TimelineEvent>, ForgeError> {
            Err(ForgeError::Query {
                detail: "comment fetch failed".to_owned(),
            })
        }
    }

    struct PullListUnavailable;

    impl Forge for PullListUnavailable {
        fn repo_identity(
            &self,
            _repo: &Path,
            _upstream: &str,
            _origin: &str,
        ) -> Result<RepoIdentity, ForgeError> {
            Ok(RepoIdentity {
                name_with_owner: "fake-owner/fake-repo".to_owned(),
                id: "FAKEID".to_owned(),
            })
        }

        fn list_pull_requests(
            &self,
            _repo: &Path,
            _target: &RepoIdentity,
            _authors: &[String],
        ) -> Result<Vec<PullSummary>, ForgeError> {
            Err(ForgeError::Command {
                command: "gh pr list".to_owned(),
                dir: "/repo".to_owned(),
                code: 1,
                stderr: "unavailable".to_owned(),
            })
        }

        fn sweep(&self, _repo: &Path, _target: &RepoIdentity) -> Result<SweepPage, ForgeError> {
            Err(ForgeError::Command {
                command: "gh pr list".to_owned(),
                dir: "/repo".to_owned(),
                code: 1,
                stderr: "unavailable".to_owned(),
            })
        }

        fn pull_facts(
            &self,
            _repo: &Path,
            _target: &RepoIdentity,
            _numbers: &[u64],
        ) -> Result<BTreeMap<u64, PullFacts>, ForgeError> {
            Ok(BTreeMap::new())
        }

        fn pull_timeline(
            &self,
            _repo: &Path,
            _target: &RepoIdentity,
            _number: u64,
        ) -> Result<Vec<TimelineEvent>, ForgeError> {
            Ok(Vec::new())
        }
    }

    /// Spawns `jj` (and sync itself spawns more), so every test using this
    /// fixture holds the environment lock for its whole body: a spawn racing a
    /// test that legally mutates PATH fails here, looking like a real flake.
    fn local_entry(temp: &TempDir) -> crate::config::RepoEntry {
        let work = temp.path().join("work");
        let origin = temp.path().join("origin");
        let jj = || {
            let mut cmd = Command::new("jj");
            cmd.env("JJ_USER", "Knives Lab")
                .env("JJ_EMAIL", "knives-lab@example.test");
            cmd
        };
        assert!(
            jj().args(["git", "init", "--colocate"])
                .arg(&work)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            jj().args(["git", "init", "--colocate"])
                .arg(&origin)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            jj().args(["git", "remote", "add", "origin"])
                .arg(&origin)
                .current_dir(&work)
                .status()
                .unwrap()
                .success()
        );
        crate::config::RepoEntry::new(
            origin.to_string_lossy().into_owned(),
            origin.to_string_lossy().into_owned(),
        )
    }

    /// A scribe writing into the fixture's own directory. Every test that calls
    /// `sync_repo` needs one, and none of them may reach the real config home.
    fn test_scribe(temp: &TempDir, name: &UpstreamName) -> crate::ledger::Scribe {
        crate::ledger::Scribe::new(
            crate::ledger::Ledger::at(temp.path().join("ledger")),
            name.clone(),
            temp.path().to_owned(),
            "a-test".to_owned(),
        )
    }

    #[test]
    fn pull_request_list_failure_is_incomplete_not_informational() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let mut store = Store::open(
            temp.path().join("state.json"),
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();

        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&PullListUnavailable),
            scribe: &test_scribe(&temp, &UpstreamName::new("test-repo")),
            cache: None,
        })
        .unwrap();

        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("pull request state unavailable")),
            "was: {report:?}"
        );
        assert!(report.notes.is_empty(), "was: {report:?}");
        assert_eq!(exit_for(&report), Exit::Incomplete);
    }

    #[test]
    fn pull_ref_failure_is_incomplete_not_informational() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let mut entry = local_entry(&temp);
        entry.upstream = temp.path().join("missing-upstream").display().to_string();
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let mut store = Store::open(
            temp.path().join("state.json"),
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        let forge = ErroringForge {
            pull_requests: Vec::new(),
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };

        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge),
            scribe: &test_scribe(&temp, &UpstreamName::new("test-repo")),
            cache: None,
        })
        .unwrap();

        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("could not read pull refs")),
            "was: {report:?}"
        );
        assert!(report.notes.is_empty(), "was: {report:?}");
        assert_eq!(exit_for(&report), Exit::Incomplete);
    }

    #[test]
    fn no_github_skips_forge_queries_and_reports_the_unknown_state() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let mut store = Store::open(
            temp.path().join("state.json"),
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();

        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: None,
            scribe: &test_scribe(&temp, &UpstreamName::new("test-repo")),
            cache: None,
        })
        .unwrap();

        assert!(
            report
                .notes
                .iter()
                .any(|note| note.contains("pull request state was not checked")),
            "was: {report:?}"
        );
        assert!(report.problems.is_empty(), "was: {report:?}");
    }

    #[test]
    fn comment_activity_reports_once_and_mark_persists() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let scribe = test_scribe(&temp, &repo_name);

        // First sync: PR #42 with comment activity
        let (_branch, pull_request) = test_pull(42, "feat/alpha");
        let forge_first = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::from([(42, "2026-07-30T10:00:00Z".to_owned())]),
            error_on_comment: None,
        };

        let mut store = Store::open(
            store_path.clone(),
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        store.record_comment_mark(&repo_name, 42, "2026-07-29T10:00:00Z");
        let report1 = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge_first),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();
        store.save().unwrap();

        // Verify: comment activity note appears with exact message
        assert!(
            report1
                .notes
                .iter()
                .any(|n| n.contains("42") && n.contains("comment activity")),
            "first sync should report comment activity: {report1:?}"
        );
        // Verify: mark was recorded in store
        assert_eq!(
            store.comment_mark(&repo_name, 42),
            Some("2026-07-30T10:00:00Z"),
            "comment mark not recorded in store"
        );

        // Second sync: same comment timestamp, no new activity
        let (_branch, pull_request) = test_pull(42, "feat/alpha");
        let forge_second = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::from([(42, "2026-07-29T10:00:00Z".to_owned())]),
            error_on_comment: None,
        };

        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        let report2 = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge_second),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();

        // Verify: no comment activity note on second run (mark unchanged)
        assert!(
            !report2.notes.iter().any(|n| n.contains("comment activity")),
            "second sync should not report unchanged comment: {report2:?}"
        );
        assert_eq!(
            store.comment_mark(&repo_name, 42),
            Some("2026-07-30T10:00:00Z")
        );
    }

    #[test]
    fn comment_batch_failure_is_incomplete_and_does_not_classify_rows() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let (_branch, pull_request) = test_pull(42, "feat/alpha");
        let forge = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::new(),
            error_on_comment: Some(42),
        };
        let mut store = Store::open(
            temp.path().join("state.json"),
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge),
            scribe: &test_scribe(&temp, &repo_name),
            cache: None,
        })
        .unwrap();

        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("pull request state unavailable")),
            "batch failure was not reported: {report:?}"
        );
        assert!(
            report.rows.is_empty(),
            "batch failure classified rows: {report:?}"
        );
        assert_eq!(exit_for(&report), Exit::Incomplete);
    }

    #[test]
    fn first_sync_records_comment_activity_without_a_note() {
        let _lock = crate::config::test_support::environment_lock();
        // Given: a previously unseen open pull request with an existing comment
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let (_branch, pull_request) = test_pull(42, "feat/alpha");
        let forge = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::from([(42, "2026-07-30T10:00:00Z".to_owned())]),
            error_on_comment: None,
        };
        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();

        // When: the first sync observes the historical comment
        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge),
            scribe: &test_scribe(&temp, &repo_name),
            cache: None,
        })
        .unwrap();

        // Then: its timestamp is remembered without announcing old activity
        assert_eq!(
            store.comment_mark(&repo_name, 42),
            Some("2026-07-30T10:00:00Z")
        );
        assert!(
            !report
                .notes
                .iter()
                .any(|note| note.contains("comment activity"))
        );
    }

    #[test]
    fn a_closed_pull_request_does_not_record_comment_activity() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let (_branch, mut pull_request) = test_pull(42, "feat/alpha");
        pull_request.state = "CLOSED".to_owned();
        let forge = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::from([(42, "2026-07-30T10:00:00Z".to_owned())]),
            error_on_comment: None,
        };
        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        // A first sighting of a closed pull is `New`, not `Closed` (that
        // history belongs to the forge). Seed a prior open state so this
        // sync observes the open-to-closed transition under test.
        store.record_pull_state(&repo_name, 42, ForgeState::Open);

        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge),
            scribe: &test_scribe(&temp, &repo_name),
            cache: None,
        })
        .unwrap();

        assert_eq!(
            report.rows.first().map(|row| &row.state),
            Some(&PullState::Closed)
        );
        assert_eq!(store.comment_mark(&repo_name, 42), None);
        assert!(
            !report
                .notes
                .iter()
                .any(|note| note.contains("comment activity"))
        );
    }

    #[test]
    fn a_first_sighting_of_an_already_merged_pull_is_new_with_no_ledger_event() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let (_branch, mut pull_request) = test_pull(42, "feat/alpha");
        pull_request.state = "MERGED".to_owned();
        let forge = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };
        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        let ledger = crate::ledger::Ledger::at(temp.path().join("ledger"));

        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge),
            scribe: &test_scribe(&temp, &repo_name),
            cache: None,
        })
        .unwrap();

        // The forge already holds this pull request's whole history; a first
        // sighting must not replay months of it into the ledger as one event.
        assert_eq!(
            report.rows.first().map(|row| &row.state),
            Some(&PullState::New),
            "was: {report:?}"
        );
        assert!(
            ledger.read().unwrap().entries.is_empty(),
            "a first sighting must not write a ledger event"
        );
        assert_eq!(store.pull_state(&repo_name, 42), Some("MERGED"));
    }

    #[test]
    fn a_second_sync_of_an_already_merged_pull_is_unchanged_with_no_ledger_event() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let (_branch, mut pull_request) = test_pull(42, "feat/alpha");
        pull_request.state = "MERGED".to_owned();
        let scribe = test_scribe(&temp, &repo_name);
        let ledger = crate::ledger::Ledger::at(temp.path().join("ledger"));

        // First sync: the first sighting, already merged.
        let forge_first = ErroringForge {
            pull_requests: vec![pull_request.clone()],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };
        let mut store = Store::open(
            store_path.clone(),
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge_first),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();
        store.save().unwrap();

        // Second sync: the forge still reports the same merged pull request.
        let forge_second = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };
        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge_second),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();

        assert_eq!(
            report.rows.first().map(|row| &row.state),
            Some(&PullState::Unchanged),
            "was: {report:?}"
        );
        assert!(
            ledger.read().unwrap().entries.is_empty(),
            "a settled pull that repeats settled must not write a second event"
        );
    }

    #[test]
    fn a_pull_request_that_merges_between_syncs_writes_one_merged_event() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let scribe = test_scribe(&temp, &repo_name);
        let ledger = crate::ledger::Ledger::at(temp.path().join("ledger"));

        // First sync: open.
        let (_branch, pull_request) = test_pull(42, "feat/alpha");
        let forge_first = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };
        let mut store = Store::open(
            store_path.clone(),
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge_first),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();
        store.save().unwrap();

        // Second sync: merged.
        let (_branch, mut merged_pull_request) = test_pull(42, "feat/alpha");
        merged_pull_request.state = "MERGED".to_owned();
        let forge_second = ErroringForge {
            pull_requests: vec![merged_pull_request],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };
        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge_second),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();

        assert_eq!(
            report.rows.first().map(|row| &row.state),
            Some(&PullState::Merged),
            "was: {report:?}"
        );
        let events = ledger.read().unwrap().entries;
        assert_eq!(events.len(), 1, "was: {events:?}");
        assert_eq!(
            events.first().map(|event| event.text.as_str()),
            Some("#42 merged")
        );
    }

    #[test]
    fn a_record_another_sync_wrote_while_this_one_asked_the_forge_is_left_as_it_wrote_it() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let scribe = test_scribe(&temp, &repo_name);
        let ledger = crate::ledger::Ledger::at(temp.path().join("ledger"));
        let open = |path: &Path| {
            Store::open(
                path.to_owned(),
                &crate::config::FormerNames::new(),
                &[&fork.upstream],
            )
            .unwrap()
        };
        let forge = |pull_request: PullRequest| ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };

        // Given: #42 recorded open at aaaa by a first sync.
        let (_branch, first) = test_pull(42, "feat/alpha");
        sync_repo(SyncInput {
            fork: &fork,
            store: &mut open(&store_path),
            forge: Some(&forge(first)),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();

        // And: this sync's read of the state file, then another sync's record
        // of #42 merged at cccc, and its event, before this one takes the
        // fork's lock.
        let mut this = open(&store_path);
        let mut other = open(&store_path);
        other.record_pull_head(&repo_name, 42, "cccc");
        other.record_pull_state(&repo_name, 42, ForgeState::Merged);
        other.save().unwrap();
        let _ = scribe
            .event(Some("feat/alpha"), "#42 merged".to_owned(), None)
            .unwrap();

        // When: this sync, whose forge said #42 was open at bbbb, records.
        let (_branch, mut stale) = test_pull(42, "feat/alpha");
        stale.head_ref_oid = "bbbb".to_owned();
        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut this,
            forge: Some(&forge(stale)),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();

        // Then: it records nothing over the other sync's record, and writes no
        // transition of its own (read against that record, a reopen), and
        // says so.
        assert!(
            report.rows.iter().all(|row| row.number != 42),
            "was: {report:?}"
        );
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.starts_with("#42 was recorded by another sync")),
            "was: {report:?}"
        );
        let texts: Vec<String> = ledger
            .read()
            .unwrap()
            .entries
            .into_iter()
            .map(|entry| entry.text)
            .collect();
        assert_eq!(texts, ["#42 merged"]);
        let after = open(&store_path);
        assert_eq!(
            after.pull_heads(&repo_name).get("42").map(String::as_str),
            Some("cccc")
        );
        assert_eq!(after.pull_state(&repo_name, 42), Some("MERGED"));
    }

    #[test]
    fn an_open_pull_requests_moved_head_is_advanced() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let scribe = test_scribe(&temp, &repo_name);

        // First sync: open at head "aaaa".
        let (_branch, pull_request) = test_pull(42, "feat/alpha");
        let forge_first = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };
        let mut store = Store::open(
            store_path.clone(),
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge_first),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();
        store.save().unwrap();

        // Second sync: still open, head moved.
        let (_branch, mut moved_pull_request) = test_pull(42, "feat/alpha");
        moved_pull_request.head_ref_oid = "bbbb".to_owned();
        let forge_second = ErroringForge {
            pull_requests: vec![moved_pull_request],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };
        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();
        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge_second),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();

        assert_eq!(
            report.rows.first().map(|row| &row.state),
            Some(&PullState::Advanced),
            "was: {report:?}"
        );
    }

    /// A state file an earlier knives left: `pull_states` spelled as this
    /// version's writer cannot spell them, beside the heads that run saw.
    fn write_state_left_by_an_earlier_knives(
        path: &Path,
        heads: &[(u64, &str)],
        states: &[(u64, &str)],
    ) {
        let heads: serde_json::Map<String, serde_json::Value> = heads
            .iter()
            .map(|(number, head)| (number.to_string(), serde_json::Value::from(*head)))
            .collect();
        let states: serde_json::Map<String, serde_json::Value> = states
            .iter()
            .map(|(number, state)| {
                (
                    format!("test-repo#{number}"),
                    serde_json::Value::from(*state),
                )
            })
            .collect();
        let state = serde_json::json!({
            "pull_heads": { "test-repo": heads },
            "pull_states": states,
        });
        std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
    }

    #[test]
    fn legacy_transition_records_read_as_open_and_are_replaced_by_the_forge_state() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let scribe = test_scribe(&temp, &repo_name);
        let ledger = crate::ledger::Ledger::at(temp.path().join("ledger"));
        let (_branch, mut settled) = test_pull(42, "feat/alpha");
        settled.state = "CLOSED".to_owned();
        let (_branch, still_open) = test_pull(43, "feat/beta");
        let forge = ErroringForge {
            pull_requests: vec![settled, still_open],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };
        // Given: records written by a knives that stored the transition it
        // classified rather than the forge's state, both for pull requests
        // that run believed open.
        write_state_left_by_an_earlier_knives(
            &store_path,
            &[(42, "aaaa"), (43, "aaaa")],
            &[(42, "unchanged"), (43, "advanced")],
        );
        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();

        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();

        // Then: the one that settled reports closed and the one still open
        // reports unchanged — read as settled it would report reopened — both
        // records are replaced, and the reading is one note, not a problem.
        assert_eq!(
            report
                .rows
                .iter()
                .map(|row| (row.number, row.state))
                .collect::<Vec<_>>(),
            vec![(42, PullState::Closed), (43, PullState::Unchanged)],
            "was: {report:?}"
        );
        assert!(report.problems.is_empty(), "was: {report:?}");
        let legacy: Vec<&String> = report
            .notes
            .iter()
            .filter(|note| note.contains("an earlier knives recorded"))
            .collect();
        assert_eq!(legacy.len(), 1, "was: {report:?}");
        assert!(
            legacy.first().is_some_and(|note| {
                note.contains("#42 `unchanged`") && note.contains("#43 `advanced`")
            }),
            "was: {legacy:?}"
        );
        assert_eq!(store.pull_state(&repo_name, 42), Some("CLOSED"));
        assert_eq!(store.pull_state(&repo_name, 43), Some("OPEN"));
        let events = ledger.read().unwrap().entries;
        assert_eq!(
            events
                .iter()
                .map(|event| event.text.as_str())
                .collect::<Vec<_>>(),
            vec!["#42 closed"],
            "was: {events:?}"
        );
    }

    #[test]
    fn a_legacy_record_without_a_head_is_a_prior_sighting_not_a_first_one() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let scribe = test_scribe(&temp, &repo_name);
        let ledger = crate::ledger::Ledger::at(temp.path().join("ledger"));
        let (_branch, mut pull_request) = test_pull(42, "feat/alpha");
        pull_request.state = "MERGED".to_owned();
        let forge = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };
        // Given: a legacy record alone, the shape a hand-written state file
        // takes. With no head to fall back on, the record is the only evidence
        // that this pull request was seen before.
        write_state_left_by_an_earlier_knives(&store_path, &[], &[(42, "unchanged")]);
        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();

        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge),
            scribe: &scribe,
            cache: None,
        })
        .unwrap();

        // Then: it settled since that sighting, which is a transition, not the
        // silent first sighting an unrecorded pull request would be.
        assert_eq!(
            report.rows.first().map(|row| &row.state),
            Some(&PullState::Merged),
            "was: {report:?}"
        );
        assert_eq!(store.pull_state(&repo_name, 42), Some("MERGED"));
        let events = ledger.read().unwrap().entries;
        assert_eq!(
            events.first().map(|event| event.text.as_str()),
            Some("#42 merged"),
            "was: {events:?}"
        );
    }

    #[test]
    fn an_unknown_recorded_state_is_a_problem_that_still_records_the_head_and_state() {
        let _lock = crate::config::test_support::environment_lock();
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let entry = local_entry(&temp);
        let fork = Fork::at("test-repo", &entry, &temp.path().join("work"));
        let (_branch, pull_request) = test_pull(42, "feat/alpha");
        let forge = ErroringForge {
            pull_requests: vec![pull_request],
            newest_comments: BTreeMap::new(),
            error_on_comment: None,
        };
        // Given: a record in a spelling no version of knives ever wrote, on a
        // pull request whose head has since moved.
        write_state_left_by_an_earlier_knives(&store_path, &[(42, "bbbb")], &[(42, "garbage")]);
        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .unwrap();

        let report = sync_repo(SyncInput {
            fork: &fork,
            store: &mut store,
            forge: Some(&forge),
            scribe: &test_scribe(&temp, &repo_name),
            cache: None,
        })
        .unwrap();

        // Then: the token is reported, but the row is classified from the head
        // and this run's head and state replace the record, so the problem
        // does not repeat next run.
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("recorded state of #42 unreadable")),
            "was: {report:?}"
        );
        assert_eq!(
            report.rows.first().map(|row| &row.state),
            Some(&PullState::Advanced),
            "was: {report:?}"
        );
        assert_eq!(store.pull_state(&repo_name, 42), Some("OPEN"));
        assert_eq!(
            store.pull_heads(&repo_name).get("42").map(String::as_str),
            Some("aaaa")
        );
    }

    #[test]
    fn a_run_without_the_forge_leaves_a_legacy_record_and_drops_an_unreadable_one() {
        // `sync_repo` without a forge cannot see a pull request the checkout
        // has no ref for, so this drives the tracking step directly.
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("state.json");
        let repo_name = UpstreamName::new("test-repo");
        let scribe = test_scribe(&temp, &repo_name);
        write_state_left_by_an_earlier_knives(
            &store_path,
            &[(42, "aaaa"), (43, "aaaa")],
            &[(42, "unchanged"), (43, "garbage")],
        );
        let mut store = Store::open(
            store_path,
            &crate::config::FormerNames::new(),
            &[&repo_name],
        )
        .unwrap();
        let seen = store.pull_heads(&repo_name);
        let heads = BTreeMap::from([(42, "aaaa".to_owned()), (43, "aaaa".to_owned())]);
        let run = |store: &mut Store| {
            let mut report = Report::default();
            record_tracked_pulls(
                TrackingInput {
                    tracked: BTreeMap::from([(42, "#42".to_owned()), (43, "#43".to_owned())]),
                    seen: &seen,
                    heads: &heads,
                    summaries: &[],
                    snapshot: None,
                    scribe: &scribe,
                    store,
                },
                &mut report,
            )
            .unwrap();
            report
        };

        let first = run(&mut store);

        // Then: nothing is recorded over a state nobody observed, so the legacy
        // record stays and is not announced as replaced; the unreadable one is
        // dropped with its problem, and neither is heard from again.
        assert!(first.notes.is_empty(), "was: {first:?}");
        assert_eq!(first.problems.len(), 1, "was: {first:?}");
        assert_eq!(store.pull_state(&repo_name, 42), Some("unchanged"));
        assert_eq!(store.pull_state(&repo_name, 43), None);

        let second = run(&mut store);
        assert!(second.problems.is_empty(), "was: {second:?}");
        assert!(second.notes.is_empty(), "was: {second:?}");
    }
}
