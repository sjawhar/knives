//! An advisory lock on a file, held for the duration of a read-modify-write.
//!
//! Without it a JSON sidecar is last-writer-wins: two writers that interleave
//! read, decide and write both see the old state, both report success, and the
//! second erases the first. The claim store, each fork's records in it, and
//! the two sidecars (sightings, the hook's session state) all take one. So do
//! the ledger's own lock and each ledger repository's transport lock, which
//! every command that carries the ledger to or from its remote takes
//! ([`FileLock::acquire_ledger`], [`FileLock::acquire_transport`]). A hold
//! of the ledger's own lock also bounds the time the fetches and pushes this
//! process runs while it lasts, and its waits for transport locks, take
//! together ([`LEDGER_HOLD`], [`drawing`]).
// allow: SIZE_OK: 2040 lines - the lock, its waits, its holders' signs of work and the messages, and the bound a hold of the ledger's lock keeps on this process's transports, with their tests.

use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The environment variable that replaces [`LockWait::LEDGER`]'s deadline,
/// in whole seconds ([`LockWait::ledger`]).
pub const LEDGER_LOCK_WAIT: &str = "KNIVES_LEDGER_LOCK_WAIT";

/// How long a writer waits for the lock and how it spaces its attempts.
///
/// Pauses grow so a long hold is not polled hundreds of times, and jitter
/// keeps waiters out of lockstep.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LockWait {
    /// How long it waits; where [`Self::working`] is set, only for a holder
    /// that writes no sign of work, such as an older knives.
    pub deadline: Duration,
    pub floor: Duration,
    pub ceiling: Duration,
    /// Where set, the longest pause starts at `ceiling` and shrinks to
    /// `floor` over this much of the wait, in place of growing: a waiter
    /// that has waited longer tries more often, so when the holder lets go
    /// it tends to take the lock before a waiter that came after it.
    pub seniority: Option<Duration>,
    /// Where set, it waits for a holder that writes signs of work into its
    /// lock file for as long as the signs keep coming ([`Working`]).
    pub working: Option<Working>,
    /// Whether a holder of a lock waited for so writes a sign of work into
    /// its lock file every [`BEAT`] while it holds it, for its waiters.
    pub beats: bool,
}

/// How long a waiter waits for a holder that writes signs of work
/// ([`LockWait::working`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Working {
    /// It gives up once the holder has written no sign for this long: one
    /// that a signal stopped, or that the machine no longer runs.
    pub quiet: Duration,
    /// It gives up after this long, however its holder works.
    pub most: Duration,
}

impl LockWait {
    /// One minute, for a fork's lock, a branch's and the state file's:
    /// `start` holds its branch's lock for the whole fetch and workspace
    /// creation, so a waiter on the same branch must outlast several holds;
    /// the state file's lock is held only for one read and write of the file.
    pub(crate) const CLAIM: Self = Self {
        deadline: Duration::from_secs(60),
        floor: Duration::from_millis(20),
        ceiling: Duration::from_secs(2),
        seniority: None,
        working: None,
        beats: false,
    };

    /// One second, for the best-effort sidecar locks (`seen`, the hook's
    /// session state): a stale one must never stall a command or a hook event.
    pub(crate) const BRIEF: Self = Self {
        deadline: Duration::from_secs(1),
        floor: Duration::from_millis(20),
        ceiling: Duration::from_millis(200),
        seniority: None,
        working: None,
        beats: false,
    };

    /// As long as the holder shows work, for the ledger's own lock
    /// (`ledger.lock`), each ledger repository's transport lock and a
    /// branch's lock in `start` and `finish`: the claim change of `start`
    /// and `finish`, the send at the end of every write, a sweep and each of
    /// its passes, and the pull before a decision all take them, and each
    /// holds them across a fetch or a push and the local work around it.
    ///
    /// A waiter gives up once its holder has written no sign of work for a
    /// minute, six of its beats ([`BEAT`]), or after 45 minutes however it
    /// works; it waits fifteen minutes for a holder that writes no signs,
    /// such as an older knives. On a machine many agents share, one sweep
    /// held `ledger.lock` for more than 305 s and each claim change for 28 s
    /// to 56 s, with the lock held in 898 of 900 one-second samples
    /// (sami-devbox, 2026-12-18, INFRA-9271), so a waiter must outlast a
    /// sweep and several claim changes ahead of it, where a one-minute wait
    /// failed `finish` again and again. And no fixed wait suits a holder's
    /// local work: on an agent pod at load 15 to 24 a sweep's local work
    /// under `ledger.lock` before its push took 10m38s (2026-12-21), most of
    /// a fifteen-minute wait, while a holder that a signal stopped would
    /// keep its waiters the whole wait. The fetches, pushes and
    /// transport-lock waits of one hold of `ledger.lock` take [`LEDGER_HOLD`]
    /// at most, and a transport lock held without it is held across one
    /// fetch, whose own limits end it. Many commands wait at once on such a
    /// machine, so a waiter's pauses shrink as its wait grows
    /// ([`Self::seniority`]): one that has waited five minutes tries every
    /// 20 ms, one that just began every half second at most, so the older one
    /// tends to take the lock first when its holder lets go. That biases the
    /// race; it queues no one: a newer command can still win on its first,
    /// immediate try.
    pub(crate) const LEDGER: Self = Self {
        deadline: Duration::from_mins(15),
        floor: Duration::from_millis(20),
        ceiling: Duration::from_millis(500),
        seniority: Some(Duration::from_mins(5)),
        working: Some(Working {
            quiet: Duration::from_mins(1),
            most: Duration::from_mins(45),
        }),
        beats: true,
    };

    /// [`Self::LEDGER`], or, where [`LEDGER_LOCK_WAIT`] names whole seconds,
    /// a fixed wait of that long however its holder works; its holders
    /// still write signs of work for the waiters that wait while they work.
    pub(crate) fn ledger() -> Self {
        std::env::var(LEDGER_LOCK_WAIT)
            .ok()
            .and_then(|seconds| seconds.trim().parse().ok())
            .map_or(Self::LEDGER, |seconds| Self {
                deadline: Duration::from_secs(seconds),
                working: None,
                ..Self::LEDGER
            })
    }

    /// This wait, giving up by `cap` at the latest however its holder works.
    pub(crate) fn capped(self, cap: Duration) -> Self {
        Self {
            deadline: self.deadline.min(cap),
            working: self.working.map(|working| Working {
                most: working.most.min(cap),
                ..working
            }),
            ..self
        }
    }

    /// The longest it may wait: [`Working::most`] where it waits while its
    /// holder works, else its deadline.
    fn longest(self) -> Duration {
        self.working.map_or(self.deadline, |working| working.most)
    }
}

/// How often a holder of a lock that beats ([`LockWait::beats`]) writes a
/// sign of work into its lock file: six times in a waiter's quiet minute
/// ([`Working::quiet`]), so a holder that a loaded machine runs late still
/// shows work in time.
const BEAT: Duration = Duration::from_secs(10);

/// A holder's sign of work as a waiter reads it: the holder's pid, and how
/// many signs it has written. One that changes between two looks shows work,
/// a new holder included.
type Sign = (Option<u32>, u64);

/// Why a wait gave up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GaveUp {
    /// It had waited its whole deadline.
    Waited,
    /// Its holder had written no sign of work for `quiet`.
    Quiet { quiet: Duration },
    /// It had waited `most`, the longest it waits however its holder works.
    Most { most: Duration },
    /// It had waited all that this command's hold of the ledger's lock had
    /// left of the time it may spend fetching, pushing and waiting for
    /// transport locks ([`LEDGER_HOLD`], [`FileLock::acquire_transport`]).
    Hold,
}

/// What a waiter has seen of its holder's signs of work so far, to decide
/// when it gives up ([`Self::verdict`]).
#[derive(Debug)]
struct Watching {
    /// When the wait began.
    began: Instant,
    /// The last sign it read, and when it first read it.
    last: Option<(Sign, Instant)>,
    /// Since when its looks have found no sign, where its last look found
    /// none.
    unsigned: Option<Instant>,
}

impl Watching {
    const fn new(began: Instant) -> Self {
        Self {
            began,
            last: None,
            unsigned: None,
        }
    }

    /// Whether a wait as `wait` says gives up at `now`, its holder's lock
    /// file showing `sign`: a wait that waits while its holder works gives
    /// up once the sign has stood still for its quiet time, or at its most;
    /// any other wait at its deadline. Where it waits while its holder works,
    /// a look that finds no sign counts only once no sign has shown for its
    /// quiet time, and then as for a holder that writes none, which it waits
    /// for its deadline: the lock file is empty for a moment as one holder
    /// hands the lock to the next, and a waiter that had waited longer than
    /// that deadline through holders at work gave up on that moment.
    fn verdict(&mut self, wait: LockWait, now: Instant, sign: Option<Sign>) -> Option<GaveUp> {
        let waited = now.saturating_duration_since(self.began);
        let Some(working) = wait.working else {
            return (waited >= wait.deadline).then_some(GaveUp::Waited);
        };
        let most = (waited >= working.most).then_some(GaveUp::Most { most: working.most });
        let Some(sign) = sign else {
            let unsigned = *self.unsigned.get_or_insert(now);
            if now.saturating_duration_since(unsigned) < working.quiet {
                return most;
            }
            return (waited >= wait.deadline).then_some(GaveUp::Waited).or(most);
        };
        self.unsigned = None;
        let since = match self.last {
            Some((last, since)) if last == sign => since,
            _ => {
                self.last = Some((sign, now));
                now
            }
        };
        if now.saturating_duration_since(since) >= working.quiet {
            Some(GaveUp::Quiet {
                quiet: working.quiet,
            })
        } else {
            most
        }
    }
}

/// How long the fetches, pushes and transport-lock waits of one hold of the
/// ledger's own lock (`ledger.lock`) may take together: twelve minutes. Each
/// ledger fetch or push this process runs while it holds the lock, and each
/// wait for a transport lock, may use only what the ones before it left
/// ([`drawing`]): it is ended, or gives up, once it has, and none starts once
/// nothing is left. The hold's local work between them draws nothing.
///
/// A sweep or a write's send passes over every destination with a fetch and
/// a push for each, each under that destination's transport lock, and a
/// claim change pushes and may then ask the remote; each may run as long as
/// a ledger transport's own limits allow (seven minutes,
/// `ledger_git::run::TRANSPORT`), and each wait for a transport lock may
/// last as long as the fetch another command's pull holds it across. So
/// where two of them stay busy without end, one hold would keep showing
/// work, and its waiters waiting ([`LockWait::LEDGER`]), for as long as
/// they kept busy. Only their time counts, not the hold's: on an agent pod
/// at load 15 to 24 a sweep's local work under the lock, reading each
/// peer's tree before its push, took 10m38s (2026-12-21), and counted
/// against the twelve minutes it left a push still at work 77 s, which then
/// ended it.
pub(crate) const LEDGER_HOLD: Duration = Duration::from_mins(12);

/// What the locks this process holds ask of each ledger fetch or push, or
/// wait for a transport lock, it starts now ([`transport_bound`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TransportBound {
    /// How much of its [`LEDGER_HOLD`] the hold of `ledger.lock` has left:
    /// the longest the next fetch, push or transport-lock wait may take, and
    /// none starts where it is zero; `None` where this process holds no such
    /// lock.
    pub(crate) left: Option<Duration>,
    /// The longest each may run: as long as the waiters of a lock its caller
    /// holds wait for it ([`Bounding::each`]); `None`, as long as its own
    /// limits allow.
    pub(crate) each: Option<Duration>,
}

/// What one live [`Bounding`] asks.
#[derive(Debug, Clone, Copy)]
struct Kept {
    /// The [`Bounding`] that keeps it.
    id: u64,
    /// When it was kept: a fetch or push begun before draws nothing from it
    /// for the time before.
    since: Instant,
    /// [`TransportBound::left`], where this is a hold of `ledger.lock`.
    left: Option<Duration>,
    /// [`TransportBound::each`].
    each: Option<Duration>,
}

/// What each live [`Bounding`] of this process asks. A command holds one
/// `ledger.lock` at a time; a test process may hold several, of several
/// ledger roots, at once, so each one's stays until that one goes.
static BOUNDS: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

/// The id of the next [`Bounding`].
static NEXT_BOUNDING: AtomicU64 = AtomicU64::new(0);

/// [`BOUNDS`], also where a thread panicked holding it: each change to it is
/// one push, one removal or one subtraction, never half made.
fn bounds() -> MutexGuard<'static, Vec<Kept>> {
    BOUNDS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What every lock this process holds now asks of a ledger fetch or push:
/// the least time left and the shortest run any of them asks.
pub(crate) fn transport_bound() -> TransportBound {
    bounds()
        .iter()
        .fold(TransportBound::default(), |bound, kept| TransportBound {
            left: sooner(bound.left, kept.left),
            each: sooner(bound.each, kept.each),
        })
}

/// Run `work`, a ledger fetch or push or a wait for a transport lock, within
/// what the locks this process holds ask of it now ([`transport_bound`]),
/// and draw the time it took from each hold of `ledger.lock` this process
/// still has ([`LEDGER_HOLD`]), so the next gets only what it left. While it
/// runs, the signs of work this process writes into the locks it holds say
/// it is `doing` it ([`DOING`]).
pub(crate) fn drawing<T>(doing: &'static str, work: impl FnOnce(TransportBound) -> T) -> T {
    let began = Instant::now();
    let before = DOING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replace((doing, began));
    let done = work(transport_bound());
    let ended = Instant::now();
    *DOING.lock().unwrap_or_else(PoisonError::into_inner) = before;
    for kept in bounds().iter_mut() {
        if let Some(left) = &mut kept.left {
            *left = left.saturating_sub(ended.saturating_duration_since(began.max(kept.since)));
        }
    }
    done
}

/// The smaller of two bounds, where `None` bounds nothing.
fn sooner<T: Ord>(one: Option<T>, other: Option<T>) -> Option<T> {
    match (one, other) {
        (Some(one), Some(other)) => Some(one.min(other)),
        (one, other) => one.or(other),
    }
}

/// What this process asks of its fetches and pushes while the value lives
/// ([`transport_bound`]).
#[derive(Debug)]
pub(crate) struct Bounding(u64);

impl Bounding {
    fn keep(left: Option<Duration>, each: Option<Duration>) -> Self {
        let id = NEXT_BOUNDING.fetch_add(1, Ordering::Relaxed);
        bounds().push(Kept {
            id,
            since: Instant::now(),
            left,
            each,
        });
        Self(id)
    }

    /// Each ledger fetch or push this process runs while the value lives runs
    /// `each` at most: for a caller that holds locks whose waiters wait that
    /// long ([`crate::ledger_sweep::pull_at_within`]).
    pub(crate) fn each(each: Duration) -> Self {
        Self::keep(None, Some(each))
    }

    /// What a hold of `ledger.lock` with `left` of its [`LEDGER_HOLD`] left
    /// keeps ([`FileLock::acquire_ledger`]), for a test that cannot wait out
    /// twelve minutes. It bounds every fetch, push and transport-lock wait
    /// of the process, so only a test run on its own keeps one
    /// ([`crate::config::test_support::own_process`]).
    #[cfg(test)]
    pub(crate) fn hold_with(left: Duration) -> Self {
        Self::keep(Some(left), None)
    }
}

impl Drop for Bounding {
    fn drop(&mut self) {
        let mut bounds = bounds();
        if let Some(index) = bounds.iter().position(|kept| kept.id == self.0) {
            bounds.swap_remove(index);
        }
    }
}

/// How many words of a command, after `knives`, a lock file names
/// ([`command_words`]): `knives release cut <name>` is the longest that
/// tells two writers apart.
const COMMAND_WORDS: usize = 4;

/// The most characters of a command a lock file names, or a message shows.
const COMMAND_CHARS: usize = 200;

/// The longest a command waits, once its wait for a lock ends, for the
/// thread that writes its waiting line ([`FileLock::acquire_announced`]):
/// long enough for any stderr that is read, short enough that one nobody
/// reads costs a moment.
const LINE_WAIT: Duration = Duration::from_millis(250);

/// The lock file a wait found held: the holder's pid and command when the
/// file names them, and the file's age either way.
#[derive(Debug, Clone)]
pub struct LockHolder {
    /// `None` for a lock file without a pid: one whose holder had not written
    /// its pid yet, or one written by something other than this lock.
    pub pid: Option<u32>,
    /// What the holder runs, as it wrote it after its pid: `knives` and the
    /// words of its command up to its first option (`knives finish feat/x`),
    /// one line. `None` where the file names no pid, or a pid alone, as a
    /// knives before INFRA-9271 writes it.
    pub command: Option<String>,
    pub held_for: Duration,
    /// Its last sign of work, where it writes them ([`LockWait::beats`]);
    /// `None` for a holder that writes none, such as an older knives.
    pub beat: Option<Beat>,
}

/// A holder's last sign of work, as its lock file gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Beat {
    /// How many signs it has written since it took the lock.
    pub count: u64,
    /// What it was doing then, one line: `fetching the ledger for 75s`,
    /// `working locally`.
    pub doing: String,
    /// How long ago it wrote it.
    pub ago: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// The lock file at `path`, or the directory made for it, could not be
    /// created, opened, locked or read. The reason rides in the message
    /// rather than in the error chain, as
    /// [`LedgerError::Read`](crate::ledger::LedgerError::Read)'s does and for
    /// the same reason: `main` prints an error with its chain (`{error:#}`)
    /// and several readers print a lock error's text alone, so a `source`
    /// field would read twice in the one and be missing from the other.
    #[error("{path}: {reason}")]
    Io {
        path: PathBuf,
        reason: std::io::Error,
    },
    /// Another command still held the lock when a wait of `waited` gave up,
    /// as `why` says; `holder` is whom the lock file named then.
    #[error("{}", held_message(path, holder, *waited, *why))]
    Held {
        path: PathBuf,
        holder: Box<LockHolder>,
        waited: Duration,
        why: GaveUp,
    },
}

fn held_message(path: &Path, holder: &LockHolder, waited: Duration, why: GaveUp) -> String {
    let last = || {
        holder.beat.as_ref().map_or_else(String::new, |beat| {
            format!(" (its last, {}s ago: {})", beat.ago.as_secs(), beat.doing)
        })
    };
    let gave_up = match why {
        GaveUp::Waited => format!("waited {} for it", span(waited)),
        GaveUp::Quiet { quiet } => format!(
            "it wrote no sign of work for {}{}; waited {} for it",
            span(quiet),
            last(),
            span(waited)
        ),
        GaveUp::Most { most } => format!(
            "waited {} for it, the longest this command waits for it however its holder works{}",
            span(most),
            last()
        ),
        GaveUp::Hold => format!(
            "waited {} for it, all that this command's hold of the ledger's lock had left of \
             the {} minutes it may spend fetching, pushing and waiting for transport locks",
            span(waited),
            LEDGER_HOLD.as_secs() / 60
        ),
    };
    format!(
        "another knives command ({}) is holding {}; {gave_up}; try again in a moment",
        holder_text(holder),
        shown(path),
    )
}

/// `path` as a message shows it: each control character in it (a newline,
/// an escape) U+FFFD, so the message stays one line a terminal shows as it
/// is, whatever the config home's name holds.
fn shown(path: &Path) -> String {
    path.display()
        .to_string()
        .chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect()
}

/// Who holds a lock, as a message names it: `pid 4242, `knives finish
/// feat/x`, holding for 73s`, or `holder unknown, lock written 73s ago`
/// where the lock file names no pid.
fn holder_text(holder: &LockHolder) -> String {
    let secs = holder.held_for.as_secs();
    match (holder.pid, &holder.command) {
        (None, _) => format!("holder unknown, lock written {secs}s ago"),
        (Some(pid), None) => format!("pid {pid}, holding for {secs}s"),
        (Some(pid), Some(command)) => format!("pid {pid}, `{command}`, holding for {secs}s"),
    }
}

/// A wait in whole minutes where it is one, else in seconds: `15m`, `61s`.
fn span(wait: Duration) -> String {
    let secs = wait.as_secs();
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// What a command prints when its first try of a lock it waits for as the
/// ledger's finds it held: who holds it, and how long this command waits
/// for it: while it shows work, up to the most, where the holder writes
/// signs of work and this wait reads them, else the deadline
/// ([`FileLock::acquire_ledger`], [`FileLock::acquire_transport`]).
fn waiting_line(path: &Path, holder: &LockHolder, wait: LockWait) -> String {
    let how_long = match (wait.working, &holder.beat) {
        (Some(working), Some(_)) => format!(
            "waiting for it while it shows work, up to {}",
            span(working.most)
        ),
        _ => format!("waiting up to {} for it", span(wait.deadline)),
    };
    format!(
        "knives: another knives command ({}) is holding {}; {how_long}",
        holder_text(holder),
        shown(path),
    )
}

/// Uniform in `[floor, cap]`: `random` is scaled onto the span rather than
/// reduced modulo it, so `0` is the floor and `u64::MAX` the cap. The cap is
/// `min(ceiling, floor * 2^attempt)`; with a [`LockWait::seniority`], it is
/// `ceiling` when the wait began and falls in a straight line to `floor` once
/// it has `waited` that long.
fn pause(attempt: u32, wait: LockWait, random: u64, waited: Duration) -> Duration {
    let cap = match wait.seniority {
        None => wait
            .floor
            .saturating_mul(1 << attempt.min(16))
            .min(wait.ceiling),
        Some(seniority) if seniority.is_zero() => wait.floor,
        Some(seniority) => {
            let spread = wait.ceiling.saturating_sub(wait.floor).as_nanos();
            let left = seniority.saturating_sub(waited).as_nanos();
            let share = spread * left / seniority.as_nanos();
            wait.floor + Duration::from_nanos(u64::try_from(share).unwrap_or(u64::MAX))
        }
    };
    let span = u64::try_from(cap.saturating_sub(wait.floor).as_nanos()).unwrap_or(u64::MAX);
    let scaled = (u128::from(random) * (u128::from(span) + 1)) >> 64;
    let jitter = u64::try_from(scaled).unwrap_or(span);
    wait.floor + Duration::from_nanos(jitter)
}

/// Jitter source. The standard library's per-process randomised hasher is
/// enough to break lockstep between waiters, and costs no dependency.
pub(crate) fn random_u64() -> u64 {
    use std::hash::{BuildHasher as _, Hasher as _};
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

/// The most bytes of a lock file a waiter reads to name its holder: a pid,
/// a command of [`COMMAND_CHARS`] characters and a sign of work fit,
/// whatever their bytes.
const HOLDER_BYTES: usize = 2048;

/// Whom the lock file names, read through `file`, the waiter's own open
/// handle on it, so a path that changed since it opened the file (an older
/// knives unlinks its lock file) cannot fail the wait. Its first line is the
/// holder's pid, then what it runs ([`THIS_COMMAND`]); its second, where the
/// holder writes signs of work, its last ([`write_record`]). A file without
/// a pid has an unknown holder but still an age, from its mtime. The file is
/// read as text whatever its bytes, at most [`HOLDER_BYTES`] of them, and
/// its command and what the holder was doing each as one short line, since
/// another program may have written them. What cannot be read names nobody,
/// and an age that cannot be read is zero: naming the holder is for the
/// reader, and never ends a wait.
fn read_holder(file: &File) -> LockHolder {
    use std::os::unix::fs::FileExt as _;
    let mut bytes = [0_u8; HOLDER_BYTES];
    let read = file.read_at(&mut bytes, 0).unwrap_or(0);
    let text = String::from_utf8_lossy(bytes.get(..read).unwrap_or_default());
    let line = text.lines().next().unwrap_or_default().trim();
    let (first, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let pid: Option<u32> = first.parse().ok();
    let command = pid
        .map(|_| one_line(rest.trim()))
        .filter(|command| !command.is_empty());
    let written = file
        .metadata()
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .unwrap_or_default();
    let beat = pid.and_then(|_| beat_line(&text)).and_then(parse_beat);
    let held_for = beat.map_or(written, |(_, taken, _)| {
        UNIX_EPOCH
            .checked_add(Duration::from_secs(taken))
            .and_then(|taken| taken.elapsed().ok())
            .unwrap_or_default()
    });
    LockHolder {
        pid,
        command,
        held_for,
        beat: beat.map(|(count, _, doing)| Beat {
            count,
            doing: one_line(doing),
            ago: written,
        }),
    }
}

/// The holder's sign of work, read through `file` as [`read_holder`] reads
/// the holder, with no allocation, as a waiter reads it at each try; `None`
/// where the file holds none: a holder that writes none, a file that is not
/// text, or a read that met the holder mid-write ([`beat_line`]).
fn read_sign(file: &File) -> Option<Sign> {
    use std::os::unix::fs::FileExt as _;
    let mut bytes = [0_u8; HOLDER_BYTES];
    let read = file.read_at(&mut bytes, 0).ok()?;
    let text = std::str::from_utf8(bytes.get(..read)?).ok()?;
    let pid = text.lines().next()?.split_whitespace().next()?.parse().ok();
    let (count, _, _) = parse_beat(beat_line(text)?)?;
    Some((pid, count))
}

/// The second line of a lock file's text, the holder's sign of work, where
/// it is whole: ended by its newline. A read can meet the holder rewriting
/// its record ([`write_record`]): one that read a longer record before the
/// file had grown to it got that record cut at the old length, its line of
/// a sign short of its newline (a waiter read `fetching the led` on a
/// loaded agent pod, 2026-12-21), and names no sign. A look that finds no
/// sign ends no wait by itself ([`Watching::verdict`]).
fn beat_line(text: &str) -> Option<&str> {
    text.split_inclusive('\n').nth(1)?.strip_suffix('\n')
}

/// A lock file's line of a sign of work, `beat <count> <taken> <doing>`
/// ([`write_record`]): how many the holder has written, when it took the
/// lock in seconds since the epoch, and what it was doing.
fn parse_beat(line: &str) -> Option<(u64, u64, &str)> {
    let mut words = line.strip_prefix("beat ")?.splitn(3, ' ');
    let count = words.next()?.parse().ok()?;
    let taken = words.next()?.parse().ok()?;
    Some((count, taken, words.next().unwrap_or_default().trim()))
}

/// What this process is doing under the locks it holds, where it is more
/// than its own local work, and since when ([`drawing`]): what a holder's
/// signs of work say it does.
static DOING: Mutex<Option<(&'static str, Instant)>> = Mutex::new(None);

/// Write this process's record into the lock file `file` holds, through
/// `line`, which it reuses: its pid and what it runs, then, for a holder
/// that writes signs of work, its `count`th, when it took the lock
/// (`taken`, seconds since the epoch) and what it is doing ([`DOING`]):
/// `beat 3 1766280000 fetching the ledger for 12s`. It writes from the
/// start, then cuts the file to the record's length. A read meanwhile can
/// get the end of a longer old record after this one, which no reader reads,
/// or this one cut at the old length, whose line of a sign then names none
/// ([`beat_line`]).
fn write_record(file: &File, line: &mut String, beat: Option<(u64, u64)>) -> std::io::Result<()> {
    use std::fmt::Write as _;
    use std::os::unix::fs::FileExt as _;
    line.clear();
    let _ = writeln!(line, "{} {}", std::process::id(), *THIS_COMMAND);
    if let Some((count, taken)) = beat {
        let doing = *DOING.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = match doing {
            Some((what, since)) => writeln!(
                line,
                "beat {count} {taken} {what} for {}s",
                since.elapsed().as_secs()
            ),
            None => writeln!(line, "beat {count} {taken} working locally"),
        };
    }
    file.write_all_at(line.as_bytes(), 0)?;
    file.set_len(u64::try_from(line.len()).unwrap_or(u64::MAX))
}

/// What this process writes after its pid in a lock file it takes: the
/// [`command_words`] of its arguments.
static THIS_COMMAND: LazyLock<String> =
    LazyLock::new(|| command_words(std::env::args_os().skip(1)));

/// `knives` and the words of the command `args` run up to its first option,
/// past the options before it (`--text finish feat/x --why …` is `knives
/// finish feat/x`), at most [`COMMAND_WORDS`] of them: enough for a waiter to
/// name what it waits for, and none of an option's value, such as a `--why`
/// or `-m` text.
fn command_words(args: impl IntoIterator<Item = OsString>) -> String {
    let mut line = String::from("knives");
    for word in args
        .into_iter()
        .skip_while(|arg| arg.to_string_lossy().starts_with('-'))
        .take_while(|arg| !arg.to_string_lossy().starts_with('-'))
        .take(COMMAND_WORDS)
    {
        line.push(' ');
        line.push_str(&word.to_string_lossy());
    }
    one_line(&line)
}

/// `text` as one line of at most [`COMMAND_CHARS`] characters, each control
/// character (a newline, an escape) U+FFFD, so it can go to a terminal as it
/// is.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .take(COMMAND_CHARS)
        .collect()
}

/// The operating system's advisory lock on `<stem>.lock` beside the file it
/// guards ([`File::try_lock`]), held by the open file handle: the kernel
/// releases it when the holder exits, however it exits — a SIGKILL from a
/// harness that timed a command out, a Ctrl-C, a panic — so a stale lock
/// cannot outlive a crashed writer and nobody has to remove a file. The file
/// itself is never unlinked: it is the shared inode every waiter locks, and
/// deleting it by path after an unlock would put two waiters on two different
/// inodes, each holding "the" lock. After acquiring, the holder writes its pid
/// and what it runs into the file, so a waiter can name who it waits on; the
/// file's mtime gives the age. A holder of a lock its waiters wait for while
/// it works ([`LockWait::beats`]) also writes a sign of work into it every
/// [`BEAT`], from a thread of its own, for as long as it holds it. Before it
/// lets go, the holder empties the file, so a waiter that reads it between
/// this holder and the next names nobody, rather than a holder that has
/// gone.
///
/// A knives that takes this path by exclusive create and unlinks it on drop
/// reads the persistent file as always held, and holds no OS lock while it
/// runs, so this lock acquires beside it and its unlink leaves the two
/// binaries on two inodes; the two must not run concurrently on one machine,
/// hooks included.
#[derive(Debug)]
pub(crate) struct FileLock {
    /// Where this is a hold of `ledger.lock`, the bound it keeps on the time
    /// this process's fetches, pushes and transport-lock waits take
    /// ([`LEDGER_HOLD`]), let go before the lock is.
    hold: Option<Bounding>,
    /// The thread that writes this holder's signs of work, where it writes
    /// them, stopped before the lock is let go.
    beating: Option<Beating>,
    /// Dropping the handle releases the lock.
    file: File,
}

/// The thread that writes a holder's signs of work into its lock file every
/// [`BEAT`] ([`write_record`]), through a handle of its own on the same open
/// file, until `stop` hangs up.
#[derive(Debug)]
struct Beating {
    stop: std::sync::mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl Beating {
    /// Start writing signs of work into the lock file `file` holds, taken at
    /// `taken`, seconds since the epoch; `None` where no handle or no thread
    /// can be had.
    fn start(file: &File, taken: u64) -> Option<Self> {
        let file = file.try_clone().ok()?;
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("lock-beat".to_owned())
            .spawn(move || {
                let mut line = String::new();
                let mut count = 0;
                while matches!(
                    stopped.recv_timeout(BEAT),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    count += 1;
                    let _ = write_record(&file, &mut line, Some((count, taken)));
                }
            })
            .ok()?;
        Some(Self { stop, thread })
    }
}

impl Drop for FileLock {
    /// Stop writing signs of work, then empty the file while the lock is
    /// still held: the handles close, and the lock goes, only after this,
    /// so no sign of this holder lands in the next one's file. A failure
    /// leaves the old name, which only a message reads.
    fn drop(&mut self) {
        if let Some(Beating { stop, thread }) = self.beating.take() {
            drop(stop);
            let _ = thread.join();
        }
        let _ = self.file.set_len(0);
    }
}

impl FileLock {
    /// Beside the file it guards, named for that file's stem: `state.json` is
    /// guarded by `state.lock`. Waits per `wait`, then gives up loudly:
    /// blocking forever would hide a holder that has hung.
    pub(crate) fn acquire(target: &Path, wait: LockWait) -> Result<Self, LockError> {
        Self::acquire_seeing(target, wait, None::<fn(&Path, &LockHolder)>)
    }

    /// [`Self::acquire`] of the ledger's own lock, `ledger.lock` beside the
    /// ledger root `root`, waited for as [`LockWait::ledger`] says
    /// ([`Self::acquire_announced`]). While it is held, the ledger fetches
    /// and pushes this process runs, and its waits for transport locks, take
    /// [`LEDGER_HOLD`] at most together ([`drawing`]).
    pub(crate) fn acquire_ledger(root: &Path) -> Result<(Self, Option<LockHolder>), LockError> {
        let (mut lock, holder) = Self::acquire_announced(root, LockWait::ledger())?;
        lock.hold = Some(Bounding::keep(Some(LEDGER_HOLD), None));
        Ok((lock, holder))
    }

    /// [`Self::acquire`] of a ledger repository's transport lock, waited for
    /// as the ledger's own lock is ([`Self::acquire_ledger`]), but, while
    /// this process holds `ledger.lock`, no longer than what that hold's
    /// [`LEDGER_HOLD`] has left, from which the wait is drawn ([`drawing`]):
    /// a wait cut short so fails as any wait that runs out does, saying the
    /// hold cut it short ([`GaveUp::Hold`]). Else a
    /// sweep that reached a destination late in its hold, whose transport
    /// lock another command's pull held across a fetch that kept working,
    /// would wait out that fetch's seven minutes on top of its own fetches
    /// and pushes. Every command that carries the ledger takes these two
    /// locks this way, so none gives up sooner than another, but for `ledger
    /// migrate`'s pull, which holds every fork's lock and `state.lock` and
    /// so waits for each transport lock no longer than their own waiters
    /// wait for those ([`crate::ledger_sweep::pull_at_within`]).
    pub(crate) fn acquire_transport(
        target: &Path,
    ) -> Result<(Self, Option<LockHolder>), LockError> {
        drawing("waiting for a transport lock", |bound| {
            let wait = LockWait::ledger();
            let wait = bound.left.map_or(wait, |left| wait.capped(left));
            // A wait that ran out with all the hold had left was cut short
            // by the hold, and says so.
            Self::acquire_announced(target, wait).map_err(|error| match (error, bound.left) {
                (
                    LockError::Held {
                        path,
                        holder,
                        waited,
                        why: GaveUp::Waited | GaveUp::Most { .. },
                    },
                    Some(left),
                ) if waited >= left => LockError::Held {
                    path,
                    holder,
                    waited,
                    why: GaveUp::Hold,
                },
                (error, _) => error,
            })
        })
    }

    /// [`Self::acquire`] that says so when it waits: with whom the lock file
    /// named when the first try found it held, `None` when it was free at
    /// once.
    ///
    /// When the first try finds the lock held, one line on stderr names the
    /// lock, its holder and the longest this command waits, before the wait:
    /// a command that waits minutes in silence reads as one that hung. A
    /// wait of zero says nothing, as it does not wait. The line is written
    /// from a thread of its own, so a stderr that blocks (a full pipe nobody
    /// reads) holds the line, never the wait or its deadline; once the wait
    /// ends, the command waits up to [`LINE_WAIT`] more for that thread, so
    /// a wait that ends at once still leaves its line before the command
    /// goes on and exits. Where no thread can be made, the line is lost and
    /// the wait goes on: the wait matters more than its line, and a write on
    /// this thread could block it.
    pub(crate) fn acquire_announced(
        target: &Path,
        wait: LockWait,
    ) -> Result<(Self, Option<LockHolder>), LockError> {
        let mut seen = None;
        let mut written = None;
        let acquired = Self::acquire_seeing(
            target,
            wait,
            Some(|path: &Path, holder: &LockHolder| {
                if !wait.deadline.is_zero() {
                    let line = waiting_line(path, holder, wait);
                    let (done, finished) = std::sync::mpsc::channel();
                    let spawned = std::thread::Builder::new()
                        .name("lock-wait-line".to_owned())
                        .spawn(move || {
                            let _ = writeln!(std::io::stderr(), "{line}");
                            let _ = done.send(());
                        });
                    written = spawned.ok().map(|_| finished);
                }
                seen = Some(holder.clone());
            }),
        );
        if let Some(finished) = written {
            let _ = finished.recv_timeout(LINE_WAIT);
        }
        Ok((acquired?, seen))
    }

    /// [`Self::acquire`], calling `seeing`, where there is one, with the lock
    /// file and its holder when the first try finds the lock held, before
    /// the wait.
    fn acquire_seeing(
        target: &Path,
        wait: LockWait,
        mut seeing: Option<impl FnOnce(&Path, &LockHolder)>,
    ) -> Result<Self, LockError> {
        let (path, file) = open(target)?;
        let started = Instant::now();
        let mut watching = Watching::new(started);
        let mut attempt = 0u32;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    if let Some(seeing) = seeing.take() {
                        seeing(&path, &read_holder(&file));
                    }
                    let now = Instant::now();
                    let sign = wait.working.and_then(|_| read_sign(&file));
                    if let Some(why) = watching.verdict(wait, now, sign) {
                        // The bound it waited, not the clock, where it waited
                        // a bound: a scheduler late by a second must not make
                        // the message read `901s` for a wait of fifteen
                        // minutes. A working wait whose holder never showed a
                        // sign waited its deadline as a fixed wait does; one
                        // whose signs stopped coming waited what the clock
                        // says.
                        let waited = match why {
                            GaveUp::Waited if wait.working.is_none() || watching.last.is_none() => {
                                wait.deadline
                            }
                            GaveUp::Most { most } => most,
                            GaveUp::Waited | GaveUp::Quiet { .. } | GaveUp::Hold => {
                                now.saturating_duration_since(started)
                            }
                        };
                        return Err(LockError::Held {
                            path,
                            holder: Box::new(read_holder(&file)),
                            waited,
                            why,
                        });
                    }
                    let elapsed = now.saturating_duration_since(started);
                    let remaining = wait.longest().saturating_sub(elapsed);
                    let pause = pause(attempt, wait, random_u64(), elapsed);
                    std::thread::sleep(pause.min(remaining));
                    attempt += 1;
                }
                Err(TryLockError::Error(reason)) => {
                    return Err(LockError::Io { path, reason });
                }
            }
        }
        Ok(Self::held(file, wait.beats))
    }

    /// [`Self::acquire`] without waiting: `None` when another holder has it.
    /// For a caller whose work the holder already does, so that finding the
    /// lock taken is the answer rather than a reason to wait.
    pub(crate) fn try_acquire(target: &Path) -> Result<Option<Self>, LockError> {
        let (path, file) = open(target)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self::held(file, false))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(reason)) => Err(LockError::Io { path, reason }),
        }
    }

    /// Ours now: name ourselves for whoever waits on us, in one write, so a
    /// waiter never reads half the line, and where `beats`, write a sign of
    /// work every [`BEAT`] from now on ([`Beating`]). Where no thread can
    /// write them, the record says nothing of signs, so its waiters wait
    /// their deadline, as for a holder that writes none, rather than give
    /// up on a holder at work. A write failure is not a lock failure, only
    /// a nameless holder in the give-up message.
    fn held(file: File, beats: bool) -> Self {
        let taken = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let mut line = String::new();
        let beating = beats
            .then(|| {
                let _ = write_record(&file, &mut line, Some((0, taken)));
                Beating::start(&file, taken)
            })
            .flatten();
        if beating.is_none() {
            let _ = write_record(&file, &mut line, None);
        }
        Self {
            hold: None,
            beating,
            file,
        }
    }
}

/// The lock file beside `target`, created if absent, open for locking.
fn open(target: &Path) -> Result<(PathBuf, File), LockError> {
    let path = target.with_extension("lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|reason| LockError::Io {
            path: parent.to_owned(),
            reason,
        })?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|reason| LockError::Io {
            path: path.clone(),
            reason,
        })?;
    Ok((path, file))
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUICK: LockWait = LockWait {
        deadline: Duration::from_millis(200),
        floor: Duration::from_millis(5),
        ceiling: Duration::from_millis(40),
        seniority: None,
        working: None,
        beats: false,
    };

    #[test]
    fn a_second_acquirer_is_refused_and_told_the_holders_pid_and_age() {
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("state.json");
        let first = FileLock::acquire(&path, QUICK).expect("first writer");

        let error = FileLock::acquire(&path, QUICK).expect_err("second writer");

        let LockError::Held { holder, .. } = &error else {
            panic!("expected a Held error, got {error:?}");
        };
        assert_eq!(holder.pid, Some(std::process::id()));
        assert!(holder.held_for < Duration::from_secs(5), "{holder:?}");
        let text = error.to_string();
        assert!(
            text.contains(&format!("pid {}", std::process::id())),
            "{text}"
        );
        assert!(text.contains("holding for"), "{text}");

        drop(first);
        assert!(
            FileLock::acquire(&path, QUICK).is_ok(),
            "the lock outlived its holder"
        );
    }

    #[test]
    fn a_holder_that_wrote_no_pid_reports_an_unknown_holder_and_the_locks_age() {
        // Given: something holds the OS lock on the file without naming itself.
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("state.json");
        let nameless = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path.with_extension("lock"))
            .expect("open lock file");
        nameless.try_lock().expect("hold the lock");

        let error = FileLock::acquire(&path, QUICK).expect_err("locked");

        let LockError::Held { holder, .. } = &error else {
            panic!("expected a Held error with an aged holder, got {error:?}");
        };
        assert_eq!(holder.pid, None);
        assert!(holder.held_for < Duration::from_secs(5), "{holder:?}");
        let text = error.to_string();
        assert!(
            text.contains(&format!(
                "holder unknown, lock written {}s ago",
                holder.held_for.as_secs()
            )),
            "{text}"
        );
    }

    #[test]
    fn a_waiting_acquirer_succeeds_once_the_holder_releases() {
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("state.json");
        let held = FileLock::acquire(&path, QUICK).expect("first writer");
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            drop(held);
        });
        let started = std::time::Instant::now();
        let patient = LockWait {
            deadline: Duration::from_secs(2),
            ..QUICK
        };
        let _second = FileLock::acquire(&path, patient).expect("acquired after release");
        assert!(
            started.elapsed() >= Duration::from_millis(60),
            "{:?}",
            started.elapsed()
        );
        holder.join().expect("holder thread");
    }

    /// The lock file the child-process helper below takes, when run as a child.
    const HELPER_LOCK_TARGET: &str = "KNIVES_TEST_LOCK_TARGET";

    /// Not a test: the body of the child process in
    /// [`a_lock_held_by_a_killed_process_is_free_at_once`]. Takes the lock on
    /// the target the environment names, says so on stdout, and sleeps until
    /// killed.
    #[test]
    #[ignore = "a helper run as a child process by the killed-holder test"]
    fn helper_holds_the_lock_until_killed() {
        let Some(target) = std::env::var_os(HELPER_LOCK_TARGET) else {
            return;
        };
        let _lock = FileLock::acquire(Path::new(&target), QUICK).expect("child takes the lock");
        println!("HOLDING");
        std::io::stdout().flush().expect("flush");
        std::thread::sleep(Duration::from_secs(30));
    }

    #[cfg(unix)]
    #[test]
    fn a_lock_held_by_a_killed_process_is_free_at_once() {
        use std::io::BufRead as _;
        let _environment = crate::config::test_support::environment_lock();
        // Given: another process holds the lock and is killed with SIGKILL, so
        // nothing of its own runs at exit.
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("state.json");
        let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "--ignored",
                "--nocapture",
                "lock::tests::helper_holds_the_lock_until_killed",
            ])
            .env(HELPER_LOCK_TARGET, &path)
            // SIGKILL leaves the child no exit to remove its own HOME
            // (tests/common/isolation.rs) in: make it here, where `dir` goes.
            .env("TMPDIR", dir.path())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn the holder");
        let stdout = child.stdout.take().expect("piped stdout");
        let mut lines = std::io::BufReader::new(stdout).lines();
        let held = lines
            .by_ref()
            .map_while(Result::ok)
            .any(|line| line.trim() == "HOLDING");
        assert!(held, "the child never reported holding the lock");
        let blocked = FileLock::acquire(&path, QUICK);
        assert!(
            matches!(blocked, Err(LockError::Held { .. })),
            "the child's lock was not seen: {blocked:?}"
        );

        // When: the holder is killed.
        child.kill().expect("SIGKILL the holder");
        let _ = child.wait();

        // Then: the lock is free at once, taken on the first try with no wait
        // at all; no file to remove, no age to judge.
        assert!(
            FileLock::try_acquire(&path)
                .expect("try after the kill")
                .is_some(),
            "the killed holder's lock was still held"
        );
    }

    #[test]
    fn pauses_double_to_the_ceiling_and_never_drop_below_the_floor() {
        for attempt in 0..12 {
            for random in [0, 1, u64::MAX / 3, u64::MAX] {
                let pause = pause(attempt, QUICK, random, Duration::ZERO);
                let cap = QUICK
                    .floor
                    .saturating_mul(1 << attempt.min(16))
                    .min(QUICK.ceiling);
                assert!(
                    pause >= QUICK.floor && pause <= cap,
                    "attempt {attempt}: {pause:?} not in [{:?}, {cap:?}]",
                    QUICK.floor
                );
            }
        }
        assert_eq!(pause(0, QUICK, 0, Duration::ZERO), QUICK.floor);
        assert_eq!(pause(10, QUICK, u64::MAX, Duration::ZERO), QUICK.ceiling);
    }

    #[test]
    fn pauses_with_seniority_shrink_from_the_ceiling_to_the_floor_as_the_wait_grows() {
        let wait = LockWait::LEDGER;
        let seniority = wait.seniority.expect("the ledger wait has a seniority");
        // A wait that just began pauses up to the ceiling, from its first
        // attempt: no doubling up from the floor.
        assert_eq!(pause(0, wait, u64::MAX, Duration::ZERO), wait.ceiling);
        // Half way, up to half way between the floor and the ceiling.
        let half = pause(0, wait, u64::MAX, seniority / 2);
        let middle = wait.floor + wait.ceiling.saturating_sub(wait.floor) / 2;
        assert!(
            half.abs_diff(middle) <= Duration::from_millis(1),
            "{half:?} is not {middle:?}"
        );
        // Once the wait has lasted the seniority, and after, the floor alone.
        for waited in [seniority, seniority * 2, Duration::MAX] {
            for random in [0, u64::MAX / 3, u64::MAX] {
                assert_eq!(pause(30, wait, random, waited), wait.floor, "{waited:?}");
            }
        }
        // And no pause leaves [floor, ceiling].
        for waited in [Duration::ZERO, seniority / 3, seniority] {
            for random in [0, 1, u64::MAX / 3, u64::MAX] {
                let pause = pause(3, wait, random, waited);
                assert!(
                    pause >= wait.floor && pause <= wait.ceiling,
                    "{pause:?} at {waited:?}"
                );
            }
        }
    }

    #[test]
    fn the_ledger_wait_works_while_its_holder_does_unless_the_environment_names_seconds() {
        use crate::config::test_support::{EnvironmentGuard, environment_lock};
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&[LEDGER_LOCK_WAIT]);
        // Given / When / Then: no wait named, or one that is not whole
        // seconds, waits while its holder works, fifteen minutes for one that
        // writes no signs; a named wait is that many seconds, fixed.
        for (value, fixed) in [
            (None, None),
            (Some("3"), Some(Duration::from_secs(3))),
            (Some(" 120 "), Some(Duration::from_mins(2))),
            (Some("0"), Some(Duration::ZERO)),
            (Some("soon"), None),
            (Some("-1"), None),
            (Some(""), None),
        ] {
            match value {
                Some(value) => environment.set(LEDGER_LOCK_WAIT, value),
                None => environment.remove(LEDGER_LOCK_WAIT),
            }
            let wait = LockWait::ledger();
            assert_eq!(
                wait.deadline,
                fixed.unwrap_or(Duration::from_mins(15)),
                "{value:?}"
            );
            assert_eq!(
                wait.working,
                fixed.map_or(LockWait::LEDGER.working, |_| None),
                "{value:?}"
            );
            assert_eq!(wait.seniority, LockWait::LEDGER.seniority, "{value:?}");
            assert!(wait.beats, "{value:?}");
        }
    }

    #[test]
    fn a_holder_names_its_command_up_to_the_first_option_without_option_values() {
        let words = |args: &[&str]| command_words(args.iter().map(OsString::from));
        assert_eq!(
            words(&["--text", "finish", "feat/x", "--why", "port it"]),
            "knives finish feat/x"
        );
        assert_eq!(words(&["ledger", "sweep"]), "knives ledger sweep");
        assert_eq!(
            words(&["--json", "notch", "-m", "secret plans", "--repo", "demo"]),
            "knives notch"
        );
        assert_eq!(
            words(&["release", "cut", "rel/1", "extra", "more", "words"]),
            "knives release cut rel/1 extra"
        );
        assert_eq!(words(&[]), "knives");
        // A word with a newline or an escape in it stays on one line.
        assert_eq!(
            words(&["start", "a\nb\u{1b}[31m"]),
            "knives start a\u{FFFD}b\u{FFFD}[31m"
        );
    }

    #[test]
    fn a_lock_file_names_its_holders_pid_and_command_and_a_waiter_reads_both() {
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("state.json");
        let held = FileLock::acquire(&path, QUICK).expect("first writer");

        // The holder's line: its pid, then what it runs.
        let text = std::fs::read_to_string(path.with_extension("lock")).expect("read the lock");
        assert_eq!(text, format!("{} {}\n", std::process::id(), *THIS_COMMAND));
        assert!(THIS_COMMAND.starts_with("knives"), "{}", *THIS_COMMAND);

        // A waiter that gives up names both.
        let error = FileLock::acquire(&path, QUICK).expect_err("held");
        let LockError::Held { holder, waited, .. } = &error else {
            panic!("expected a Held error, got {error:?}");
        };
        assert_eq!(holder.pid, Some(std::process::id()));
        assert_eq!(holder.command.as_deref(), Some(THIS_COMMAND.as_str()));
        assert!(*waited >= QUICK.deadline, "{waited:?}");
        let text = error.to_string();
        assert!(
            text.starts_with(&format!(
                "another knives command (pid {}, `{}`, holding for ",
                std::process::id(),
                *THIS_COMMAND
            )) && text.ends_with(&format!(
                "s) is holding {}; waited 0s for it; try again in a moment",
                path.with_extension("lock").display()
            )),
            "{text}"
        );
        drop(held);
    }

    #[test]
    fn a_holder_empties_its_lock_file_as_it_lets_go_so_the_next_waiter_names_nobody() {
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("state.json");
        let held = FileLock::acquire(&path, QUICK).expect("first writer");
        let lock = path.with_extension("lock");
        assert_ne!(std::fs::read(&lock).expect("read the lock"), b"");
        drop(held);
        assert_eq!(std::fs::read(&lock).expect("read the lock"), b"");
        let holder = read_holder(&File::open(&lock).expect("open the lock file"));
        assert_eq!(holder.pid, None);
    }

    #[test]
    fn a_record_read_mid_write_names_no_sign_where_one_read_whole_does() {
        // Given: a holder's record read whole, and the same record cut at a
        // shorter old record's length, as a read that met the rewrite gets.
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("ledger.lock");
        let whole = "4242 knives ledger sweep\nbeat 1 1797841238 fetching the ledger for 0s\n";
        let cut = whole.get(..whole.len() - 11).expect("a shorter prefix");
        let read = |text: &str| {
            std::fs::write(&path, text).expect("write the record");
            let file = File::open(&path).expect("open the record");
            (read_sign(&file), read_holder(&file).beat)
        };

        // When / Then: the whole one names its sign and what it was doing.
        let (sign, beat) = read(whole);
        assert_eq!(sign, Some((Some(4242), 1)));
        assert_eq!(
            beat.map(|beat| beat.doing),
            Some("fetching the ledger for 0s".to_owned())
        );
        // When / Then: the cut one names neither, and still its holder.
        assert_eq!(read(cut), (None, None));
        let file = File::open(&path).expect("open the record");
        assert_eq!(read_holder(&file).pid, Some(4242));
    }

    #[test]
    fn a_lock_file_an_older_knives_or_another_program_wrote_reads_safely() {
        let dir = tempfile::tempdir().expect("state dir");
        let lock = dir.path().join("state.lock");
        for (bytes, pid, command) in [
            // An older knives: its pid alone.
            (&b"4242\n"[..], Some(4242), None),
            // This knives.
            (
                b"4242 knives finish feat/x\n",
                Some(4242),
                Some("knives finish feat/x"),
            ),
            // A command with an escape, and a second line, which is not read.
            (
                b"4242 knives\x1b[31m red\nsecond line\n",
                Some(4242),
                Some("knives\u{FFFD}[31m red"),
            ),
            // Bytes that are not UTF-8.
            (
                b"4242 knives \xff\xfe\n",
                Some(4242),
                Some("knives \u{FFFD}\u{FFFD}"),
            ),
            // No pid: nobody named, and no command either.
            (b"knives finish feat/x\n", None, None),
            (b"", None, None),
        ] {
            std::fs::write(&lock, bytes).expect("write the lock file");
            let holder = read_holder(&File::open(&lock).expect("open the lock file"));
            assert_eq!(holder.pid, pid, "{bytes:?}");
            assert_eq!(holder.command.as_deref(), command, "{bytes:?}");
        }
        // A long command is cut to one bounded line.
        let long = format!("4242 knives {}\n", "x".repeat(COMMAND_CHARS * 2));
        std::fs::write(&lock, long).expect("write the lock file");
        let holder = read_holder(&File::open(&lock).expect("open the lock file"));
        assert_eq!(
            holder.command.map(|command| command.chars().count()),
            Some(COMMAND_CHARS)
        );
    }

    #[test]
    fn the_wait_gives_up_by_its_deadline() {
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("state.json");
        let _first = FileLock::acquire(&path, QUICK).expect("first writer");
        let started = std::time::Instant::now();
        let _ = FileLock::acquire(&path, QUICK).expect_err("locked");
        let waited = started.elapsed();
        assert!(
            waited >= QUICK.deadline && waited < QUICK.deadline * 3,
            "{waited:?}"
        );
    }

    #[test]
    fn trying_a_held_lock_answers_at_once_and_a_free_one_is_taken() {
        // A child another test starts holds a copy of the lock until it execs.
        let _environment = crate::config::test_support::environment_lock();
        // Given: a lock this thread took with a try, so a try that waited for
        // its release would never return.
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("ledger");
        let held = FileLock::try_acquire(&path)
            .expect("try")
            .expect("a free lock is taken");

        // When / Then: a try of it answers that it is held.
        assert!(FileLock::try_acquire(&path).expect("try").is_none());

        // When / Then: once it is let go, a try takes it.
        drop(held);
        assert!(FileLock::try_acquire(&path).expect("try").is_some());
    }

    #[test]
    fn a_ledger_wait_names_the_holder_it_waited_for_and_a_free_lock_names_none() {
        use crate::config::test_support::{EnvironmentGuard, environment_lock};
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&[LEDGER_LOCK_WAIT]);
        environment.remove(LEDGER_LOCK_WAIT);
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("ledger");
        let (held, holder) = FileLock::acquire_ledger(&path).expect("free lock");
        assert!(holder.is_none(), "{holder:?}");
        let (started, waiting) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            started.send(()).expect("say the wait started");
            FileLock::acquire_ledger(&path).map(|(_, holder)| holder)
        });
        // The waiter tries the lock as soon as it starts; it is let go well
        // after, so the try finds it held however the threads are scheduled.
        waiting.recv().expect("the waiter started");
        std::thread::sleep(Duration::from_millis(500));
        drop(held);
        let holder = waiter
            .join()
            .expect("waiter thread")
            .expect("acquired after release")
            .expect("the first try found it held");
        assert_eq!(holder.pid, Some(std::process::id()));
        assert_eq!(holder.command.as_deref(), Some(THIS_COMMAND.as_str()));
    }

    #[test]
    fn a_ledger_wait_gives_up_at_the_deadline_the_environment_names() {
        use crate::config::test_support::{EnvironmentGuard, environment_lock};
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&[LEDGER_LOCK_WAIT]);
        environment.set(LEDGER_LOCK_WAIT, "1");
        let dir = tempfile::tempdir().expect("state dir");
        let path = dir.path().join("ledger");
        let _held = FileLock::acquire_ledger(&path).expect("free lock");

        let started = std::time::Instant::now();
        let error = FileLock::acquire_ledger(&path).expect_err("held past the deadline");
        let waited = started.elapsed();

        assert!(
            waited >= Duration::from_secs(1) && waited < Duration::from_secs(5),
            "{waited:?}"
        );
        let text = error.to_string();
        assert!(
            text.contains(&format!("(pid {}, `", std::process::id()))
                && text.contains(&format!(
                    "is holding {}; waited 1s for it",
                    path.with_extension("lock").display()
                )),
            "{text}"
        );
    }

    #[test]
    fn a_hold_of_the_ledgers_lock_gives_its_transports_twelve_minutes_until_it_is_let_go() {
        // A hold bounds every fetch and push of its process: run on its own.
        let Some(_ran) = crate::config::test_support::own_process(
            "lock::tests::a_hold_of_the_ledgers_lock_gives_its_transports_twelve_minutes_until_it_is_let_go",
        ) else {
            return;
        };
        let dir = tempfile::tempdir().expect("state dir");
        // Given: no hold of the ledger's lock.
        assert_eq!(transport_bound(), TransportBound::default());

        // When: the ledger's lock is taken.
        let (held, _) = FileLock::acquire_ledger(&dir.path().join("ledger")).expect("free lock");

        // Then: its fetches, pushes and transport-lock waits have twelve
        // minutes, and none is cut shorter.
        assert_eq!(
            transport_bound(),
            TransportBound {
                left: Some(LEDGER_HOLD),
                each: None
            }
        );

        // When: it works locally a while. Then: that draws nothing.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(transport_bound().left, Some(LEDGER_HOLD));

        // When: a fetch takes a while. Then: that is drawn from the hold.
        drawing("fetching the ledger", |_| {
            std::thread::sleep(Duration::from_millis(300));
        });
        let left = transport_bound()
            .left
            .expect("the hold bounds its transports");
        assert!(
            left + Duration::from_millis(300) <= LEDGER_HOLD
                && left + Duration::from_secs(5) > LEDGER_HOLD,
            "{left:?}"
        );

        // When / Then: once it is let go, nothing is bounded.
        drop(held);
        assert_eq!(transport_bound(), TransportBound::default());

        // When / Then: a transport lock bounds nothing.
        let (_transport, _) =
            FileLock::acquire_transport(&dir.path().join("knives-transport")).expect("free lock");
        assert_eq!(transport_bound(), TransportBound::default());
    }

    #[test]
    fn a_bound_on_each_transport_holds_while_its_keeper_lives_and_the_shortest_wins() {
        // A hold bounds every fetch and push of its process: run on its own.
        let Some(_ran) = crate::config::test_support::own_process(
            "lock::tests::a_bound_on_each_transport_holds_while_its_keeper_lives_and_the_shortest_wins",
        ) else {
            return;
        };
        // Given: a hold of the ledger's lock, and a caller bounding each
        // fetch or push to a minute, then another to half of one.
        let dir = tempfile::tempdir().expect("state dir");
        let (_held, _) = FileLock::acquire_ledger(&dir.path().join("ledger")).expect("free lock");
        let minute = Bounding::each(Duration::from_mins(1));
        let half = Bounding::each(Duration::from_secs(30));

        // Then: each runs the shortest asked, and still within the hold.
        assert_eq!(
            transport_bound(),
            TransportBound {
                left: Some(LEDGER_HOLD),
                each: Some(Duration::from_secs(30))
            }
        );

        // When / Then: as each keeper goes, so does what it asked.
        drop(half);
        assert_eq!(transport_bound().each, Some(Duration::from_mins(1)));
        drop(minute);
        assert_eq!(
            transport_bound(),
            TransportBound {
                left: Some(LEDGER_HOLD),
                each: None
            }
        );
    }

    #[test]
    fn a_wait_for_a_transport_lock_under_a_hold_waits_only_what_its_transports_left_and_draws_it() {
        use crate::config::test_support::{EnvironmentGuard, environment_lock, own_process};
        // A hold bounds every fetch and push of its process: run on its own.
        let Some(_ran) = own_process(
            "lock::tests::a_wait_for_a_transport_lock_under_a_hold_waits_only_what_its_transports_left_and_draws_it",
        ) else {
            return;
        };
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&[LEDGER_LOCK_WAIT]);
        // Given: ledger waits of ten seconds, a transport lock another holder
        // has, and a hold of the ledger's lock with three seconds left, two
        // of which a fetch then takes.
        environment.set(LEDGER_LOCK_WAIT, "10");
        let dir = tempfile::tempdir().expect("state dir");
        let target = dir.path().join("knives-transport");
        let _other = FileLock::acquire(&target, QUICK).expect("free lock");
        let _hold = Bounding::hold_with(Duration::from_secs(3));
        drawing("fetching the ledger", |_| {
            std::thread::sleep(Duration::from_secs(2));
        });
        let left = transport_bound()
            .left
            .expect("the hold bounds its transports");

        // When: this process waits for the transport lock.
        let started = Instant::now();
        let error = FileLock::acquire_transport(&target).expect_err("held past the hold");

        // Then: it gave up once it had waited what the fetch left, long
        // before its ten seconds, saying the hold cut it short, and drew it
        // all.
        let waited = started.elapsed();
        assert!(
            matches!(
                error,
                LockError::Held {
                    why: GaveUp::Hold,
                    ..
                }
            ),
            "{error:?}"
        );
        assert!(
            error.to_string().contains(
                "all that this command's hold of the ledger's lock had left of the 12 minutes it \
                 may spend fetching, pushing and waiting for transport locks; try again in a moment"
            ),
            "{error}"
        );
        assert!(
            waited >= left && waited < Duration::from_secs(3),
            "{waited:?} of {left:?}"
        );
        assert_eq!(transport_bound().left, Some(Duration::ZERO));

        // When / Then: the next wait gives up on its first try.
        let again = Instant::now();
        let _ = FileLock::acquire_transport(&target).expect_err("held, nothing left");
        assert!(
            again.elapsed() < Duration::from_secs(1),
            "{:?}",
            again.elapsed()
        );
    }

    #[test]
    fn the_waiting_line_names_the_lock_its_holder_and_how_long_it_waits() {
        let holder = LockHolder {
            pid: Some(4242),
            command: Some("knives ledger sweep".to_owned()),
            held_for: Duration::from_secs(45),
            beat: None,
        };
        // A holder that writes no sign of work is waited for the deadline.
        assert_eq!(
            waiting_line(
                Path::new("/home/u/.config/knives/ledger.lock"),
                &holder,
                LockWait::LEDGER
            ),
            "knives: another knives command (pid 4242, `knives ledger sweep`, holding for 45s) \
             is holding /home/u/.config/knives/ledger.lock; waiting up to 15m for it"
        );
        // One that writes them, while it shows work, up to the most.
        let beating = LockHolder {
            beat: Some(Beat {
                count: 4,
                doing: "fetching the ledger for 12s".to_owned(),
                ago: Duration::from_secs(3),
            }),
            ..holder
        };
        assert_eq!(
            waiting_line(Path::new("/l.lock"), &beating, LockWait::LEDGER),
            "knives: another knives command (pid 4242, `knives ledger sweep`, holding for 45s) \
             is holding /l.lock; waiting for it while it shows work, up to 45m"
        );
        // A fixed wait names its deadline, whatever the holder writes.
        let fixed = LockWait {
            deadline: Duration::from_secs(90),
            working: None,
            ..LockWait::LEDGER
        };
        assert_eq!(
            waiting_line(Path::new("/l.lock"), &beating, fixed),
            "knives: another knives command (pid 4242, `knives ledger sweep`, holding for 45s) \
             is holding /l.lock; waiting up to 90s for it"
        );
        let nameless = LockHolder {
            pid: None,
            command: None,
            held_for: Duration::from_secs(7),
            beat: None,
        };
        assert_eq!(
            waiting_line(Path::new("/l.lock"), &nameless, fixed),
            "knives: another knives command (holder unknown, lock written 7s ago) is holding \
             /l.lock; waiting up to 90s for it"
        );
        // A path with a newline or an escape in it stays on one line, in
        // the waiting line and in the give-up message alike.
        let odd = Path::new("/home/u\n\u{1b}[31m/ledger.lock");
        let line = waiting_line(odd, &nameless, fixed);
        assert!(!line.contains('\n') && !line.contains('\u{1b}'), "{line:?}");
        assert!(
            line.contains("/home/u\u{FFFD}\u{FFFD}[31m/ledger.lock"),
            "{line:?}"
        );
        let message = held_message(odd, &nameless, Duration::from_secs(90), GaveUp::Waited);
        assert!(
            !message.contains('\n') && !message.contains('\u{1b}'),
            "{message:?}"
        );
    }

    #[test]
    fn a_wait_that_gives_up_says_why_and_what_its_holder_last_did() {
        // Given: a holder whose last sign of work said it was pushing.
        let holder = LockHolder {
            pid: Some(4242),
            command: Some("knives ledger sweep".to_owned()),
            held_for: Duration::from_secs(400),
            beat: Some(Beat {
                count: 30,
                doing: "pushing the ledger for 75s".to_owned(),
                ago: Duration::from_secs(61),
            }),
        };
        let path = Path::new("/l.lock");

        // Then: a wait that gave up on a quiet holder, or at its most, says
        // so and what the holder last did; one that waited its deadline
        // says how long.
        assert_eq!(
            held_message(
                path,
                &holder,
                Duration::from_secs(185),
                GaveUp::Quiet {
                    quiet: Duration::from_mins(1)
                }
            ),
            "another knives command (pid 4242, `knives ledger sweep`, holding for 400s) is \
             holding /l.lock; it wrote no sign of work for 1m (its last, 61s ago: pushing the \
             ledger for 75s); waited 185s for it; try again in a moment"
        );
        assert_eq!(
            held_message(
                path,
                &holder,
                Duration::from_mins(45),
                GaveUp::Most {
                    most: Duration::from_mins(45)
                }
            ),
            "another knives command (pid 4242, `knives ledger sweep`, holding for 400s) is \
             holding /l.lock; waited 45m for it, the longest this command waits for it however \
             its holder works (its last, 61s ago: pushing the ledger for 75s); try again in a moment"
        );
        assert_eq!(
            held_message(
                path,
                &LockHolder {
                    beat: None,
                    ..holder
                },
                Duration::from_mins(15),
                GaveUp::Waited
            ),
            "another knives command (pid 4242, `knives ledger sweep`, holding for 400s) is \
             holding /l.lock; waited 15m for it; try again in a moment"
        );
    }

    /// When a waiter as `wait` says gives up, looking every five seconds
    /// for two hours of a fake clock, at a holder whose lock file shows
    /// `sign_at` each moment, a time since the wait began; `None` where it
    /// never does.
    fn gives_up_at(
        wait: LockWait,
        sign_at: impl Fn(Duration) -> Option<Sign>,
    ) -> Option<(Duration, GaveUp)> {
        let began = Instant::now();
        let mut watching = Watching::new(began);
        (0..=1440_u32).find_map(|look| {
            let at = Duration::from_secs(5) * look;
            watching
                .verdict(wait, began + at, sign_at(at))
                .map(|why| (at, why))
        })
    }

    /// A holder that writes a sign of work every thirty seconds until
    /// `until`, then none.
    fn beating_until(until: Duration) -> impl Fn(Duration) -> Option<Sign> {
        move |at: Duration| Some((Some(4242), at.min(until).as_secs() / 30))
    }

    #[test]
    fn a_ledger_waiter_waits_past_fifteen_minutes_for_a_holder_that_keeps_showing_work() {
        // Given: a holder that shows work for twenty minutes, then lets go
        // (the clock stops looking there).
        let twenty = Duration::from_mins(20);

        // When: a ledger waiter watches it on a fake clock.
        let gave_up = gives_up_at(LockWait::LEDGER, |at| {
            (at < twenty).then_some((Some(4242), at.as_secs() / 30))
        });

        // Then: it never gave up while the holder worked, past the fifteen
        // minutes a fixed wait would end at.
        assert!(gave_up.is_none_or(|(at, _)| at >= twenty), "{gave_up:?}");
    }

    #[test]
    fn a_ledger_waiter_gives_up_a_minute_after_its_holder_stops_showing_work() {
        // Given: a holder that shows work for five minutes, then stops, as
        // one a SIGSTOP halted does.
        let five = Duration::from_mins(5);

        // When: a ledger waiter watches it on a fake clock.
        let gave_up = gives_up_at(LockWait::LEDGER, beating_until(five));

        // Then: it gave up for quiet a minute after the last sign it saw.
        let Some((at, GaveUp::Quiet { quiet })) = gave_up else {
            panic!("{gave_up:?}");
        };
        assert_eq!(quiet, Duration::from_mins(1));
        assert!(
            at >= Duration::from_secs(270) + quiet && at <= five + quiet + Duration::from_secs(5),
            "{at:?}"
        );
    }

    #[test]
    fn a_ledger_waiter_gives_up_at_its_most_however_its_holder_works() {
        // Given: a holder that shows work without end.
        // When: a ledger waiter watches it on a fake clock.
        let gave_up = gives_up_at(LockWait::LEDGER, beating_until(Duration::MAX));

        // Then: it gave up at forty-five minutes.
        assert_eq!(
            gave_up,
            Some((
                Duration::from_mins(45),
                GaveUp::Most {
                    most: Duration::from_mins(45)
                }
            ))
        );
    }

    #[test]
    fn a_ledger_waiter_past_fifteen_minutes_waits_on_through_a_moment_with_no_sign() {
        // Given: holders that show work for twenty minutes, whose lock file
        // is empty for a moment at sixteen minutes, as when one holder hands
        // the lock to the next.
        let twenty = Duration::from_mins(20);
        let gap = Duration::from_mins(16);

        // When: a ledger waiter watches them on a fake clock.
        let gave_up = gives_up_at(LockWait::LEDGER, |at| {
            (at < twenty && at != gap).then_some((Some(4242), at.as_secs() / 30))
        });

        // Then: it did not give up on that moment, nor while they worked.
        assert!(gave_up.is_none_or(|(at, _)| at >= twenty), "{gave_up:?}");
    }

    #[test]
    fn a_waiter_waits_its_deadline_for_a_holder_that_writes_no_sign_or_where_its_wait_is_fixed() {
        // Given: a holder that writes no sign of work, as an older knives,
        // and one that writes them without end.
        // When / Then: a ledger waiter waits fifteen minutes for the first.
        assert_eq!(
            gives_up_at(LockWait::LEDGER, |_| None),
            Some((Duration::from_mins(15), GaveUp::Waited))
        );
        // When / Then: a wait the environment fixes waits its deadline for
        // the second, as a claim writer's wait does.
        let fixed = LockWait {
            deadline: Duration::from_mins(3),
            working: None,
            ..LockWait::LEDGER
        };
        assert_eq!(
            gives_up_at(fixed, beating_until(Duration::MAX)),
            Some((Duration::from_mins(3), GaveUp::Waited))
        );
        assert_eq!(
            gives_up_at(LockWait::CLAIM, beating_until(Duration::MAX)),
            Some((Duration::from_mins(1), GaveUp::Waited))
        );
        // And: a wait capped by a hold of the ledger's lock gives up by its
        // cap however the holder works.
        assert_eq!(
            gives_up_at(
                LockWait::LEDGER.capped(Duration::from_mins(2)),
                beating_until(Duration::MAX)
            ),
            Some((
                Duration::from_mins(2),
                GaveUp::Most {
                    most: Duration::from_mins(2)
                }
            ))
        );
    }

    #[test]
    fn a_working_wait_on_a_holder_that_never_signs_reports_its_deadline_not_the_clock() {
        // Given: a holder that writes no sign of work, as an older knives,
        // and a waiter that waits a second while its holder works.
        let dir = tempfile::tempdir().expect("state dir");
        let target = dir.path().join("ledger");
        let _holder = FileLock::acquire(&target, QUICK).expect("free lock");
        let wait = LockWait {
            deadline: Duration::from_secs(1),
            working: Some(Working {
                quiet: Duration::from_millis(100),
                most: Duration::from_secs(10),
            }),
            ..QUICK
        };

        // When: the waiter waits for the lock.
        let error = FileLock::acquire(&target, wait).expect_err("held past the wait");

        // Then: it gave up as a fixed wait does, and says it waited its
        // deadline, whatever the scheduler added.
        let LockError::Held { waited, why, .. } = &error else {
            panic!("{error:?}");
        };
        assert_eq!((*waited, *why), (Duration::from_secs(1), GaveUp::Waited));
    }

    #[test]
    fn a_holder_of_a_ledger_lock_writes_a_sign_of_work_every_beat_naming_what_it_does() {
        // What this process does is shared by every thread of it: run on
        // its own.
        let Some(_ran) = crate::config::test_support::own_process(
            "lock::tests::a_holder_of_a_ledger_lock_writes_a_sign_of_work_every_beat_naming_what_it_does",
        ) else {
            return;
        };
        // Given: the ledger's lock, taken, and a claim writer's lock.
        let dir = tempfile::tempdir().expect("state dir");
        let ledger = dir.path().join("ledger");
        let (held, _) = FileLock::acquire_ledger(&ledger).expect("free lock");
        let claim = FileLock::acquire(&dir.path().join("state.json"), QUICK).expect("free lock");
        let read = |path: &Path| File::open(path).expect("open the lock file");

        // Then: the first names its first sign at once, the second none.
        let first = read_sign(&read(&ledger.with_extension("lock")));
        assert_eq!(first, Some((Some(std::process::id()), 0)));
        assert_eq!(read_sign(&read(&dir.path().join("state.lock"))), None);

        // When: the holder fetches for longer than a beat.
        let seen = drawing("fetching the ledger", |_| {
            let began = Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(200));
                let holder = read_holder(&read(&ledger.with_extension("lock")));
                if holder.beat.as_ref().is_some_and(|beat| beat.count > 0)
                    || began.elapsed() > BEAT * 3
                {
                    break holder;
                }
            }
        });

        // Then: a new sign came within the beat's time, saying so.
        let beat = seen.beat.expect("a sign of work");
        assert!(beat.count > 0, "{beat:?}");
        assert!(
            beat.doing.starts_with("fetching the ledger for "),
            "{beat:?}"
        );
        assert_eq!(seen.pid, Some(std::process::id()));

        // When / Then: once let go, the file names nobody, and no sign comes.
        drop(held);
        drop(claim);
        assert_eq!(
            std::fs::read(ledger.with_extension("lock")).expect("read the lock"),
            b""
        );
    }
}
