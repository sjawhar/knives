//! Carrying the ledger between machines: the send every write makes before
//! it exits, the sweep, and the pull a command runs before it decides
//! something from the ledger.
//!
//! A write on a fork that shares its ledger is on the ledger's remote when
//! the command exits, or the command says it is not and exits 3
//! ([`send_now`]): other machines decide from what the remote holds, so an
//! entry left here for some later command to carry is one they cannot see.
//! A send and a sweep are single-flight: each waits for the ledger's lock,
//! while its holder shows work and saying whom it waits for
//! ([`FileLock::acquire_ledger`]), and then runs its own pass, so a burst of
//! writes goes out one after another, each finding sent what an earlier one
//! carried. A sweep is run by hand, to send what a write could not or to
//! pull, and its caller reads its outcome; the problems of either are kept
//! in the [`sweep_log`].
//!
//! A command that decides something from the ledger pulls first ([`pull`]),
//! and decides only from a ledger it could pull, or says it could not. A
//! report says so in its problems and still answers from the entries this
//! machine has, because the person reading it sees the staleness there. A
//! release write has nowhere to say so that would undo it, so the same
//! problem refuses it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{ConfigError, Registry};
use crate::ids::UpstreamName;
use crate::ledger::Ledger;
use crate::ledger_git::{self, GitError};
use crate::lock::{FileLock, LockError, LockHolder, LockWait};

mod claim;
mod destinations;
mod join;
mod kept;
#[cfg(test)]
mod lab;
mod pulled;
mod sent;

pub use claim::{
    Becomes, ClaimChange, ClaimChanged, ClaimOutcome, LedgerFailure, NoClaim, NotApplied,
    change_claim, read_claim,
};
pub use destinations::{
    Destination, Destinations, SharedFork, Unreached, destinations, ledger_of, ledger_repositories,
    shared_fork, unpullable,
};
use kept::keep;
pub use pulled::{Backlog, Pulled, pull, pull_at, pull_at_within};
pub use sent::{SentNow, Unsent, send_now};

/// The remote every destination pushes to and pulls from.
const REMOTE: &str = "origin";

#[derive(Debug, thiserror::Error)]
pub enum SweepError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Ledger(#[from] crate::ledger::LedgerError),
    #[error(transparent)]
    Registry(#[from] ConfigError),
    #[error("{git_dir}: {detail}")]
    Config { git_dir: PathBuf, detail: String },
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
    #[error(
        "{path} is not a sweep record this knives can read ({source}); remove it, and the \
         next sweep writes it afresh"
    )]
    Record {
        path: PathBuf,
        source: serde_json::Error,
    },
    /// A shared fork's ledger that no git directory here reaches and that
    /// could not be joined ([`Destinations::unreached_problem`]).
    #[error("{problem}")]
    Unreached { problem: String },
}

/// The problem each of `forks` has from where the ledger at `root` travels:
/// every one of them, when that could not be read; else each fork no git
/// directory reaches, as its `unreached` entry says.
fn setup_problems(
    root: &Path,
    forks: &[&UpstreamName],
    unreached: Result<&BTreeMap<UpstreamName, Unreached>, &SweepError>,
) -> BTreeMap<UpstreamName, Vec<String>> {
    forks
        .iter()
        .filter_map(|fork| {
            let problem = match unreached {
                Err(error) => format!("could not pull the ledger: {error}"),
                Ok(unreached) => Destinations::unreached_problem(root, fork, unreached.get(*fork)?),
            };
            Some(((*fork).clone(), vec![problem]))
        })
        .collect()
}

/// Where the failures of the last sweep, or of the last write's send
/// ([`send_now`]), are, and only while it failed.
pub fn sweep_log(root: &Path) -> PathBuf {
    root.with_file_name("ledger-sweep.log")
}

/// Where sweeps and sends keep what they did that nobody running them sees
/// ([`Kept`]): a write's send ([`send_now`]) prints none of it.
pub fn sweep_record(root: &Path) -> PathBuf {
    root.with_file_name("ledger-sweep.json")
}

/// What one destination's passes did over one sweep.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Tally {
    pub git_dir: String,
    pub remote: String,
    pub forks: Vec<String>,
    pub commits: usize,
    pub pulled: usize,
    pub pushes: usize,
    /// Transition events this machine wrote that repeated one another
    /// machine had already committed, removed before the commit.
    pub discarded: usize,
    /// By the fork directory they are in, the entries other machines sent
    /// through this repository that this machine does not read, because it
    /// carries no such fork there; as the sweep's last pull found them, and
    /// absent when none succeeded or it found none.
    #[serde(skip_serializing_if = "skipped_nothing")]
    pub skipped: Option<BTreeMap<String, usize>>,
    /// How many of this machine's entries, in the forks this repository
    /// carries, no fetched ref holds when the sweep ends
    /// ([`ledger_git::unsent`]): what a failed sweep leaves on this machine
    /// alone. `0` for a repository carrying no fork. Absent when it could
    /// not be counted, which a problem says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsent: Option<usize>,
    /// By fork, the discards not yet in the [`sweep_record`].
    #[serde(skip)]
    unkept: BTreeMap<String, usize>,
    /// Whether `skipped` came from a pull since the last fold into the
    /// [`sweep_record`] ([`keep`]): a sweep's later pass that pulls nothing
    /// through this destination must not write the old counts over newer
    /// ones another command recorded meanwhile.
    #[serde(skip)]
    skipped_unkept: bool,
    /// Each peer entry the sweep's last pull did not write
    /// ([`ledger_git::Materialised::unwritten`]): one it could not read, or
    /// one whose contents disagree. A problem of the sweep, never a failure
    /// of the pass.
    #[serde(skip)]
    unwritten: Vec<String>,
    #[serde(skip)]
    failed: bool,
}

#[expect(
    clippy::ref_option,
    reason = "serde's skip_serializing_if hands the field over by reference"
)]
fn skipped_nothing(skipped: &Option<BTreeMap<String, usize>>) -> bool {
    skipped.as_ref().is_none_or(BTreeMap::is_empty)
}

impl Tally {
    fn of(destination: &Destination) -> Self {
        Self {
            git_dir: destination.repository.git_dir().display().to_string(),
            remote: REMOTE.to_owned(),
            forks: destination
                .repository
                .forks()
                .iter()
                .map(ToString::to_string)
                .collect(),
            commits: 0,
            pulled: 0,
            pushes: 0,
            discarded: 0,
            skipped: None,
            // A repository carrying no fork holds nothing of this machine's
            // to send; [`sweep`] counts every other one when it ends.
            unsent: destination.repository.forks().is_empty().then_some(0),
            unkept: BTreeMap::new(),
            skipped_unkept: false,
            unwritten: Vec::new(),
            failed: false,
        }
    }

    /// Whether another pass has anything to do: a destination that failed
    /// is not retried within one sweep, or one that keeps failing with
    /// entries waiting would hold the lock forever.
    const fn active(&self) -> bool {
        !self.failed && !self.forks.is_empty()
    }
}

/// What a sweep did.
#[derive(Debug)]
pub enum Swept {
    /// No destination, and no fork the registry shares: this machine's
    /// ledger is not shared.
    NotShared,
    /// This sweep held the lock: each destination's tally, every failure,
    /// what it passed over without failing ([`Destinations::ignored`]), and
    /// the command it waited for first, if it did.
    Ran {
        tallies: Vec<Tally>,
        problems: Vec<String>,
        notes: Vec<String>,
        waited: Option<Waited>,
    },
}

/// The command a sweep waited for before it ran, which held the ledger's
/// lock: another sweep, or a write sending what it wrote.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Waited {
    /// The pid the lock file named when the wait began; absent when it
    /// named none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// How long this sweep waited, in whole seconds.
    pub seconds: u64,
}

/// Sweep the ledger at `root` through every destination `registry` gives
/// it, waiting first for any other sweep or send holding the ledger's lock.
///
/// A registry that could not be read, or a destination that cannot be,
/// is a failed sweep: it is written to the [`sweep_log`] when no other
/// sweep or send holds the lock, and returned.
pub fn run(root: &Path, registry: Result<Registry, ConfigError>) -> Result<Swept, SweepError> {
    match registry
        .map_err(SweepError::from)
        .and_then(|registry| destinations(root, &registry))
    {
        Ok(found) => sweep(root, &found),
        Err(error) => {
            if let Some(_lock) = FileLock::try_acquire(root)? {
                record(root, &[error.to_string()])?;
            }
            Err(error)
        }
    }
}

/// How long a sweep stays off the ledger's lock between two passes before
/// it takes the lock again: twice the longest pause a ledger waiter takes
/// between its tries ([`LockWait::LEDGER`]'s ceiling), so every command
/// already waiting tries the lock while the sweep is off it, and one of them
/// can take it first; one the scheduler holds back past the second can miss
/// it, and waits on.
const PASS_YIELD: Duration = LockWait::LEDGER.ceiling.saturating_mul(2);

/// `problems`, then each peer entry the last pull through each of `tallies`
/// did not write ([`Tally::unwritten`]), each line once: the problems a
/// sweep reports and its log holds.
fn with_unwritten(problems: &[String], tallies: &[Tally]) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    problems
        .iter()
        .chain(tallies.iter().flat_map(|tally| tally.unwritten.iter()))
        .filter(|line| seen.insert(line.as_str()))
        .cloned()
        .collect()
}

/// Between two passes of a [`sweep`]: write `log`, where there is one, under
/// `lock`, let the lock go, stay off it for [`PASS_YIELD`] and take it
/// again. With the lock, whether the log may no longer be the sweep's:
/// another command wrote or removed it meanwhile, or the sweep's own write
/// failed, so it cannot tell what it left there. `Err` is the problem of a
/// wait for the lock again that ran out. The log is written under the lock
/// alone, so a later sweep's or send's is never overwritten by this one's;
/// one that cannot be written goes to `problems`, and the next pass still
/// runs.
fn yield_the_lock(
    root: &Path,
    lock: Option<FileLock>,
    log: Option<&[String]>,
    problems: &mut Vec<String>,
) -> Result<(FileLock, bool), String> {
    let wrote = log.map(|log| record(root, log).map_err(|error| problems.push(error.to_string())));
    drop(lock);
    std::thread::sleep(PASS_YIELD);
    let (again, _) = FileLock::acquire_ledger(root).map_err(|error| {
        format!("could not take the ledger's lock again for another pass: {error}")
    })?;
    // Only a log that is gone reads as no log; one that cannot be read is
    // not known to be the sweep's.
    let rewritten = match wrote {
        None => false,
        Some(Err(())) => true,
        Some(Ok(text)) => match std::fs::read_to_string(sweep_log(root)) {
            Ok(found) => Some(found) != text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => text.is_some(),
            Err(_) => true,
        },
    };
    Ok((again, rewritten))
}

/// Commit, pull and push each of `destinations`, single-flight.
///
/// The lock beside `root` is waited for as long as a ledger repository's
/// transport lock is, and one still held at that deadline is a failure.
/// Under it the sweep passes over every destination and looks again. Where
/// the look finds something new, an entry written during the pass, the
/// sweep writes its log, lets the lock go and stays off it for
/// [`PASS_YIELD`], so that a command already waiting for it (the claim
/// change of a `start` or a `finish`, a write's send) can take it first,
/// then takes it again and makes another pass. So an entry written during a
/// pass still goes, in the sweep's next pass or with the command that held
/// the lock between passes, and a sweep holds the lock for one pass at a
/// time, however long entries keep arriving. A wait for the lock again that
/// runs out ends the sweep: the caller's report says so, and the log holds
/// the problems of the passes before it, as the sweep wrote it when it let
/// the lock go. Where another command wrote or removed the log while the
/// sweep was off the lock, that command's record is newer than anything the
/// sweep knew, and may hold what the sweep cannot look at again (its
/// registry, a destination it never found): the sweep leaves the log as that
/// command left it, from then on, and its own problems go to the caller's
/// report alone.
///
/// Each [`Destinations::unreached`] fork, each [`Destinations::unclaimed`]
/// directory and each peer entry the last pull through a destination did not
/// write ([`ledger_git::Materialised::unwritten`]) is one of the sweep's
/// problems, so it is in the [`sweep_log`] until it is fixed. What each
/// pass discarded and left unread goes to the [`sweep_record`] before the
/// lock is let go after it. Only a sweep that found the lock free at once,
/// before its first yield, drops from that record a destination it did not
/// find ([`keep`]): once another command may have held the lock since the
/// sweep found its destinations, that command may have joined one more.
pub fn sweep(root: &Path, destinations: &Destinations) -> Result<Swept, SweepError> {
    let Destinations {
        found,
        unreached,
        unclaimed,
        ignored,
    } = destinations;
    if found.is_empty() && unreached.is_empty() && unclaimed.is_empty() {
        return Ok(Swept::NotShared);
    }
    let mut problems: Vec<String> = unreached
        .iter()
        .map(|(fork, unreached)| Destinations::unreached_problem(root, fork, unreached))
        .chain(unclaimed.iter().cloned())
        .collect();
    let mut tallies: Vec<Tally> = found.iter().map(Tally::of).collect();
    // Whether the log is still the sweep's to write: not once another
    // command wrote or removed it during a yield. Whether the record may
    // drop the destinations this sweep did not find: only while no other
    // command can have held the lock since it found them, so not once it
    // waited for the lock at first, nor after a yield.
    let mut logging = true;
    let started = std::time::Instant::now();
    let (held, holder) = FileLock::acquire_ledger(root)?;
    let mut prune = holder.is_none();
    let waited = holder.map(|holder: LockHolder| Waited {
        pid: holder.pid,
        seconds: started.elapsed().as_secs(),
    });
    let mut lock = Some(held);
    loop {
        for (destination, tally) in found.iter().zip(&mut tallies) {
            if tally.active() {
                let failures = pass(destination, tally);
                tally.failed = !failures.is_empty();
                problems.extend(failures);
            }
        }
        if let Err(error) = keep(root, found, &mut tallies, prune) {
            problems.push(error.to_string());
        }
        if !anything_new(found, &mut tallies, &mut problems) {
            break;
        }
        let log = logging.then(|| with_unwritten(&problems, &tallies));
        match yield_the_lock(root, lock.take(), log.as_deref(), &mut problems) {
            Ok((again, rewritten)) => {
                prune = false;
                logging &= !rewritten;
                lock = Some(again);
            }
            Err(problem) => {
                problems.push(problem);
                break;
            }
        }
    }
    if lock.is_some() && logging {
        record(root, &with_unwritten(&problems, &tallies))?;
    }
    drop(lock);
    let mut problems = with_unwritten(&problems, &tallies);
    for (destination, tally) in found.iter().zip(&mut tallies) {
        if destination.repository.forks().is_empty() {
            continue;
        }
        tally.unsent = match ledger_git::unsent(&destination.repository, REMOTE) {
            Ok(paths) => Some(paths.len()),
            Err(error) => {
                problems.push(format!(
                    "{}: could not count the entries not yet sent: {error}",
                    destination.describe()
                ));
                None
            }
        };
    }
    Ok(Swept::Ran {
        tallies,
        problems,
        notes: ignored.clone(),
        waited,
    })
}

/// One destination's pull, then commit and push, under its transport lock;
/// each failure as a line naming the destination.
///
/// The pull goes first, so a remote holding this machine's ref for a
/// checkout that never committed as it is seen, and the commit refused,
/// rather than a second history started and its push rejected. A failed
/// pull does not stop the commit and push: this machine's entries leave
/// whether or not a peer's ref can be read. Neither does a peer entry the
/// pull could not read, which is kept in the tally rather than failing the
/// pass: a destination that failed is not passed over again within the
/// sweep, so an entry this machine wrote meanwhile would wait for the next.
fn pass(destination: &Destination, tally: &mut Tally) -> Vec<String> {
    let failed = |error: SweepError| format!("{}: {error}", destination.describe());
    let _transport = match FileLock::acquire_transport(destination.transport_lock()) {
        Ok((lock, _)) => lock,
        Err(error) => return vec![failed(error.into())],
    };
    let (done, pulled) = pull_held(destination);
    if let Some(done) = done {
        tally.pulled += done.written;
        tally.unwritten = done
            .unwritten()
            .map(|(_, problem)| format!("{}: {problem}", destination.describe()))
            .collect();
        tally.skipped = Some(done.skipped);
        tally.skipped_unkept = true;
    }
    let mut failures: Vec<String> = pulled.into_iter().map(failed).collect();
    match send(destination, tally) {
        Ok(problems) => failures.extend(
            problems
                .into_iter()
                .map(|problem| format!("{}: {problem}", destination.describe())),
        ),
        Err(error) => failures.push(failed(error)),
    }
    failures
}

/// Fetch every peer's ref and write in what the root lacks; what that
/// wrote, when it could write, and each failure. The caller holds the
/// destination's transport lock.
///
/// A failed fetch still writes in what the copies it fetched carry. git
/// refuses only the ref that would move backward and takes every other
/// machine's, so one peer whose ref was rewritten keeps out that peer's new
/// entries alone, and says so, rather than every machine's, on every pull,
/// until someone repairs it. A fetch that reached nothing leaves the copies
/// as they were, which carry nothing the root lacks.
fn pull_held(destination: &Destination) -> (Option<ledger_git::Materialised>, Vec<SweepError>) {
    let repository = &destination.repository;
    let mut failures = Vec::new();
    let refs = match ledger_git::fetch(repository, REMOTE) {
        Ok(refs) => refs,
        Err(error) => {
            failures.push(error.into());
            match ledger_git::fetched(repository, REMOTE) {
                Ok(refs) => refs,
                Err(error) => {
                    failures.push(error.into());
                    return (None, failures);
                }
            }
        }
    };
    match ledger_git::materialise(repository, &refs) {
        Ok(done) => (Some(done), failures),
        Err(error) => {
            failures.push(error.into());
            (None, failures)
        }
    }
}

/// Commit what is new and push what the remote lacks; what kept the
/// repeated-transition check from reading something, each as a line.
///
/// What is committed is what [`filtered_pending`] leaves.
fn send(destination: &Destination, tally: &mut Tally) -> Result<Vec<String>, SweepError> {
    let repository = &destination.repository;
    let (pending, problems) = filtered_pending(destination, tally)?;
    if ledger_git::commit_pending(repository, &destination.machine, pending)?.is_some() {
        tally.commits += 1;
    }
    if ledger_git::push(repository, REMOTE, &destination.machine)? {
        tally.pushes += 1;
    }
    Ok(problems)
}

/// What a commit as this machine through `destination` would add, once the
/// entries no commit should carry are out of it; what kept the
/// repeated-transition check from reading something, each as a line. Every
/// commit of this machine's ref starts here: a sweep's ([`send`]) and a
/// claim's change ([`change_claim`]).
///
/// First, each transition event this machine wrote that repeats one a ref
/// already carries goes ([`crate::ledger::transitions::repeated_transitions`]),
/// counted in `tally`: two machines that both synced after one merge each
/// wrote `#N merged`, and the one that commits second commits none. Only an
/// entry no ref carries is removed, so what any machine committed stays.
///
/// That check reads every entry of each fork it carries, and what it cannot
/// read holds back nothing else. A fork whose directory cannot be listed is
/// left unchecked, and an entry that does not parse is left out of the
/// check; either is a problem, and the rest is committed. An entry of this
/// machine's own that does not parse is also left out of the commit: a peer
/// that took it would fail every read of that fork, and a committed entry is
/// never rewritten, while here it can still be fixed.
fn filtered_pending(
    destination: &Destination,
    tally: &mut Tally,
) -> Result<(ledger_git::Pending, Vec<String>), SweepError> {
    let repository = &destination.repository;
    let mut problems = Vec::new();
    let mut pending = ledger_git::pending(repository, &destination.machine)?;
    if pending.added().is_empty() {
        return Ok((pending, problems));
    }
    let uncommitted: BTreeSet<PathBuf> = pending
        .added()
        .iter()
        .map(|path| repository.work_tree().join(path))
        .collect();
    for fork in repository.forks() {
        let reads = match Ledger::at(repository.work_tree().join(fork.as_str())).entry_reads() {
            Ok(reads) => reads,
            Err(error) => {
                problems.push(format!("{fork}: repeated transitions not checked: {error}"));
                continue;
            }
        };
        let mut entries = Vec::with_capacity(reads.len());
        for (path, read) in reads {
            match read {
                Ok(entry) => entries.push((path, entry)),
                Err(error) if uncommitted.contains(&path) => {
                    if let Ok(relative) = path.strip_prefix(repository.work_tree()) {
                        pending.forget(relative);
                    }
                    problems.push(format!(
                        "{error}; not sent until it is fixed or removed, since every \
                         machine that took it would fail to read {fork}'s ledger"
                    ));
                }
                Err(error) => problems.push(format!(
                    "{error}; left out of the check for repeated transitions"
                )),
            }
        }
        for path in crate::ledger::transitions::repeated_transitions(&entries, &uncommitted) {
            if let Err(source) = std::fs::remove_file(path) {
                problems.push(format!(
                    "{}: a repeated transition, not discarded: {source}",
                    path.display()
                ));
                continue;
            }
            if let Ok(relative) = path.strip_prefix(repository.work_tree()) {
                pending.forget(relative);
            }
            tally.discarded += 1;
            *tally.unkept.entry(fork.to_string()).or_default() += 1;
        }
    }
    Ok((pending, problems))
}

/// Whether any destination still being swept has an entry no ref carries.
fn anything_new(
    destinations: &[Destination],
    tallies: &mut [Tally],
    problems: &mut Vec<String>,
) -> bool {
    let mut any = false;
    for (destination, tally) in destinations.iter().zip(tallies) {
        if !tally.active() {
            continue;
        }
        match ledger_git::has_new_entries(&destination.repository, &destination.machine) {
            Ok(new) => any |= new,
            Err(error) => {
                tally.failed = true;
                problems.push(format!("{}: {error}", destination.describe()));
            }
        }
    }
    any
}

/// Leave `problems` in the sweep log, or remove it when there are none; the
/// text it left, `None` for no log. Called with the lock held, so a later
/// sweep's record is never overwritten by an earlier one's.
fn record(root: &Path, problems: &[String]) -> Result<Option<String>, SweepError> {
    let log = sweep_log(root);
    if problems.is_empty() {
        return remove_if_present(log).map(|()| None);
    }
    let mut text = format!("{} the last ledger sweep failed:\n", jiff::Timestamp::now());
    for problem in problems {
        text.push_str(problem);
        text.push('\n');
    }
    std::fs::write(&log, &text).map_err(|source| SweepError::Write { path: log, source })?;
    Ok(Some(text))
}

/// Remove `path`; one already gone is fine.
fn remove_if_present(path: PathBuf) -> Result<(), SweepError> {
    match std::fs::remove_file(&path) {
        Err(source) if source.kind() != std::io::ErrorKind::NotFound => {
            Err(SweepError::Write { path, source })
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::environment_lock;

    fn git(git_dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn ledger_root() -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("ledger");
        std::fs::create_dir_all(&root).unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(&root)
            .status()
            .unwrap();
        assert!(status.success());
        (home, root)
    }

    /// The repository forks share their ledgers through in these tests.
    const LEDGER_URL: &str = "https://forge.invalid/acme/ledger";

    /// Write a registry beside `root` naming `forks`, each `(key, ledger)`:
    /// the fork `acme/<key>`, sharing its ledger with `ledger` when given.
    fn registry(root: &Path, forks: &[(&str, Option<&str>)]) {
        use std::fmt::Write as _;
        let mut text = String::new();
        for (key, ledger) in forks {
            let _ = writeln!(
                text,
                "[repos.{key}]\nupstream = \"https://forge.invalid/acme/{key}\"\n\
                 origin = \"https://forge.invalid/ours/{key}\"\n{}",
                ledger.map_or_else(String::new, |ledger| format!("ledger = \"{ledger}\"\n"))
            );
        }
        std::fs::write(root.with_file_name("repos.toml"), text).unwrap();
    }

    /// The registry beside `root`, as [`registry`] wrote it; empty when none
    /// was written.
    fn loaded(root: &Path) -> Registry {
        crate::config::load(&root.with_file_name("repos.toml")).unwrap()
    }

    /// Give `root`'s repository [`LEDGER_URL`] as its `origin`, which git
    /// reaches at `reached`.
    fn origin_at(root: &Path, reached: &str) {
        let git_dir = root.join(".git");
        git(&git_dir, &["remote", "add", "origin", LEDGER_URL]);
        git(
            &git_dir,
            &["config", &format!("url.{reached}.insteadOf"), LEDGER_URL],
        );
    }

    #[test]
    fn a_ledger_no_fork_shares_and_no_machine_names_is_not_shared() {
        let _lock = environment_lock();
        let home = tempfile::tempdir().unwrap();
        let missing = destinations(&home.path().join("ledger"), &Registry::default()).unwrap();
        assert!(missing.found.is_empty() && missing.unreached.is_empty());

        let (_home, root) = ledger_root();
        registry(&root, &[("a-repo", None)]);
        origin_at(&root, "/nonexistent/remote.git");
        let unshared = destinations(&root, &loaded(&root)).unwrap();
        assert!(unshared.found.is_empty() && unshared.unreached.is_empty());
    }

    #[test]
    fn forks_with_no_machine_name_are_refused_with_the_command_that_names_one() {
        let _lock = environment_lock();
        let (_home, root) = ledger_root();
        registry(&root, &[("a-repo", Some("acme/ledger"))]);
        origin_at(&root, "/nonexistent/remote.git");

        let error = destinations(&root, &loaded(&root)).unwrap_err().to_string();

        assert!(error.contains("acme/a-repo"), "was: {error}");
        assert!(
            error.contains(&format!(
                "git --git-dir={} config knives.machine <name>",
                root.join(".git").display()
            )),
            "was: {error}"
        );
    }

    #[test]
    fn a_machine_name_no_ref_can_spell_is_refused_with_the_command_that_names_one() {
        let _lock = environment_lock();
        // Given: a repository carrying a fork, naming this machine `dev/box`,
        // which would nest under another machine's ref, or a name of 244
        // bytes, whose ref would be 256, longer than the ledger's remote
        // holds.
        let long = "a".repeat(244);
        for (name, why) in [
            ("dev/box", "it must be one git ref name component"),
            (long.as_str(), "would be 256 bytes, more than the 255"),
        ] {
            let (_home, root) = ledger_root();
            registry(&root, &[("a-repo", Some("acme/ledger"))]);
            origin_at(&root, "/nonexistent/remote.git");
            git(&root.join(".git"), &["config", "knives.machine", name]);

            // When: where the ledger travels is read, as every sweep and pull
            // does before it fetches.
            let error = destinations(&root, &loaded(&root)).unwrap_err().to_string();

            // Then: it is refused there, naming the name, why, and the command
            // that sets another, rather than failing later mid-sweep.
            assert!(error.contains(&format!("{name:?}")), "was: {error}");
            assert!(error.contains(why), "was: {error}");
            assert!(
                error.contains(&format!(
                    "git --git-dir={} config knives.machine <name>",
                    root.join(".git").display()
                )),
                "was: {error}"
            );
        }
    }

    #[test]
    fn a_knives_key_nothing_reads_is_reported_and_passed_over() {
        let _lock = environment_lock();
        // A newer knives may read it, and machines sharing a ledger upgrade
        // at different times: refusing it would stop every pull and sweep.
        // `knives.fork` gets the same note as any other.
        for key in ["knives.forks", "knives.fork"] {
            let (_home, root) = ledger_root();
            git(&root.join(".git"), &["config", "knives.machine", "alpha"]);
            git(&root.join(".git"), &["config", key, "a-repo"]);

            let found = destinations(&root, &loaded(&root)).unwrap();

            assert!(
                matches!(
                    found.ignored.as_slice(),
                    [line] if line.contains(&format!("sets {key},"))
                        && line.contains(&format!("--unset-all {key}"))
                ),
                "{key}: {:?}",
                found.ignored
            );
        }
    }

    #[test]
    fn the_root_carries_each_fork_whose_registry_entry_names_its_origin() {
        let _lock = environment_lock();
        // Given: two forks sharing their ledger with the root's origin, one
        // spelling it in other letter case with `.git`, and one not shared.
        let (_home, root) = ledger_root();
        registry(
            &root,
            &[
                ("a-repo", Some("acme/ledger")),
                ("b-repo", Some("Acme/Ledger.git")),
                ("c-repo", None),
            ],
        );
        origin_at(&root, "/nonexistent/remote.git");
        git(&root.join(".git"), &["config", "knives.machine", "alpha"]);

        let found = destinations(&root, &loaded(&root)).unwrap();

        assert!(found.unreached.is_empty(), "{:?}", found.unreached);
        assert_eq!(found.found.len(), 1);
        let destination = found.found.first().unwrap();
        assert_eq!(destination.machine, "alpha");
        assert_eq!(
            destination.repository.forks(),
            &BTreeSet::from([
                UpstreamName::new("acme/a-repo"),
                UpstreamName::new("acme/b-repo")
            ])
        );
    }

    /// A git directory in [`ledger_repositories`] named `name`, over `root`,
    /// whose `origin` is `url`, committing as `machine`.
    fn second_repository(root: &Path, name: &str, url: &str, machine: &str) -> PathBuf {
        let git_dir = ledger_repositories(root).join(name);
        let status = std::process::Command::new("git")
            .args(["init", "--quiet", "--bare"])
            .arg(&git_dir)
            .status()
            .unwrap();
        assert!(status.success());
        git(&git_dir, &["config", "core.bare", "false"]);
        git(&git_dir, &["remote", "add", "origin", url]);
        git(&git_dir, &["config", "knives.machine", machine]);
        git_dir
    }

    #[test]
    fn each_ledger_repository_is_a_destination_carrying_the_forks_that_name_it() {
        let _lock = environment_lock();
        // Given: the root's own repository for acme/ledger, a second git
        // directory over the same root for a dot-named personal repository,
        // and a fork naming each.
        let (_home, root) = ledger_root();
        registry(
            &root,
            &[
                ("a-repo", Some("acme/ledger")),
                ("b-repo", Some("someone/.knives-ledger")),
                ("c-repo", None),
            ],
        );
        origin_at(&root, "/nonexistent/remote.git");
        git(&root.join(".git"), &["config", "knives.machine", "alpha"]);
        let personal = second_repository(
            &root,
            "personal.git",
            "https://forge.invalid/someone/.knives-ledger",
            "alpha-personal",
        );

        // When: the destinations are read.
        let found = destinations(&root, &loaded(&root)).unwrap();

        // Then: there are two, each carrying only the fork that names it,
        // both over the one root, and no fork is unreached.
        assert!(found.unreached.is_empty(), "{:?}", found.unreached);
        let carried: Vec<(PathBuf, String, Vec<String>)> = found
            .found
            .iter()
            .map(|destination| {
                assert_eq!(
                    destination.repository.work_tree(),
                    std::path::absolute(&root).unwrap()
                );
                (
                    destination.repository.git_dir().to_owned(),
                    destination.machine.clone(),
                    destination
                        .repository
                        .forks()
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            carried,
            [
                (
                    std::path::absolute(root.join(".git")).unwrap(),
                    "alpha".to_owned(),
                    vec!["acme/a-repo".to_owned()]
                ),
                (
                    std::path::absolute(&personal).unwrap(),
                    "alpha-personal".to_owned(),
                    vec!["acme/b-repo".to_owned()]
                ),
            ]
        );
    }

    #[test]
    fn two_git_directories_with_one_origin_are_refused() {
        let _lock = environment_lock();
        let (_home, root) = ledger_root();
        registry(&root, &[("a-repo", Some("acme/ledger"))]);
        origin_at(&root, "/nonexistent/remote.git");
        git(&root.join(".git"), &["config", "knives.machine", "alpha"]);
        second_repository(&root, "again.git", LEDGER_URL, "alpha");

        let error = destinations(&root, &loaded(&root)).unwrap_err().to_string();

        assert!(error.contains("again.git"), "was: {error}");
        assert!(error.contains("as its origin, as"), "was: {error}");
    }

    #[test]
    fn a_file_among_the_ledger_repositories_is_refused() {
        let _lock = environment_lock();
        let (_home, root) = ledger_root();
        registry(&root, &[("a-repo", None)]);
        std::fs::create_dir_all(ledger_repositories(&root)).unwrap();
        std::fs::write(ledger_repositories(&root).join("stray"), "").unwrap();

        let error = destinations(&root, &loaded(&root)).unwrap_err().to_string();

        assert!(error.contains("stray"), "was: {error}");
        assert!(error.contains("is not a git directory"), "was: {error}");
    }

    #[test]
    fn a_fork_whose_ledger_could_not_be_joined_is_unreached_and_a_pull_and_a_lookup_say_why() {
        let _lock = environment_lock();
        // Given: a fork sharing its ledger with a repository no git directory
        // here has as its origin, and where joining it would make one, a git
        // directory whose origin is another repository.
        let (_home, root) = ledger_root();
        registry(
            &root,
            &[("a-repo", Some("acme/elsewhere")), ("b-repo", None)],
        );
        origin_at(&root, "/nonexistent/remote.git");
        git(&root.join(".git"), &["config", "knives.machine", "alpha"]);
        let occupant = second_repository(
            &root,
            "acme--elsewhere.git",
            "https://forge.invalid/acme/other",
            "alpha-other",
        );
        let config_before = std::fs::read(occupant.join("config")).unwrap();
        let a_repo = UpstreamName::new("acme/a-repo");

        // When: where the ledger travels is read.
        let found = destinations(&root, &loaded(&root)).unwrap();

        // Then: no destination carries the fork, it is unreached with why its
        // ledger could not be joined, and the git directory there is as it was.
        assert!(
            found
                .found
                .iter()
                .all(|destination| destination.repository.forks().is_empty()),
            "{found:?}"
        );
        let unreached = found.unreached.get(&a_repo).unwrap();
        assert_eq!(unreached.ledger, "acme/elsewhere");
        let why = unreached.join_failed.as_deref().unwrap();
        assert!(
            why.starts_with(&format!(
                "{} is there already, and its origin is not acme/elsewhere",
                occupant.display()
            )),
            "{why}"
        );
        assert_eq!(
            std::fs::read(occupant.join("config")).unwrap(),
            config_before
        );

        // And: a pull about it says the join failed, and why.
        let problems = pull_at(&root, &loaded(&root), &[&a_repo]).problems_for(&a_repo);
        assert_eq!(problems.len(), 1, "{problems:?}");
        let problem = problems.first().unwrap();
        assert!(
            problem.contains("its ledger belongs to acme/elsewhere")
                && problem.contains(&format!("and joining it failed: {why}")),
            "{problem}"
        );

        // And: the lookup of its destination refuses with the same problem.
        let registry = loaded(&root);
        let ledger = ledger_of(&registry, &a_repo).unwrap();
        let refused = shared_fork(&root, &registry, &a_repo, ledger).unwrap_err();
        assert_eq!(refused.to_string(), *problem);
    }

    #[test]
    fn a_shared_forks_destination_is_the_git_directory_carrying_it_and_other_forks_have_none() {
        let _lock = environment_lock();
        // Given: one fork sharing its ledger through the root's repository,
        // and one sharing none.
        let (_home, root) = ledger_root();
        registry(&root, &[("a-repo", Some("acme/ledger")), ("c-repo", None)]);
        origin_at(&root, "/nonexistent/remote.git");
        git(&root.join(".git"), &["config", "knives.machine", "alpha"]);
        let registry = loaded(&root);

        // When / Then: the shared fork's destination is that repository, as
        // this machine.
        let a_repo = UpstreamName::new("acme/a-repo");
        let ledger = ledger_of(&registry, &a_repo).unwrap();
        let shared = shared_fork(&root, &registry, &a_repo, ledger).unwrap();
        assert_eq!(shared.ledger, "acme/ledger");
        assert_eq!(
            shared.destination.repository.git_dir(),
            std::path::absolute(root.join(".git")).unwrap()
        );
        assert_eq!(shared.destination.machine, "alpha");
        // And: a fork sharing no ledger, and one the registry does not name,
        // name no ledger, so no destination is looked up for them.
        for fork in ["acme/c-repo", "acme/unnamed"] {
            assert!(
                ledger_of(&registry, &UpstreamName::new(fork)).is_none(),
                "{fork}"
            );
        }
    }

    #[test]
    fn a_machine_name_with_no_fork_carries_nothing_and_a_pull_asks_no_remote() {
        let _lock = environment_lock();
        let (_home, root) = ledger_root();
        registry(&root, &[("a-repo", None)]);
        git(&root.join(".git"), &["config", "knives.machine", "alpha"]);
        // A remote that cannot answer: a pull that tried it would fail.
        origin_at(&root, "/nonexistent/remote.git");

        let a_repo = UpstreamName::new("acme/a-repo");
        let pulled = pull_at(&root, &loaded(&root), &[&a_repo]);

        assert_eq!(pulled.problems_for(&a_repo), Vec::<String>::new());
        assert_eq!(pulled.backlog().for_fork(&a_repo), Vec::<String>::new());
    }

    #[test]
    fn a_pull_that_fails_is_a_problem_for_the_forks_it_carries_only() {
        let _lock = environment_lock();
        let (_home, root) = ledger_root();
        registry(&root, &[("a-repo", Some("acme/ledger")), ("b-repo", None)]);
        git(&root.join(".git"), &["config", "knives.machine", "alpha"]);
        origin_at(&root, "/nonexistent/remote.git");

        let (a_repo, b_repo) = (
            UpstreamName::new("acme/a-repo"),
            UpstreamName::new("acme/b-repo"),
        );
        let pulled = pull_at(&root, &loaded(&root), &[&a_repo, &b_repo]);

        let problems = pulled.problems_for(&a_repo);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems
                .iter()
                .all(|problem| problem.contains("could not pull the ledger from origin")),
            "{problems:?}"
        );
        assert_eq!(pulled.problems_for(&b_repo), Vec::<String>::new());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_pull_within_a_deadline_ends_a_fetch_still_busy_at_it_which_a_pull_without_one_lets_finish()
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _lock = environment_lock();
        // Given: a fork sharing its ledger through the root's repository,
        // whose remote answers a fetch only after 10 s of starting a process
        // every tenth of a second, so the fetch is busy throughout.
        let (home, root) = ledger_root();
        registry(&root, &[("a-repo", Some("acme/ledger"))]);
        let remote = home.path().join("remote.git");
        let made = std::process::Command::new("git")
            .args(["init", "--quiet", "--bare"])
            .arg(&remote)
            .status()
            .unwrap();
        assert!(made.success());
        origin_at(&root, remote.to_str().unwrap());
        git(&root.join(".git"), &["config", "knives.machine", "alpha"]);
        let slow = home.path().join("slow-upload-pack");
        std::fs::write(
            &slow,
            "#!/bin/sh\ni=0\nwhile [ $i -lt 100 ]; do sleep 0.1; i=$((i + 1)); done\n\
             exec git upload-pack \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(
            &root.join(".git"),
            &["config", "remote.origin.uploadpack", slow.to_str().unwrap()],
        );
        let a_repo = UpstreamName::new("acme/a-repo");

        // When: it is pulled within 3 s, as `ledger migrate` pulls under the
        // locks other writers wait a minute for.
        let began = std::time::Instant::now();
        let within = pull_at_within(&root, &loaded(&root), &[&a_repo], Duration::from_secs(3));
        let took = began.elapsed();

        // Then: the fetch was ended at 3 s, busy as it was, and the pull
        // says so.
        let problems = within.problems_for(&a_repo);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("was ended after 3s, the longest it may run")),
            "{problems:?}"
        );
        assert!(took < Duration::from_secs(8), "{took:?}");

        // When / Then: pulled with no deadline, the same fetch is let finish.
        let pulled = pull_at(&root, &loaded(&root), &[&a_repo]);
        assert_eq!(pulled.problems_for(&a_repo), Vec::<String>::new());
    }
}
