//! `knives release` (plan and cut) and `knives release reap`.
//!
//! A cut is one merge of the carried members, gated on what the previous cut
//! recorded, what the working copies hold, and what would be orphaned; the
//! ledger event and the superseded-cut reap follow it. Rebasing the
//! composition lives in `release_rebase`; the membership verbs in
//! `release_edit`.
//!
//! A cut, a `cut --at` record, a fixed branch's record of its publish
//! remote's commit and `cut --corrects` are checked, and their write staged,
//! under the fork's lock; the write's ref is pushed without the lock; then
//! each is checked again under it before its compare-and-swap, its events
//! and its report ([`super::release_recording::record_in_two_passes`]). A
//! refused push or a fork that changed during it leaves no new visible
//! commit, moves no bookmark and appends no event.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::BTreeMap;

use knives::bind::Fork;
use knives::cli::Exit;
use knives::commands::claim::Bound;
use knives::commands::release;
use knives::config::Role;
use knives::forge::github::CliForge;
use knives::ids::{BookmarkRef, BranchName, CommitId, ReleaseScheme, RemoteName, RepoName};
use knives::jj::{LocalAbandonment, StagedCut};
use knives::ledger::{EventDraft, Kind, Ledger, inline_human_text, problem_human_text, shell_word};
use knives::ledger_retention::Namespace;
use knives::own_lines::{Lost, MemberLines};
use knives::release_model::{
    CompositionBaseline, EarlierWrites, RECORDED_OUTSIDE, RecordedCut, RecordedWriteKind,
    StackedHistoryContext, carried_branches, fix_title, members_event_text,
    not_held_against_adopts, not_held_against_write, previous_release_for_cut,
    previous_release_for_record, published_holds, read_release, read_release_in_hand,
    series_members, trunk_positions, trunk_positions_in, trunk_reaches,
};
use knives::store::BranchLock;
use knives::{say as println, say_err as eprintln};

use super::release_edit::{announce_unchecked, recorded_parents, report_hidden, union_event_text};
use super::release_expect::{ApprovedPacket, Found, Loss, findings_report};
use super::release_recording::{
    ForkHold, Pass, Prepared, Recording, Verdict, record_in_two_passes,
};
use super::scribe_for;

pub(crate) enum ReleaseInvocation {
    Plan,
    Cut {
        name: Option<String>,
        /// Each drop `--allow-drop` names ([`AllowDrop`]).
        allow_drop: Vec<String>,
        /// The reason `--allow-loss` gives for the lost lines of a member
        /// the cut merges ([`AllowDrop::loss`]), with the approved packet
        /// `--expect` names, which the grammar takes only with it
        /// ([`AllowLossArgs`]). Behind a pointer, as `new_base` is.
        allow_loss: Option<Box<AllowLossArgs>>,
        /// The commit `--at` records `name` at: a release cut outside knives,
        /// or on a fixed branch a commit its publish remote holds.
        at: Option<String>,
        predecessor: Option<String>,
        member: Vec<String>,
        tree: Option<String>,
        /// The recorded write `--corrects` withdraws as the fixed branch's
        /// published commit is recorded in its place.
        corrects: Option<String>,
        /// Why the chain of records starts afresh on a new upstream base,
        /// and where the proof of what became of every earlier change
        /// lives, from `--new-base` and `--new-base-proof`, which the
        /// grammar asks for together ([`NewBaseArgs`]). Behind a pointer,
        /// so a cut of any other shape carries one word, not two strings.
        new_base: Option<Box<NewBaseArgs>>,
        /// Whether the global `--json` was given: a first-pass refusal over
        /// lost lines that `--allow-loss` alone would let through then prints
        /// the findings report ([`AllowDrop::report`]).
        json: bool,
    },
}

/// What `--allow-loss` and `--expect` gave, as the invocation carries them
/// ([`ReleaseInvocation::Cut`]). The grammar takes `--expect` only with
/// `--allow-loss`, so the pair is one object from the start.
#[derive(Debug)]
pub(crate) struct AllowLossArgs {
    /// The reason `--allow-loss` gives.
    pub(crate) reason: String,
    /// The file of the approved packet `--expect` names, which bounds the
    /// reason ([`AllowDrop::expect`]).
    pub(crate) expect: Option<std::path::PathBuf>,
}

/// The drops that `--allow-drop` names: each one a cut or a record may go
/// ahead without, and only those; and the reason `--allow-loss` gives for
/// the lines a cut lacks of a member that it merges, on every scheme.
///
/// A value names a member, a commit of the orphan gate, or the newest
/// recorded write where this repository does not hold it, by its commit (at
/// least its first 12 characters), and a file of a fix by hand by its path,
/// for every adopt that the subject lacks there, or as `ADOPT:PATH` for that
/// adopt alone. On a Historical record, the fix by hand of a write older
/// than the predecessor that this repository does not hold is named by the
/// write's commit (the whole fix) or `WRITE:PATH` (one file of a fix whose
/// event lists its files), never by a bare path ([`checked_historical`]).
/// A drop that no value names refuses the write, and so does a
/// value that names nothing the write drops ([`AllowDrop::settle`]), a
/// member whose lines it lost among them: that member is no drop, and
/// `--allow-loss` records its lines ([`release::CompositionCheck::lost`]).
/// A member that no member of the release being checked is, stands for or
/// holds, and that an edit that composes the release afresh left out, is a
/// drop, whose lines the write does not lose, though a carrier's history
/// holds it ([`release::CompositionCheck::removed`]).
/// The lines that state each drop and each loss are held until then, so a
/// refusal is never told after a line that reads as if the write went ahead.
/// With `--expect`, the approved packet bounds `--allow-loss`: a cut goes
/// ahead only where what it found is exactly the packet's
/// ([`expected_packet`]), and in the first pass those lines wait for that
/// comparison too ([`Self::deferred`]). With `--json` and no `--allow-loss`,
/// a first-pass refusal over lost lines that a reason alone would let
/// through goes on to the findings report instead of ending the pass
/// ([`Self::report`], [`Self::defer_refusal`], [`reported_findings`]).
pub(crate) struct AllowDrop {
    named: Vec<String>,
    /// What each value of `named` was found to name, in its order.
    marks: std::cell::RefCell<Vec<Mark>>,
    /// The reason `--allow-loss` gave ([`Self::loss`]).
    loss: Option<String>,
    /// The lines that state what the write goes ahead without
    /// ([`Self::state`]), printed by [`Self::settle`].
    stated: std::cell::RefCell<Vec<String>>,
    /// The approved packet `--expect` names, read once at the start of the
    /// run ([`ApprovedPacket::read`]), which both passes compare what the
    /// cut found with ([`expected_packet`]); `None` without `--expect`.
    expect: Option<std::rc::Rc<ApprovedPacket>>,
    /// Whether [`Self::settle`] holds the stated lines for the comparison
    /// with the packet to print ([`Self::emit_stated`]): in the first pass
    /// of a cut with `--expect`, which refuses where what it found is not
    /// the packet's, so no such refusal follows them.
    deferred: bool,
    /// Whether a first-pass refusal over lost lines that `--allow-loss`
    /// alone would let through prints the findings report: with the global
    /// `--json` and no `--allow-loss`, in the first pass only
    /// ([`Self::defer_refusal`]).
    report: bool,
    /// The exit of such a refusal, already told, which the pass returns once
    /// it has printed the findings report ([`reported_findings`]); `None`
    /// while no refusal waits for it.
    refused: std::cell::Cell<Option<Exit>>,
}

/// What one value of `--allow-drop` was found to name ([`AllowDrop`]).
#[derive(Clone, Copy, Default)]
struct Mark {
    /// The value names a drop of the write: it is used.
    used: bool,
    /// The value names a member whose lines the write lost
    /// ([`AllowDrop::mark_merged`]), which the refusal of an unused value
    /// says.
    merged: bool,
}

impl AllowDrop {
    pub(crate) fn new(named: Vec<String>, loss: Option<String>) -> Self {
        let marks = std::cell::RefCell::new(vec![Mark::default(); named.len()]);
        Self {
            named,
            marks,
            loss,
            stated: std::cell::RefCell::default(),
            expect: None,
            deferred: false,
            report: false,
            refused: std::cell::Cell::new(None),
        }
    }

    /// The same values and reason, which print the findings report where
    /// `report` ([`Self::report`]): the global `--json` without
    /// `--allow-loss`.
    fn reporting(self, report: bool) -> Self {
        Self { report, ..self }
    }

    /// The same values and reason, bounded by `packet`, the approved packet
    /// `--expect` names ([`Self::expect`]).
    fn expecting(self, packet: ApprovedPacket) -> Self {
        Self {
            expect: Some(std::rc::Rc::new(packet)),
            ..self
        }
    }

    /// The same values, reason and packet, none of them asked yet: each
    /// pass of a recording command reads them anew, since a pass marks the
    /// values it asks and [`Self::settle`] prints and drains what it stated
    /// ([`super::release_recording::record_in_two_passes`]). `building` is
    /// whether the pass is the first, which, with a packet, holds the
    /// stated lines for the comparison with it ([`Self::deferred`]), and
    /// alone prints the findings report ([`Self::report`]).
    fn afresh(&self, building: bool) -> Self {
        Self {
            expect: self.expect.clone(),
            deferred: building && self.expect.is_some(),
            report: building && self.report,
            ..Self::new(self.named.clone(), self.loss.clone())
        }
    }

    /// Hold `exit`, a refusal already told, for the findings report, where
    /// this pass prints one ([`Self::report`]): the pass then goes on,
    /// writing nothing, to where the cut event is built, prints the report
    /// there and returns `exit` ([`reported_findings`]). Whether it holds
    /// it; else the caller returns `exit` as ever. The caller asks only for
    /// a refusal that `--allow-loss` alone would lift.
    fn defer_refusal(&self, exit: Exit) -> bool {
        if self.report {
            self.refused.set(Some(exit));
        }
        self.report
    }

    /// The refusal held for the findings report ([`Self::defer_refusal`]).
    const fn refused(&self) -> Option<Exit> {
        self.refused.get()
    }

    /// The approved packet `--expect` names, which what the cut finds must
    /// be exactly ([`expected_packet`]); `None` without `--expect`.
    fn expect(&self) -> Option<&ApprovedPacket> {
        self.expect.as_deref()
    }

    /// The reason `--allow-loss` gave, with which a cut, of a fixed release
    /// branch, a dated release or a series, goes ahead without the lines it
    /// lacks of a member that it merges, recording each as lost; `None`
    /// refuses such a cut.
    fn loss(&self) -> Option<&str> {
        self.loss.as_deref()
    }

    /// Whether a value names what `names` accepts; each such value counts
    /// as used.
    fn names(&self, names: impl Fn(&str) -> bool) -> bool {
        let mut found = false;
        for (value, mark) in self.named.iter().zip(self.marks.borrow_mut().iter_mut()) {
            if names(value) {
                mark.used = true;
                found = true;
            }
        }
        found
    }

    /// Whether a value names `commit`.
    fn commit(&self, commit: &CommitId) -> bool {
        self.names(|value| names_commit(value, commit))
    }

    /// Mark each value that names `commit`, a member whose lines the write
    /// lost, which no value names as a drop: such a value stays unused,
    /// and its refusal names `--allow-loss` ([`Self::settle`]).
    fn mark_merged(&self, commit: &CommitId) {
        for (value, mark) in self.named.iter().zip(self.marks.borrow_mut().iter_mut()) {
            mark.merged |= names_commit(value, commit);
        }
    }

    /// Whether a value names the file `path` of the fix by hand of `adopt`.
    fn file(&self, adopt: &CommitId, path: &str) -> bool {
        self.names(|value| {
            value == path
                || value
                    .split_once(':')
                    .is_some_and(|(commit, file)| file == path && names_commit(commit, adopt))
        })
    }

    /// Whether a value names every drop of `check`, held against `held`:
    /// each member it lacks, each file of a fix by hand it lacks, and the
    /// newest write where this repository does not hold it. Every drop is
    /// asked, so each value that names one counts as used. A member read
    /// against an older write that this repository does not hold is no drop
    /// ([`release::CompositionCheck::unread`]), nor is a member whose drop
    /// needs a member parent of a later write that this repository does not
    /// hold ([`release::CompositionCheck::unproven`]): no value names either,
    /// and the fetch of that commit is the way on. Nor is a file of a fix by
    /// hand whose carriage nothing here reads
    /// ([`release::CompositionCheck::undecided_fixes`]): the subject may
    /// hold that fix, so no value names it, a value that names its path
    /// included, and `--allow-loss` does not let it through either. Nor is
    /// a member whose lines the subject lost
    /// ([`release::CompositionCheck::lost`]): each value that names one is
    /// marked ([`Self::mark_merged`]), and the write goes ahead over it only
    /// where `--allow-loss` gives the reason.
    fn names_every(&self, held: HeldRecords<'_>, check: &release::CompositionCheck) -> bool {
        let every = self.names_every_but_loss(held, check);
        every && (check.lost.is_empty() || self.loss.is_some())
    }

    /// Whether a value names every drop of `check` as [`Self::names_every`]
    /// asks, the reason for lost lines aside: whether `--allow-loss` alone
    /// would let through a write that loses lines, for the findings report
    /// ([`Self::defer_refusal`]).
    fn names_every_but_loss(
        &self,
        held: HeldRecords<'_>,
        check: &release::CompositionCheck,
    ) -> bool {
        let mut every = check.unread.is_empty()
            && check.unproven.is_empty()
            && check.undecided_fixes.is_empty();
        for member in &check.dropped {
            every &= self.commit(&member.commit);
        }
        for lost in &check.lost {
            self.mark_merged(&lost.member.commit);
        }
        for fix in &check.dropped_fixes {
            for file in &fix.files {
                every &= self.file(&fix.commit, &file.path);
            }
        }
        if let Some(write) = held.newest_write().filter(|_| check.absent_write) {
            every &= self.commit(&write.recorded().commit);
        }
        every
    }

    /// Hold `lines`, which state what the write goes ahead without, for
    /// [`Self::settle`] to print.
    fn state(&self, lines: impl IntoIterator<Item = String>) {
        self.stated.borrow_mut().extend(lines);
    }

    /// After a write has asked every gate: the refusal of a write where a
    /// value names nothing that the write drops, exit 3, nothing written and
    /// no stated drop printed, naming `--allow-loss` where such a value names
    /// a member whose lines the write lost; otherwise each stated line
    /// ([`Self::state`]), printed now, or held for the comparison with the
    /// approved packet where [`Self::deferred`], and `None`. While a refusal
    /// waits for the findings report ([`Self::refused`]), no stated line is
    /// printed: the write does not go ahead. A value that names nothing
    /// then means `--allow-loss` alone would not lift that refusal: it is
    /// the exit, already told, with no report, as without `--json`.
    fn settle(&self, repo: &RepoName) -> Option<Exit> {
        let unused: Vec<(String, bool)> = self
            .named
            .iter()
            .zip(self.marks.borrow().iter())
            .filter(|(_, mark)| !mark.used)
            .map(|(value, mark)| (shell_word(value), mark.merged))
            .collect();
        if unused.is_empty() {
            if !self.deferred && self.refused().is_none() {
                self.emit_stated();
            }
            return None;
        }
        if let Some(exit) = self.refused.take() {
            return Some(exit);
        }
        let lost: Vec<&str> = unused
            .iter()
            .filter(|(_, merged)| *merged)
            .map(|(value, _)| value.as_str())
            .collect();
        let lost = if lost.is_empty() {
            String::new()
        } else {
            format!(
                ": {} names a member that it merges, whose lost lines `--allow-loss <reason>` \
                 records as lost",
                lost.join(", ")
            )
        };
        let unused: Vec<&str> = unused.iter().map(|(value, _)| value.as_str()).collect();
        println!(
            "{repo}: refusing: --allow-drop {} names no drop of this write{lost}; nothing was \
             written",
            unused.join(", ")
        );
        Some(Exit::Incomplete)
    }

    /// Print each stated line that [`Self::settle`] has not printed yet:
    /// those it held for the comparison with the approved packet, once
    /// what the cut found matched it ([`expected_packet`]).
    fn emit_stated(&self) {
        for line in self.stated.borrow_mut().drain(..) {
            println!("{line}");
        }
    }
}

/// Whether `value` names `commit`: one begins with the other, and `value`
/// gives at least as much of it as its short form does.
fn names_commit(value: &str, commit: &CommitId) -> bool {
    let commit = commit.as_str();
    !value.is_empty()
        && !commit.is_empty()
        && value.len() >= commit.len().min(12)
        && (commit.starts_with(value) || value.starts_with(commit))
}

/// The line that gives the `--allow-drop` of each drop that `drops` names
/// ([`drop_names`]), each quoted for the shell: `  name each drop:
/// --allow-drop X --allow-drop Y`.
fn drop_flags_line(drops: &[String]) -> String {
    let flags: Vec<String> = drops
        .iter()
        .map(|drop| format!("--allow-drop {}", shell_word(drop)))
        .collect();
    format!("  name each drop: {}", flags.join(" "))
}

/// The name of each drop of `check`, held against `held`, as `--allow-drop`
/// takes it ([`AllowDrop`]): each member's commit, short, each file of a
/// fix by hand once, by its path, then the newest write's commit, short,
/// where this repository does not hold it.
fn drop_names(held: HeldRecords<'_>, check: &release::CompositionCheck) -> Vec<String> {
    let mut names: Vec<String> = check
        .dropped
        .iter()
        .map(|member| member.commit.short().to_owned())
        .collect();
    for file in check.dropped_fixes.iter().flat_map(|fix| &fix.files) {
        if !names.contains(&file.path) {
            names.push(file.path.clone());
        }
    }
    if let Some(write) = held.newest_write().filter(|_| check.absent_write) {
        names.push(write.recorded().commit.short().to_owned());
    }
    names
}

/// Plan or cut a release ([`ReleaseInvocation`]).
///
/// A plan writes nothing and takes no lock. A cut, `cut --at`, a fixed
/// branch's record of its publish remote's commit and `cut --corrects` run
/// as two passes of one body ([`record_in_two_passes`]): the first, under the
/// fork's lock, reads, runs every check, stages the write and makes its local
/// root; the lock is let go for the push of that root; the second takes the
/// lock again, reads the repository and the ledger as they are then, runs
/// every check again against the same write, and only where each answer is
/// the first pass's, and the landing's compare-and-swap holds, makes the
/// write visible, moves its bookmark and appends its events. The network
/// answers are asked once, before either pass.
#[allow(
    clippy::too_many_lines,
    reason = "cutting is one ordered transaction whose candidate, audits, composition gate, publication, and ledger event must stay together"
)]
pub(crate) fn run_release(
    fork: &Fork<'_>,
    extra_consumers: &[&std::path::Path],
    invocation: &ReleaseInvocation,
    bound: Bound<'_>,
) -> anyhow::Result<Exit> {
    let repo = &fork.name;
    let entry = fork.entry;
    let path = &fork.checkout.path;
    let mut locals = extra_consumers
        .iter()
        .map(|path| path.to_path_buf())
        .collect::<Vec<_>>();
    locals.sort();
    locals.dedup();
    let forge = CliForge;
    let cache_root = knives::forge_cache::cache_root();
    let heads = knives::consumer_pins::ConsumerHeadMemo::default();
    let scheme = entry.release_scheme();
    let RequestedCut {
        name: cut_name,
        allow_drop,
        expect,
        at,
        corrects,
        historical,
        new_base: new_base_input,
        json,
    } = match requested_cut(invocation, &scheme, entry) {
        Ok(request) => request,
        Err(exit) => return Ok(exit),
    };
    // The approved packet is read once, before anything else, and both
    // passes compare with that one reading: a packet that changes under the
    // command does not change its decision.
    let allow_drop = match (expect, cut_name.as_deref()) {
        (Some(file), Some(name)) => match expecting(repo, name, allow_drop, file) {
            Ok(allow_drop) => allow_drop,
            Err(exit) => return Ok(exit),
        },
        _ => allow_drop,
    };
    // With `--json` and no `--allow-loss`, a first-pass refusal over lost
    // lines that a reason alone would lift prints the findings report, the
    // one object on standard output; every line the cut says goes to
    // standard error ([`reported_findings`]).
    let report = json && cut_name.is_some() && allow_drop.loss().is_none();
    let _human_to_stderr = report.then(knives::output::human_to_stderr);
    let allow_drop = allow_drop.reporting(report);
    let consumers = release::ConsumerInputs {
        slugs: &entry.consumers,
        locals: &locals,
        forge: &forge,
        cache_root: cache_root.as_deref(),
        heads: &heads,
    };
    let fetched = release::fetch(fork, bound.registry, &consumers);
    // A plan writes nothing, so it takes no lock.
    let Some(name) = cut_name else {
        let opened = knives::jj::Repo::open(path)?;
        let (worst, _, _) = release_plan_exit(fork, &fetched, &consumers, &opened)?;
        return Ok(worst);
    };
    // A cut writes, so each pass takes its fork's lock, once the network has
    // answered, and reads the repository and the ledger it decides from
    // under it ([`release::Fetched::plan`]).
    record_in_two_passes::<Option<StagedCut>>(fork, bound.registry, "cut", |recording| {
        let allow_drop = allow_drop.afresh(matches!(recording.pass(), Pass::Build));
        let lock = recording.lock();
        let opened = knives::jj::Repo::open(path)?;
        // The ledger the plan read, a fixed branch's writes in the order of
        // their history, so a release recorded after a newer write that
        // descends from it is never read as the newest write or the previous
        // cut ([`release::Fetched::plan`]).
        let (mut worst, pins, mut ledger) = release_plan_exit(fork, &fetched, &consumers, &opened)?;
        if worst == Exit::Incomplete {
            return Ok(worst);
        }
        let fixed_branch = matches!(scheme, ReleaseScheme::Fixed(_));
        // A release cut outside knives is recorded, never composed: no orphan
        // gate, no candidate, no reap.
        if let Some(at) = at
            && !fixed_branch
        {
            return Ok(
                match record_hand_cut(
                    (fork, &opened, lock),
                    (&name, at, &allow_drop),
                    (bound, recording),
                )? {
                    Ok(own) => own,
                    Err(exit) => worst.worst(exit),
                },
            );
        }
        let trunk_name = entry.trunk_ref();
        let trunk = opened.resolve_commit(&trunk_name)?;
        // A record moves nothing, so `--at` strands nothing.
        let orphaned = match at {
            Some(_) => None,
            None => check_orphan_commits_before_cut(&opened, fork)?,
        };
        if let Some(orphaned) = &orphaned
            && let Some(exit) = report_orphaned_cut(repo, orphaned, &allow_drop)
        {
            return Ok(exit);
        }
        let tips = opened.bookmark_tips()?;
        // A fixed branch's newest recorded write that its publish remote's
        // commit does not hold, with how this clone's operation log holds
        // it ([`unpushed_newest`]). Where this clone holds it only as
        // another clone's import that it never kept visible, the cut reads
        // it as a write this clone does not hold, as a clone without it
        // reads it: the gate refuses the cut as held against an absent
        // newest write ([`release::CompositionCheck::absent_write`]), and
        // `--allow-drop` naming it records the cut not held against it.
        // Every read of the cut below, its audit's among them, takes it so
        // ([`knives::jj::Repo::concealing`]); no other command does. A
        // correction reads that write itself ([`correction`]).
        let newest_unpushed = if fixed_branch && corrects.is_none() {
            unpushed_newest(&opened, (&ledger, &name), (entry, &tips))?
        } else {
            None
        };
        let concealed = newest_unpushed
            .as_ref()
            .filter(|(_, evidence)| *evidence == LocalAbandonment::NeverVisible)
            .map(|(write, _)| &write.commit);
        let opened = match concealed {
            Some(commit) => opened.concealing(commit)?,
            None => opened,
        };
        // A fixed branch's `--at REV` records REV, a commit its publish
        // remote holds, as the composition in hand: the block below records
        // it as it records the publish remote's own commit.
        let previous = match at {
            Some(at) => match fixed_record_at(repo, (&opened, entry, &tips), (&name, at))? {
                Ok(held) => Some(held),
                Err(exit) => return Ok(exit),
            },
            None => previous_release_for_cut(entry, &tips),
        };
        let previous_commit = previous.as_ref().map(|(_, commit)| commit.clone());
        // A dated cut takes a name that sorts after the newest release in the
        // series' one order: the reap that follows every dated cut keeps only
        // the newest name, so any other name would be created and taken
        // straight back as superseded in the same command, reported as a
        // success that left nothing behind.
        if let Some((previous_ref, _)) = &previous
            && matches!(scheme, ReleaseScheme::Dated | ReleaseScheme::Series(_))
            && scheme.cut_key(&name) <= scheme.cut_key(previous_ref.branch().as_str())
        {
            println!(
                "{repo}: refusing to cut {name}: {} is the newest release, so a dated cut takes a name that sorts after it (the reap after a cut keeps only the newest name)",
                inline_human_text(previous_ref.branch().as_str())
            );
            return Ok(Exit::Incomplete);
        }
        // `--corrects` withdraws a recorded write the publish remote never
        // held, with each earlier write below it that the correction can
        // withdraw too ([`correction`]). Every read below reads the
        // ledger with the withdrawals in it; they are written only with the
        // record that follows them.
        let Correction {
            withdrawals,
            supersessions: correction_supersessions,
        } = match corrects {
            Some(corrects) => match correction(
                (repo, &opened, entry, &tips),
                (&name, corrects, at.is_some()),
                (&ledger, previous.as_ref()),
            )? {
                Ok(correction) => {
                    ledger.extend(correction.withdrawals.iter().map(Withdrawal::entry));
                    correction
                }
                Err(exit) => return Ok(exit),
            },
            None => Correction::default(),
        };
        // A fixed branch's `--at` of a published release that a newer
        // recorded write descends from, or whose own record is an edit or an
        // `adopt`, which is no cut event, records a release the ledger missed,
        // read against the ledger as it stood after the write it follows
        // ([`missed_release`]): every read below reads that ledger.
        let missed = match (&previous, at) {
            (Some((_, commit)), Some(_)) if fixed_branch => {
                match missed_release(repo, (&opened, &mut ledger), (&name, commit))? {
                    Ok(missed) => missed,
                    Err(exit) => return Ok(exit),
                }
            }
            _ => None,
        };
        // A cut is a new name for the composition in hand, never a recomputation:
        // with a previous release its parents are carried verbatim — nothing joins,
        // nothing advances, and a branch enters through `release include`. Only the
        // first cut has no composition to carry, so it starts from every branch: a
        // release is a flat merge of feature and fix branches, and the upstream
        // base is never a direct parent — it is reachable through every member.
        // An earlier write of the previous release a fast-forward push gave it
        // is no member, so the cut carries every parent but those.
        let previous_published = previous.as_ref().and_then(|(reference, _)| {
            tips.get(&BookmarkRef::Remote {
                branch: reference.branch().clone(),
                remote: RemoteName::new(entry.publish_remote()),
            })
        });
        let mut previous_writes = match &previous {
            Some((reference, _)) => EarlierWrites::read(
                &opened,
                reference.branch().as_str(),
                &ledger,
                previous_published,
            )?,
            None => EarlierWrites::default(),
        };
        // A fixed branch's record of the composition in hand takes one
        // route, chosen here once ([`FixedRoute`]): explicit historical
        // evidence, checked first ([`checked_historical`]); a published
        // release of plain commits on a recorded write, merges among them or
        // not, recorded as a cut whose carrier is that write, a release
        // published and never recorded among them, or writes none of which
        // holds the others below it, refusing it first ([`plain_release`]);
        // or an ordinary record.
        let route = match (historical, &previous) {
            (Some(evidence), Some((_, commit))) => {
                let Some(checked) = checked_historical(
                    (repo, &opened, entry),
                    (&ledger, &previous_writes),
                    (&name, commit, evidence),
                    &allow_drop,
                )?
                else {
                    return Ok(Exit::Incomplete);
                };
                FixedRoute::Historical(checked)
            }
            // Evidence comes only with a fixed branch's `--at`
            // ([`requested_cut`]), which reads a composition in hand
            // ([`fixed_record_at`]); evidence with none to check is refused,
            // never dropped for an ordinary record.
            (Some(_), None) => {
                println!(
                    "{repo}: refusing to cut {name}: --predecessor, --member and --tree are \
                     evidence of a composition in hand, and this cut reads none; nothing was \
                     written"
                );
                return Ok(Exit::Incomplete);
            }
            (None, Some((_, commit))) if fixed_branch => {
                match plain_release(repo, (&opened, &ledger), (&name, commit), &previous_writes)? {
                    Ok(Some(plain)) => FixedRoute::Plain(plain),
                    Ok(None) => FixedRoute::Ordinary,
                    Err(exit) => return Ok(exit),
                }
            }
            (None, _) => FixedRoute::Ordinary,
        };
        // A cut built over a release that carries a change knives did not
        // write or adopt would carry it forward under a new name, after which
        // it reads as recorded; so the tree decides before any audit does,
        // and the cut refuses whatever the audit's rows would say. The rows
        // name a release that is recorded as one; one knives could not check
        // is cut, says so, and its event carries the mark; so is one the
        // ledger records no write of, and its rows say nothing measured it.
        // A release of plain commits is none of these: its record measures
        // the change of its commits over the write they are on, whole, and
        // holds it as a fix by hand.
        let (carried_from, unchecked) = match (&previous, &route) {
            (Some(_), FixedRoute::Plain(_)) => (release::CarriedFrom::Recorded, String::new()),
            (Some((reference, commit)), _) => {
                let in_hand = release::InHand {
                    repo: &opened,
                    ledger: &ledger,
                    name: reference.branch().as_str(),
                    commit,
                    writes: &previous_writes,
                    published: previous_published,
                };
                let standing = release::in_hand_write(&in_hand)?;
                if let Some(refusal) = release::in_hand_refusal(&in_hand, &standing, entry)? {
                    println!("{repo}: refusing to cut {name}: {refusal}");
                    println!("{repo}: cut discarded; nothing was written at all.");
                    return Ok(Exit::Incomplete);
                }
                let from = match &standing {
                    release::InHandWrite::Recorded => release::CarriedFrom::Recorded,
                    release::InHandWrite::Unchecked(_) => release::CarriedFrom::Unchecked,
                    release::InHandWrite::NoRecord => release::CarriedFrom::Unledgered,
                    // `in_hand_refusal` refuses every unrecorded release, so
                    // the refusal above has returned before this match.
                    release::InHandWrite::Unrecorded { .. } => anyhow::bail!(
                        "{repo}: the in-hand refusal returns first for an unrecorded release, \
                         yet the cut of {name} reached its carried rows over one; this is a bug"
                    ),
                };
                match &route {
                    FixedRoute::Historical(_) => (release::CarriedFrom::Recorded, String::new()),
                    FixedRoute::Ordinary | FixedRoute::Plain(_) => {
                        (from, announce_unchecked(repo, &in_hand, &standing))
                    }
                }
            }
            (None, _) => (release::CarriedFrom::Unledgered, String::new()),
        };
        // A record on a new upstream base ends the old chain where it was
        // published, whether or not an event records that release: each
        // parent of the composition in hand that holds the branch's newest
        // recorded write and that a `record: published` note of the branch
        // names is the old chain's end, held as an earlier write, so it
        // is a carrier and no member ([`old_chain_ends`]). The record names
        // each such end ([`NewBaseRecord::ends`]), and the proof its event
        // links answers for what became of their changes, as for every
        // earlier change. Every other route reads the recorded writes alone.
        let old_chain = match (&new_base_input, &previous) {
            (Some(_), Some((reference, commit))) if fixed_branch => {
                let found = old_chain_ends(
                    &opened,
                    (&ledger, reference.branch().as_str(), entry),
                    (commit, &trunk),
                    &previous_writes,
                )?;
                previous_writes.hold_old_chain_ends(&found.ends);
                found
            }
            _ => OldChainEnds::default(),
        };
        let (previous_carriers, previous_members) = match &previous {
            Some((_, commit)) => {
                previous_writes.partition(&opened.parent_commits(commit.as_str())?)
            }
            None => (Vec::new(), Vec::new()),
        };
        let (carried, audit_base) = if let Some((_, previous)) = &previous {
            let carried = release::parent_sources(&opened, entry, &scheme, &previous_members)?;
            // The base the members of the release in hand are read from, the
            // one base that every reader of them reads.
            (carried, release::members_base(&opened, previous, &trunk)?)
        } else {
            // The first cut of a series composes only that series' branches:
            // a branch on another series' base would carry that base in.
            let (carried, unfit) = series_members(
                &opened,
                entry,
                carried_branches(&opened, entry.trunk(), &scheme)?,
            )?;
            if !unfit.is_empty() {
                // Each line names a bookmark read from the repository.
                for line in &unfit {
                    println!("{repo}: {}", inline_human_text(line));
                }
                println!(
                    "{repo}: refusing the first cut of the {}: rebase each branch above onto \
                     one series' base, or remove its bookmark",
                    entry.series_label()
                );
                return Ok(Exit::Incomplete);
            }
            if carried.is_empty() {
                println!(
                    "{repo}: no branches to cut; a release is a flat merge of feature \
                     and fix branches, and the {} has none",
                    entry.series_label()
                );
                return Ok(Exit::Incomplete);
            }
            // The first cut composes every branch with no include to gate it,
            // so the gate include applies runs here: a branch whose history
            // carries a merge would make the cut carry everything that merge
            // carried, and the plan would report it the moment it existed.
            if refuse_stacked_first_cut(repo, &opened, entry, &carried)? {
                return Ok(Exit::Incomplete);
            }
            // The first cut's base is its members' fork point with the
            // trunk, not the trunk tip, which has every commit upstream
            // landed since the fork; the audit reads each member from its
            // own fork point.
            let member_tips: Vec<knives::ids::CommitId> =
                carried.iter().map(|(_, tip)| tip.clone()).collect();
            let base = opened.fork_point_of(&member_tips, &trunk)?;
            (carried, base)
        };
        let request = release::Cut::from_carried(name.clone(), &carried);
        // A release of plain commits is recorded as it is, never made again,
        // and neither is its record, whose commit merges no member: neither
        // has a member parent to build a candidate on.
        let candidate = if matches!(route, FixedRoute::Plain(_)) || request.parents.is_empty() {
            None
        } else {
            Some(release::candidate_cut(
                path,
                &request,
                previous_commit
                    .as_ref()
                    .map(|previous| (previous, previous_carriers.as_slice())),
            )?)
        };
        // The orphan gate protects unreachable commits; this protects the
        // composition itself. The ledger's events are the only record of a
        // parent set that survives the bookmark moving, so every subject is
        // held against the previous cut's event and the newest recorded write
        // of the newest release the ledger records before anything is
        // recorded or published. Each fix by hand that the series holds, an
        // `adopt` of any of its releases, is held file by file, each file
        // against its reference, the newest recorded write that holds it with
        // no conflict, where that reference still holds the fix, by the
        // candidate's own tree.
        // What this repository cannot read is never held to less: a newest
        // write it lacks refuses the cut, and a fix it cannot measure is
        // held, at each file that its adopt event can name, to what that
        // file's reference holds.
        let (mut baseline, fixes) =
            CompositionGate::read_baseline((&opened, entry), (&ledger, &tips), None)?;
        // The record of a release the ledger missed reads each member
        // against the newest recorded write that lists it among the writes
        // in that release's own history, never a later one. A drop is read
        // from that release's own members and from every write recorded
        // before it, whatever writes its history holds
        // ([`CompositionBaseline::left_out`]).
        if missed.is_some()
            && let Some(commit) = &previous_commit
        {
            baseline.read_against_history_of(&opened, commit)?;
        }
        // A record that starts a new upstream base is held to no record of
        // the old chain: its members are the composition in hand's own, and
        // the proof its event links, not this gate, answers for what became
        // of every earlier change ([`checked_new_base`]). The baseline read
        // above says whether the release really stands on a newer upstream
        // commit, and what the record states; then it is set aside, so the
        // gate holds no recorded member and reads none
        // ([`recorded_composition_check`]).
        let new_base = match new_base_input {
            Some(input) => {
                let Some(record) = checked_new_base(
                    (repo, &opened),
                    (&name, previous_commit.as_ref(), previous_published),
                    (&baseline, &trunk, matches!(route, FixedRoute::Ordinary)),
                    (&previous_members, &previous_carriers, &old_chain, input),
                )?
                else {
                    return Ok(Exit::Incomplete);
                };
                baseline = CompositionBaseline::read(&[], entry, None);
                Some(record)
            }
            None => None,
        };
        let mut member_pins = knives::release_pins::Pins::of_baseline(&baseline);
        if let FixedRoute::Historical(historical) = &route {
            member_pins.pending(&historical.predecessor, &historical.members);
        }
        // The members of the release being checked, by the rule of the
        // members of the release in hand, read at its base, which the drop
        // rule reads alone ([`release::CompositionDelta::members`]): the
        // member parents of the composition in hand (the subject's) and each
        // member its record keeps through its carrier; for the published
        // commit or the `--at` REV that no event records yet, each member
        // that its carriers list and that is not still removed. A release of
        // plain commits that this cut records merges no member: its members
        // are its carrier's, the recorded write the plain commits are on
        // ([`plain_release`]), never a plain commit. A first cut's are its
        // own parents.
        // A record on a new upstream base keeps no member of the old chain
        // through a carrier: the release is made of its own member parents,
        // which the gate then reads as a first cut's ([`checked_new_base`]).
        let in_hand_reading = previous
            .as_ref()
            .filter(|_| new_base.is_none())
            .map(|(reference, commit)| {
                let release = (ledger.as_slice(), reference.branch().as_str());
                let read = route.plain().map_or(commit, |plain| &plain.carrier);
                read_release_in_hand(
                    &opened,
                    release,
                    (&previous_writes, read),
                    Some(&audit_base),
                )
            })
            .transpose()?;
        let gate = CompositionGate {
            baseline,
            pins: member_pins,
            record: None,
            in_hand: previous.as_ref().map(|(reference, commit)| {
                let release = if fixed_branch {
                    name.as_str()
                } else {
                    reference.branch().as_str()
                };
                (release, commit)
            }),
            opened: &opened,
            concealed,
            entry,
            lock,
            ledger: &ledger,
            path,
            parents: &request.parents,
            members: in_hand_reading
                .as_ref()
                .map_or(&request.parents, |reading| &reading.members),
            base: &audit_base,
            trunk: &trunk,
            tips: &tips,
            fixes,
        };
        // A cut is audited against the release it duplicates: a member's
        // lines that release already lacked are carried forward, and the
        // drift is measured from it. Each member is read from its own fork
        // point with the upstream trunk. A release in hand that no knives
        // write or adopt measured is no record of what its members hold, so
        // where the newest recorded write is another commit, each member is
        // read against the newest recorded write that lists it instead, as a
        // fixed branch's published commit is: a line of a member that no
        // write recorded, or that write did not already lack, is missing.
        // That reading never checks less than one against the release in
        // hand itself, which lacks every line it lacks. Where this
        // repository does not hold the newest write, nothing here answers
        // for a line of its members that the release in hand lacks: nothing
        // is carried forward for them, so a waiver of the absent write never
        // waives a member's lost line.
        let newest_elsewhere = matches!(carried_from, release::CarriedFrom::Unchecked)
            .then(|| {
                gate.baseline
                    .newest_write
                    .as_ref()
                    .filter(|write| previous_commit.as_ref() != Some(&write.commit))
            })
            .flatten();
        let followed_in_hand =
            newest_elsewhere.filter(|write| opened.resolve_commit(write.commit.as_str()).is_ok());
        let carried_from = if followed_in_hand.is_some() {
            release::CarriedFrom::NewestWrite
        } else {
            carried_from
        };
        let releases = release::known_releases(&ledger, entry, &tips);
        let context = release::AuditContext {
            previous: followed_in_hand
                .map(|write| &write.commit)
                .or(previous_commit.as_ref()),
            forward_members: newest_elsewhere.is_some().then_some(&gate.baseline),
            pins: &gate.pins,
            upstream_trunk: &trunk,
            trunk_parents: &[],
            trunk_parent_base: None,
            drift_trunk: &audit_base,
            drift_from: previous_commit
                .as_ref()
                .map(|previous| (previous, release::DriftBase::PreviousRelease)),
            releases: &releases,
            concealed,
        };
        // A cut names a composition consumers can pin. When the publish remote
        // already holds the previous cut with exactly this tree on exactly these
        // parents, a new name ships nothing and only burns a dated name and a
        // re-pin nobody asked for. The comparison is against the published copy:
        // the candidate is a duplicate of the in-hand previous release, so their
        // trees and parents always match locally.
        //
        // Two exceptions: a previous release every consumer pins by revision,
        // and a published one (a tag or a `record:` note names its commit).
        // `include`, `drop`, `advance` and `rebase` all refuse to edit either —
        // the edit would reach nobody, or move what was published — and send
        // the operator here. A verbatim cut under a new dated name is then the
        // only editable composition, so it is allowed and says why; the edits
        // and the re-pin follow it. The name has to be genuinely new: a fixed
        // branch has no other name to take (a dated name that does not sort
        // after the previous cut was refused above).
        //
        // A fixed branch has one name, so its cut records what is published.
        // Where the composition in hand is the publish remote's commit, a cut
        // would make that commit's tree on its parents, its earlier writes left
        // out (the candidate is the composition in hand, its carriers left
        // out), so the cut records that commit and never builds another.
        // `--at` names the commit it records, one the publish remote holds.
        if let Some((previous_ref, previous_tip)) = &previous {
            let publish_remote = entry.publish_remote();
            let remote_tip = tips.get(&BookmarkRef::Remote {
                branch: previous_ref.branch().clone(),
                remote: RemoteName::new(publish_remote),
            });
            let published = if at.is_some() {
                Some(previous_tip)
            } else {
                remote_tip
            };
            // The previous release is a name read from the repository, and
            // the evidence names a tag on it.
            let shown_previous = inline_human_text(previous_ref.branch().as_str());
            if let Some(published) = published
                && fixed_branch
                && (published == previous_tip
                    || match &candidate {
                        Some(candidate) => candidate.matches(published.as_str())?,
                        None => false,
                    })
            {
                // The previous cut records the publish remote's commit: a
                // cut of it has nothing to record. `--at` of an older commit
                // that the previous cut records is refused below.
                if remote_tip == Some(published)
                    && gate
                        .baseline
                        .previous_cut
                        .as_ref()
                        .is_some_and(|recorded| recorded.commit == *published)
                {
                    println!(
                        "{repo}: refusing to cut {name}: identical to {shown_previous}@{publish_remote} ({}); nothing to cut",
                        published.short()
                    );
                    return Ok(Exit::Incomplete);
                }
                // The newest recorded write this repository holds: the
                // release the published commit follows.
                let followed = gate
                    .baseline
                    .newest_write
                    .as_ref()
                    .filter(|write| opened.resolve_commit(write.commit.as_str()).is_ok());
                // `--at` records a release that no cut event records. One
                // that a cut records and a newer recorded write descends
                // from is refused with that write ([`missed_release`]); what
                // is left here is one that a cut records and no newer write
                // descends from, such as the branch's newest recorded write.
                // An edit or an `adopt` at REV is no cut event: that release
                // is read against the write before it ([`missed_release`]).
                if at.is_some()
                    && knives::release_model::recorded_writes(&ledger, &name).any(|write| {
                        write.kind == RecordedWriteKind::Cut
                            && names_commit(write.commit.as_str(), published)
                    })
                {
                    let standing = followed
                        .filter(|newest| names_commit(newest.commit.as_str(), published))
                        .map_or_else(String::new, |newest| {
                            format!(
                                "it is {}'s newest recorded write ({}), and ",
                                inline_human_text(&name),
                                inline_human_text(newest.commit.short())
                            )
                        });
                    println!(
                        "{repo}: refusing to cut {name} --at {}: {standing}a cut of it is already \
                         recorded; nothing was written",
                        published.short()
                    );
                    return Ok(Exit::Incomplete);
                }
                // A newest write that the publish remote never held and that
                // this clone abandoned is one that `--corrects` withdraws. One
                // that this clone holds only as an import it never kept
                // visible is read above as a write it does not hold, which
                // the gate below refuses; a visible one, or one whose
                // history the walk could not read to its end, is held, and
                // the gate below says to move the release to it.
                let remote_commit = remote_tip.unwrap_or(published);
                if let Some(unpushed) =
                    unpushed_newest_write(&opened, (&ledger, &name), remote_commit)?
                {
                    // The read above answers for that same write.
                    let evidence = match &newest_unpushed {
                        Some((read, evidence)) if read.commit == unpushed.commit => *evidence,
                        _ => opened.local_abandonment(&unpushed.commit)?,
                    };
                    if evidence == LocalAbandonment::Abandoned {
                        let at = if at.is_some() {
                            format!(" --at {}", published.short())
                        } else {
                            String::new()
                        };
                        println!(
                            "{repo}: refusing to cut {name}: its newest write, {}, is abandoned and \
                             not in {shown_previous}@{publish_remote} ({})'s history, so the publish \
                             remote never held it; `knives release cut --corrects {}{at}` withdraws \
                             it and records {} in its place; nothing was written",
                            inline_human_text(&release::described_write(&unpushed)),
                            remote_commit.short(),
                            shell_word(unpushed.commit.short()),
                            published.short()
                        );
                        return Ok(Exit::Incomplete);
                    }
                }
                let parents = opened.parent_commits(published.as_str())?;
                // A release of plain commits carries the write they are on,
                // its own parent only where it is the one commit on it. An
                // ordinary record with no carrier refuses each parent that
                // no event records ([`refuse_unknown_release_parents`]); a
                // historical record's checked evidence names each parent's
                // role.
                let carriers = match &route {
                    FixedRoute::Plain(plain) => vec![plain.carrier.clone()],
                    FixedRoute::Historical(_) => previous_writes.carriers(&parents),
                    FixedRoute::Ordinary => {
                        let carriers = previous_writes.carriers(&parents);
                        if carriers.is_empty()
                            && refuse_unknown_release_parents(
                                (repo, &opened),
                                (&name, published),
                                (&parents, &previous_writes),
                            )?
                        {
                            return Ok(Exit::Incomplete);
                        }
                        carriers
                    }
                };
                // The published commit is read against the recorded writes
                // before it, never against itself: a line of a member that it
                // lacks is carried forward only where the newest recorded
                // write that lists the member lacked the line too, whichever
                // write the commit follows. A member that no write lists
                // carries nothing forward, as `cut --at` carries nothing; nor
                // does a member of the newest write where this repository
                // does not hold that write, which the gate refuses. Where it
                // does not hold an older write that lists a member, only the
                // stand-in rule or a later published write of its name
                // ([`release::member_reference`]) reads past it: otherwise
                // the member is unread. A release of plain
                // commits merges no member: the gate alone holds it to the
                // members of the write they are on, and its whole change over
                // that write is the fix by hand its record holds, so no drift
                // is read.
                let drift_carrier = drift_carrier(&opened, &carriers, &old_chain.ends)?;
                let committed = CommittedCut {
                    commit: published,
                    parents: &parents,
                    members: if matches!(route, FixedRoute::Plain(_)) {
                        &[]
                    } else {
                        &carried
                    },
                    context: release::AuditContext {
                        previous: followed.map(|write| &write.commit),
                        forward_members: Some(&gate.baseline),
                        // The drift is the published commit's own change
                        // over the release it was made on, never over
                        // itself: a file no member explains is named. That
                        // release is the first carrier, or on a record on a
                        // new upstream base the old chain's end that holds
                        // every other carrier ([`drift_carrier`]). Such a
                        // record reads it too: its own members, which stand
                        // on that base, explain every file upstream changed
                        // between the two bases, and a file none of them
                        // explains is a change by hand there as anywhere
                        // else.
                        drift_from: drift_carrier
                            .or_else(|| followed.map(|write| &write.commit))
                            .filter(|_| !matches!(route, FixedRoute::Plain(_)))
                            .map(|from| (from, release::DriftBase::PreviousRelease)),
                        ..context
                    },
                    carried_from: release::CarriedFrom::NewestWrite,
                };
                let checked = match checked_committed_cut(
                    repo,
                    &committed,
                    (&gate, &allow_drop),
                    route.historical(),
                )? {
                    Ok(checked) => checked,
                    Err(exit) => return Ok(exit),
                };
                let (audit, check) = (&checked.audit, &checked.check);
                // Every recorded member the gate found the commit carries
                // stays one, however it carries it, and so does each one whose
                // lines it lost that `--allow-loss` recorded, and each one whose
                // lost line `--allow-drop` waived and that the commit's history
                // holds, but a drop for the release being checked
                // ([`release::CompositionCheck::removed`], [`kept_members`]).
                let mut kept = kept_members(&opened, check, std::slice::from_ref(published))?;
                // A plain record continues its carrier's current membership.
                // The gate still checks older tips, but recording a superseded
                // tip as a member would revive it at every later plain cut.
                let mut loss_references = if matches!(route, FixedRoute::Plain(_))
                    && in_hand_reading
                        .as_ref()
                        .is_some_and(|reading| reading.inherited_predecessor.is_some())
                {
                    let references =
                        knives::release_model::superseded_tips(&opened, &kept, gate.members)?;
                    kept.retain(|member| !references.contains(member));
                    references
                } else {
                    Vec::new()
                };
                release::append_supersession_losses(
                    &mut loss_references,
                    checked.lost.iter().chain(&check.lost),
                );
                let completed = CompletedCut {
                    name: &name,
                    request: &request,
                    created: published,
                    carriers: &carriers,
                    audit,
                    scheme: &scheme,
                    held: gate.held(),
                    check,
                    stated_drop: None,
                    lost: &checked.lost,
                    loss: allow_drop.loss(),
                    kept_members: &kept,
                    loss_references: &loss_references,
                    // Recorded as published, not written: knives unioned nothing.
                    unions: &[],
                    unchecked: &unchecked,
                    composition: None,
                    plain: route.plain(),
                    historical: route.historical().map(|record| &record.evidence),
                    unread_drops: route
                        .historical()
                        .map_or(&[][..], |record| record.unread_drops.as_slice()),
                    inherited_predecessor: in_hand_reading
                        .as_ref()
                        .and_then(|reading| reading.inherited_predecessor.as_ref()),
                    new_base: new_base.as_ref(),
                };
                // Each withdrawal's line names each member of the write it
                // withdraws that the published commit does not carry, read
                // against the members the gate itself reads, and with every
                // member the cut event keeps read as carried, so no withdrawal
                // names a member that the cut event then keeps: for a merge,
                // the gate's parents and each kept member, each once, and the
                // members of the release in hand at the base. Every one is read
                // before the first is written. A release of plain commits
                // merges the members its record keeps, never its first plain
                // commit ([`Withdrawal::drops`]).
                let carried: Vec<CommitId>;
                let (parents, members) = if matches!(route, FixedRoute::Plain(_)) {
                    (kept.as_slice(), kept.as_slice())
                } else {
                    let mut each = gate.parents.to_vec();
                    for member in &kept {
                        if !each.contains(member) {
                            each.push(member.clone());
                        }
                    }
                    carried = each;
                    (carried.as_slice(), gate.members)
                };
                let mut withdrawn = Vec::with_capacity(withdrawals.len());
                for withdrawal in &withdrawals {
                    withdrawn.push(withdrawal.drops(&gate, (parents, members))?);
                }
                // Every event is built before anything is written: the
                // withdrawals first, then the cut event, in the order they
                // are appended. This record moves no bookmark and makes no
                // commit, so it stages no operation: the second pass checks
                // the commit and every answer again under the lock, and
                // appends nothing where one changed while the commit's ref
                // was pushed.
                let withdrawal_events: Vec<EventDraft> = withdrawals
                    .iter()
                    .zip(&withdrawn)
                    .map(|(withdrawal, drops)| withdrawal.event(drops))
                    .collect();
                let written = opened.write_facts(published)?;
                let event = cut_event(entry, &opened, &completed, &written)?;
                // With `--expect`, what the record found is compared with
                // the approved packet before anything is written, and again
                // in the second pass ([`expected_packet`]).
                let expected = match expected_packet(
                    (fork, &opened, matches!(recording.pass(), Pass::Build)),
                    &allow_drop,
                    (&completed, &written, &event),
                    false,
                )? {
                    Ok(expected) => expected,
                    Err(exit) => return Ok(exit),
                };
                let verdict = Verdict::default()
                    .fact("the recorded commit", published)
                    .fact("the previous release", &previous)
                    .fact("the publish remote's commit of the branch", &remote_tip)
                    .fact(
                        "the commits the cut strands",
                        &orphaned.as_ref().map(|orphaned| &orphaned.commits),
                    )
                    .fact("the record's audit", audit)
                    .fact("the composition gate", check)
                    .fact(
                        "the same-name supersessions",
                        &(&audit.supersessions, &check.supersessions),
                    )
                    .fact(
                        "the correction's same-name supersessions",
                        &correction_supersessions,
                    )
                    .fact("the withdrawals", &withdrawal_events)
                    .fact("the cut event", &event)
                    .fact("the new upstream base", &new_base)
                    .fact("the exit", &completed.exit());
                let verdict = if let FixedRoute::Historical(historical) = &route {
                    verdict.fact(
                        "the historical publication evidence",
                        &(&historical.publication_tags, &historical.publication_notes),
                    )
                } else {
                    verdict
                };
                let verdict = with_expected(verdict, expected.as_deref());
                if matches!(recording.pass(), Pass::Build) {
                    recording.prepare(Prepared {
                        writes: vec![(Namespace::Cuts, published.clone())],
                        staged: None,
                        verdict,
                        report: Vec::new(),
                        carried: None,
                    });
                    return Ok(Exit::Ok);
                }
                if recording
                    .confirm(&verdict, &release::cut_operation(&name))?
                    .is_none()
                {
                    return Ok(Exit::Incomplete);
                }
                let scribe = scribe_for(fork, bound)?;
                for withdrawal in &withdrawal_events {
                    scribe.record(&withdrawal.draft())?;
                    // The branch and each member's name are read from the
                    // repository.
                    println!("{}: {}", fork.name, inline_human_text(&withdrawal.text));
                }
                scribe.record(&event.draft())?;
                println!(
                    "{}",
                    recorded_published_line(
                        repo,
                        (&name, publish_remote),
                        published,
                        new_base
                            .as_ref()
                            .map_or(gate.baseline.previous_cut.as_ref(), |record| {
                                record.previous_cut.as_ref()
                            })
                    )
                );
                if let Some(record) = &new_base {
                    println!("{}", record.line(repo));
                }
                if let Some(line) = missed
                    .as_ref()
                    .and_then(|missed| missed.line(repo, (&name, published)))
                {
                    println!("{line}");
                }
                if let FixedRoute::Plain(plain) = &route {
                    println!("{}", plain.line(repo, (&name, published)));
                }
                release::report_repeated_headings(path, published);
                if let Some(orphaned) = &orphaned {
                    report_stated_drop(fork, orphaned)?;
                }
                worst = worst.worst(completed.exit());
                return Ok(worst);
            }
            // A fixed branch's cut records the publish remote's commit, never
            // a commit of its own over a composition no knives write measured:
            // one built on that commit, on a rewrite of it or afresh would be
            // cut on its parents with the published commit and its members
            // left out, a commit the remote cannot take as a fast-forward. So
            // it says to push first; the cut then records it. A write knives
            // recorded and that is not pushed yet is cut as main has always
            // cut it: its members are recorded, and the gate holds the rest.
            if fixed_branch
                && remote_tip != Some(previous_tip)
                && !previous_writes.contains(previous_tip)
            {
                let remote = remote_tip.map_or_else(
                    || "names no commit".to_owned(),
                    |remote| format!("is {}", remote.short()),
                );
                println!(
                    "{repo}: refusing to cut {name}: the composition in hand ({}) is no write the \
                     ledger records and not {shown_previous}@{publish_remote}, which {remote}, \
                     and a fixed branch's cut records the published commit, never a commit of \
                     its own; push {shown_previous}, then `knives release cut`, which records \
                     it; nothing was written",
                    previous_tip.short()
                );
                return Ok(Exit::Incomplete);
            }
            if let Some(published) = published
                && !fixed_branch
                && let Some(candidate) = &candidate
                && candidate.matches(published.as_str())?
            {
                let why = verbatim_cut_reason(
                    &opened,
                    (&pins, &scheme, &ledger),
                    (previous_ref, previous_tip, Some(published)),
                )?;
                let Some(why) = why else {
                    println!(
                        "{repo}: refusing to cut {name}: identical to {shown_previous}@{publish_remote} ({}); nothing to cut",
                        published.short()
                    );
                    return Ok(Exit::Incomplete);
                };
                println!(
                    "{repo}: {name} starts identical to {shown_previous}@{publish_remote} ({}); {why}, so this new name is the composition to edit — `include`, `advance`, `drop` or `rebase` it before pushing",
                    published.short()
                );
            }
        }
        // `--corrects` and a fixed branch's `--at` read only a composition in
        // hand that the publish remote holds ([`correction`],
        // [`fixed_record_at`]), which the block above records or refuses; so
        // does a release of plain commits ([`plain_release`]), which builds
        // no candidate.
        anyhow::ensure!(
            withdrawals.is_empty() && at.is_none(),
            "{repo}: --corrects or --at reached the composition of a new cut of {name}; this is a \
             bug"
        );
        let Some(mut candidate) = candidate else {
            println!(
                "{repo}: refusing to cut {name}: the composition in hand merges no member, as the \
                 record of a release of plain commits does, so a new cut has no parent to \
                 compose; nothing was written"
            );
            return Ok(Exit::Incomplete);
        };
        // An audit error or failure simply DROPS the candidate: the merge
        // was never a published operation, so there is nothing to abandon
        // and no crash window that strands one. A file of a fix by hand that
        // the gate holds is the gate's to judge, not the drift check's.
        let mut audit = release::audit_cut(
            path,
            &carried,
            release::CutSubject::Candidate(&mut candidate),
            context,
        )?;
        audit.leave_fixes_to_gate(&gate.fixes);
        if let Some(exit) = report_cut_audit(repo, &audit, (carried_from, context.drift_from), &[])
        {
            return Ok(exit);
        }
        let check = {
            let mut subject = release::CutSubject::Candidate(&mut candidate);
            match recorded_composition_check(repo, &mut subject, (&gate, &allow_drop), Vec::new())?
            {
                Ok(check) => check,
                Err(exit) => return Ok(exit),
            }
        };
        if let Some(exit) = allow_drop.settle(repo) {
            return Ok(exit);
        }
        // The stage rebuilds the audited tree, so the candidate's unions are
        // what ships.
        let unions = candidate.unions().to_vec();
        // What the checks read of the candidate: its parents, its whole tree
        // and its message, never its scratch commit's id.
        let checked = candidate.facts();
        // A fixed branch's cut of a write knives recorded keeps each recorded
        // member it does not merge, as a record does, read against the
        // candidate's own parents ([`kept_members`]).
        let kept = if fixed_branch && previous_commit.is_some() {
            kept_members(&opened, &check, &request.parents)?
        } else {
            Vec::new()
        };
        // A dated or series cut keeps each member whose lines it records as
        // lost, which no member parent of it is and one holds in its
        // history, as a loss reference, never as a member
        // ([`knives::release_model::superseded_tips`]); a fixed branch's cut
        // keeps it in its evidence ([`kept_members`]).
        let mut loss_references = if fixed_branch {
            Vec::new()
        } else {
            knives::release_model::superseded_tips(
                &opened,
                check.lost.iter().map(|lost| &lost.member.commit),
                &request.parents,
            )?
        };
        release::append_supersession_losses(&mut loss_references, &check.lost);
        // With `--expect`, what the cut found is compared with the approved
        // packet, and a refusal's findings are reported, from the candidate
        // this pass built ([`expected_packet`]): before the first pass
        // stages it, as the stage stores objects and an operation, and in
        // the second pass with the parents that pass reads. The candidate is
        // the cut but for its message, which no comparison reads, and the
        // commit, which a cut that builds it does not compare.
        let probe = candidate.facts();
        let probing = CompletedCut {
            name: &name,
            request: &request,
            created: &probe.commit,
            carriers: &[],
            audit: &audit,
            scheme: &scheme,
            held: gate.held(),
            check: &check,
            stated_drop: orphaned.as_ref(),
            lost: &[],
            loss: allow_drop.loss(),
            kept_members: &kept,
            loss_references: &loss_references,
            unions: &unions,
            unchecked: &unchecked,
            composition: None,
            plain: None,
            historical: None,
            unread_drops: &[],
            inherited_predecessor: in_hand_reading
                .as_ref()
                .and_then(|reading| reading.inherited_predecessor.as_ref()),
            new_base: None,
        };
        let probe_event = cut_event(entry, &opened, &probing, &probe)?;
        let expected = match expected_packet(
            (fork, &opened, matches!(recording.pass(), Pass::Build)),
            &allow_drop,
            (&probing, &probe, &probe_event),
            true,
        )? {
            Ok(expected) => expected,
            Err(exit) => return Ok(exit),
        };
        // The first pass stages the rebuilt cut and its name, which no head
        // shows; the second reads the staged write's facts and builds no
        // second write: its checks compare the content they read with the
        // first pass's.
        let (written, staged, hidden) = match recording.pass() {
            Pass::Build => {
                let mut stage = knives::jj::Stage::new(path);
                let cut = release::stage_cut(
                    candidate,
                    &mut stage,
                    (&request.name, &scheme),
                    (previous_writes.commits(), Some(entry.publish_remote())),
                )?;
                (Cow::Owned(cut.facts), stage.finish(), cut.hidden)
            }
            Pass::Confirm(prepared) => {
                // The checked scratch evaporates: nothing of it is written.
                drop(candidate);
                // A first pass that recorded the publish remote's commit
                // staged no cut: the fork changed during the push, so this
                // pass reaches a cut of its own, which it refuses.
                let Some(cut) = prepared.carried.as_ref() else {
                    let recorded = prepared
                        .writes
                        .iter()
                        .map(|(_, commit)| commit.short())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let change = format!(
                        "the cut of {} builds a commit of its own now, where it recorded the \
                         publish remote's commit {recorded} before the push",
                        inline_human_text(&name)
                    );
                    return Ok(recording.changed_path(change));
                };
                (Cow::Borrowed(&cut.facts), None, Vec::new())
            }
        };
        let created = written.commit.clone();
        let completed = CompletedCut {
            created: &created,
            ..probing
        };
        let event = cut_event(entry, &opened, &completed, &written)?;
        let verdict = Verdict::default()
            .write(&checked)
            .fact("the previous release", &previous)
            .fact("its publish remote's commit", &previous_published)
            .fact(
                "the commits the cut strands",
                &orphaned.as_ref().map(|orphaned| &orphaned.commits),
            )
            .fact("the cut's audit", &audit)
            .fact("the composition gate", &check)
            .fact(
                "the same-name supersessions",
                &(&audit.supersessions, &check.supersessions),
            )
            .fact("the cut event", &event)
            .fact("the exit", &completed.exit());
        let verdict = with_expected(verdict, expected.as_deref());
        if matches!(recording.pass(), Pass::Build) {
            recording.prepare(Prepared {
                writes: vec![(Namespace::Cuts, created.clone())],
                staged,
                verdict,
                report: Vec::new(),
                carried: Some(StagedCut {
                    facts: written.into_owned(),
                    hidden,
                }),
            });
            return Ok(Exit::Ok);
        }
        drop(written);
        let Some(confirmed) = recording.confirm(&verdict, &release::cut_operation(&name))? else {
            return Ok(Exit::Incomplete);
        };
        let hidden = confirmed.carried.map(|cut| cut.hidden).unwrap_or_default();
        // The landing is the cut's write, read as soon as it is done: its
        // repeated headings print with its report, or once after a step
        // before the report that fails.
        worst = release::with_last_write_headings(|last| {
            *last = Some(release::ReportedWrite::read(path, created.clone()));
            scribe_for(fork, bound)?.record(&event.draft())?;
            let exit = worst.worst(report_completed_cut(
                fork,
                &opened,
                &completed,
                (bound, last),
            )?);
            report_hidden(
                repo,
                previous
                    .as_ref()
                    .map_or(name.as_str(), |(reference, _)| reference.branch().as_str()),
                &hidden,
            );
            Ok(exit)
        })?;
        Ok(worst)
    })
}

/// The route by which a fixed branch's record of the composition in hand
/// is made, chosen once from what the cut was given and what it reads
/// ([`run_release`]). Every other cut takes the ordinary route.
enum FixedRoute<'l> {
    /// Neither route below: the cut or record every other cut makes.
    Ordinary,
    /// A published release of plain commits on a recorded write, recorded
    /// as a cut whose carrier is that write ([`plain_release`]).
    Plain(PlainRelease),
    /// A composition recorded from explicit evidence that every check
    /// agreed with ([`checked_historical`]).
    Historical(HistoricalRecord<'l>),
}

impl<'l> FixedRoute<'l> {
    /// The release of plain commits this route records, if it is one.
    const fn plain(&self) -> Option<&PlainRelease> {
        match self {
            Self::Plain(plain) => Some(plain),
            Self::Ordinary | Self::Historical(_) => None,
        }
    }

    /// The historical evidence this route records, if it is one.
    const fn historical(&self) -> Option<&HistoricalRecord<'l>> {
        match self {
            Self::Historical(record) => Some(record),
            Self::Ordinary | Self::Plain(_) => None,
        }
    }
}

/// One complete CLI evidence object. Absence keeps the ordinary recording route.
#[derive(Clone, Copy)]
struct HistoricalInput<'a> {
    predecessor: &'a str,
    members: &'a [String],
    tree: &'a str,
}

/// Resolved evidence, checked anew under each pass's fork lock.
#[derive(Debug)]
struct HistoricalRecord<'l> {
    evidence: knives::ledger::Historical,
    predecessor: CommitId,
    members: Vec<CommitId>,
    /// What the record goes without that this repository does not hold, as
    /// `--allow-drop` named it: each a `without the fix by hand of …` part
    /// its event's text states ([`checked_historical`]).
    unread_drops: Vec<String>,
    /// Each member built below the predecessor, which its history does not
    /// hold, with where their histories meet ([`checked_historical`]).
    below: Vec<(CommitId, CommitId)>,
    publication_tags: [Vec<String>; 2],
    publication_notes: release::PublishedNotes<'l>,
}

impl HistoricalRecord<'_> {
    /// Hold the audit of `commit`, the recorded commit, to the evidence: it
    /// read every real member, each built on the explicit predecessor from
    /// it and each built below it from the base its pin gives it, where its
    /// history meets the predecessor's ([`knives::release_pins::Pins::member_base`]), which
    /// it says for each member as it holds it. Called in both passes, before
    /// any other reader of the audit.
    fn require_predecessor_bases(
        &self,
        commit: &CommitId,
        audit: &release::CutAudit,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            audit.members.len() == self.members.len(),
            "refusing historical record {commit}: not every real member was read"
        );
        for reading in &audit.members {
            if let Some((_, later)) = self
                .below
                .iter()
                .find(|(member, _)| *member == reading.commit)
            {
                anyhow::ensure!(
                    reading.fork_point == *later,
                    "refusing historical record {commit}: member {} is built below predecessor \
                     {}, and every later reader reads it from {later}, but this record read it \
                     from {}; nothing was recorded",
                    reading.commit,
                    self.predecessor,
                    reading.fork_point
                );
                println!(
                    "  {}@{}: own change read from its own base {}, below Historical \
                     predecessor {}",
                    inline_human_text(&reading.label),
                    reading.commit.short(),
                    reading.fork_point,
                    self.predecessor
                );
                continue;
            }
            anyhow::ensure!(
                reading.fork_point == self.predecessor,
                "refusing historical record {commit}: member {} was read from {}, not its \
                 explicit predecessor {}; nothing was recorded",
                reading.commit,
                reading.fork_point,
                self.predecessor
            );
            println!(
                "  {}@{}: own change read from Historical predecessor {}",
                inline_human_text(&reading.label),
                reading.commit.short(),
                reading.fork_point
            );
        }
        Ok(())
    }

    /// Check the evidence and the bases/references the actual preservation
    /// readers selected. Called in both passes before accepting the record.
    fn require_readable_objects(
        &self,
        gate: &CompositionGate<'_>,
        cut: &CommittedCut<'_>,
        (audit, check): (&release::CutAudit, &release::CompositionCheck),
    ) -> Result<(), knives::jj::JjError> {
        let readings = audit.members.iter().chain(&check.members);
        // Each reading's tree reference is the shared resolver's effective
        // reference: never an absent W that a later published write superseded.
        let mut references = Vec::new();
        for reading in &audit.members {
            if let Some(baseline) = cut.context.forward_members
                && let Some(write) =
                    release::member_reference(gate.opened, baseline, &reading.commit)?.listing()
            {
                references.push(&write.commit);
            }
        }
        for reading in &check.members {
            if let Some(write) =
                release::member_reference(gate.opened, &gate.baseline, &reading.commit)?.listing()
            {
                references.push(&write.commit);
            }
        }
        gate.opened.require_readable_trees(
            [
                cut.commit,
                &self.predecessor,
                gate.base,
                gate.trunk,
                cut.context.drift_trunk,
            ]
            .into_iter()
            .chain(self.members.iter())
            .chain(readings.flat_map(|reading| [&reading.commit, &reading.fork_point]))
            .chain(cut.context.previous)
            .chain(cut.context.drift_from.map(|(commit, _)| commit))
            .chain(references),
        )
    }
}

/// Validate explicit roles against publications, active writes and Git objects.
/// Neither bookmark names nor parent order establish a member or a predecessor.
#[allow(
    clippy::too_many_lines,
    reason = "the historical evidence object is accepted only after all its checks agree"
)]
fn checked_historical<'l>(
    (repo, opened, entry): (&RepoName, &knives::jj::Repo, &knives::config::RepoEntry),
    (ledger, writes): (&'l [knives::ledger::Entry], &EarlierWrites),
    (name, commit, input): (&str, &CommitId, HistoricalInput<'_>),
    allow_drop: &AllowDrop,
) -> anyhow::Result<Option<HistoricalRecord<'l>>> {
    let predecessor = opened.resolve_commit(input.predecessor)?;
    let trunk = opened.resolve_commit(&entry.trunk_ref())?;
    anyhow::ensure!(
        opened.shares_history(commit, &trunk)?,
        "refusing historical record {commit}: it shares no history with the upstream trunk"
    );
    if super::release_adopt::refuse_unfinished_commit(
        repo,
        opened,
        (name, commit),
        ("record", "recorded"),
    )? {
        return Ok(None);
    }
    let notes = release::PublishedNotes::read(ledger, name);
    let publication_tags = [opened.tags_on(&predecessor)?, opened.tags_on(commit)?];
    for (published, tags) in [&predecessor, commit].into_iter().zip(&publication_tags) {
        anyhow::ensure!(
            !tags.is_empty() || notes.note_publishes(published),
            "refusing historical record {commit}: {published} is not published by a tag or a \
             `record: published` note of {name}"
        );
    }
    // Each active write of this name, newest first, by the full id this
    // repository resolves it to, so one the ledger gives short is compared
    // by its full id, down to the predecessor. A member built on the
    // predecessor finds its newest applicable write at or before it here
    // (below), and a member built below it is read against the writes this
    // repository holds, since a write it does not hold is in no history it
    // holds: a write after the predecessor, older in the branch's write
    // order, need not be held. A write before it that this repository does
    // not hold may be newer than the predecessor in a member's history, and
    // nothing here can read whether it is: the record is refused, never read
    // without it, which could accept a predecessor that write superseded.
    let mut active = Vec::new();
    for (_, write) in knives::release_model::recorded_write_events(ledger, name) {
        let Ok(held) = opened.resolve_commit(write.commit.as_str()) else {
            anyhow::bail!(
                "refusing historical record {commit}: this repository does not hold {name}'s \
                 active recorded {} {}, so it cannot tell whether that write is newer than \
                 predecessor {predecessor} in a member's history; fetch the ledger's objects \
                 with `knives sync`, then run the command again",
                write.kind,
                write.commit
            );
        };
        let reached = held == predecessor;
        active.push(held);
        if reached {
            break;
        }
    }
    anyhow::ensure!(
        active.contains(&predecessor),
        "refusing historical record {commit}: predecessor {predecessor} is no active recorded \
         write of {name}; record it first"
    );
    // A write older than the predecessor that this repository does not hold
    // is passed over only where it holds no fix by hand. An adopt's fix, or
    // the fix of a record of plain commits, that nothing here can read is
    // unknown, never held: the record is refused, naming the write and each
    // file of its fix, unless `--allow-drop` states the record going without
    // it. `--allow-drop <write>` names the whole fix; `--allow-drop
    // <write>:<file>` names one file of a fix whose event lists its files
    // (`fix_files`). A fix whose files are read from its event's text alone
    // ([`knives::release_model::AdoptedFixFiles::from_text`]) is ambiguous,
    // since one path that holds `, ` reads as two: no value names one file
    // of it, only the whole fix. No event's text accounts for such a fix: a
    // cut's text carries an `--allow-loss` reason that is free text, so no
    // clause in it is evidence that a cut went without a fix.
    let mut past = false;
    let (mut unread, mut unread_drops) = (Vec::new(), Vec::new());
    for (event, write) in knives::release_model::recorded_write_events(ledger, name) {
        let held = opened.resolve_commit(write.commit.as_str()).ok();
        if !past {
            past = held.as_ref() == Some(&predecessor);
            continue;
        }
        let adopt = knives::release_model::adopted_fix_replaces(event, name).is_some();
        let holds_fix = adopt
            || (knives::release_model::plain_commits_carrier(event, name).is_some()
                && !event.fix_files.is_empty());
        if held.is_some() || !holds_fix {
            continue;
        }
        let fix = knives::release_model::adopted_fix_text(event, name).files();
        let whole = allow_drop.names(|value| names_commit(value, &write.commit));
        // A fix read from its event's text is decided whole: the text's list
        // may split one path into several, or read no path at all (a path
        // that begins with `; why: ` ends the list where it starts), so only
        // the whole-write waiver names it, whatever the list reads.
        let (mut dropped, mut outstanding) = (Vec::new(), Vec::new());
        if !fix.from_text {
            for file in &fix.files {
                let named = whole
                    || allow_drop.names(|value| {
                        value.split_once(':').is_some_and(|(commit, path)| {
                            path == file && names_commit(commit, &write.commit)
                        })
                    });
                if named {
                    dropped.push(file.clone());
                } else {
                    outstanding.push(file.as_str());
                }
            }
        }
        let (stated, refused) = if fix.from_text {
            (whole, !whole)
        } else {
            (!dropped.is_empty(), !outstanding.is_empty())
        };
        // `fix_title` names every write an adopt; this one may be a record
        // of plain commits.
        let kind = if adopt {
            "adopt"
        } else {
            "record of plain commits"
        };
        if stated {
            let (shown, listed) = if fix.from_text {
                (
                    ", every file of it".to_owned(),
                    ", every file of it".to_owned(),
                )
            } else {
                let shown: Vec<String> =
                    dropped.iter().map(|file| inline_human_text(file)).collect();
                (in_files(&shown), in_files(&dropped))
            };
            allow_drop.state([format!(
                "{repo}: recorded without the fix by hand of {}'s {kind} {}{shown}, which this \
                 repository does not hold",
                inline_human_text(name),
                write.commit.short()
            )]);
            unread_drops.push(format!(
                "without the fix by hand of {name}'s {kind} {}{listed}, which this repository \
                 does not hold",
                write.commit.short()
            ));
        }
        if refused {
            unread.push(if fix.from_text {
                format!(
                    "{name}'s {kind} {} holds a fix by hand whose files its event names only in \
                     its text, so only `--allow-drop {}` names it",
                    write.commit.short(),
                    write.commit.short()
                )
            } else {
                format!(
                    "{name}'s {kind} {} holds a fix by hand in {}",
                    write.commit.short(),
                    outstanding.join(", ")
                )
            });
        }
    }
    anyhow::ensure!(
        unread.is_empty(),
        "refusing historical record {commit}: this repository does not hold these writes \
         older than predecessor {predecessor}, so nothing here can tell whether {commit} keeps \
         their fixes by hand: {}; fetch the ledger's objects with `knives sync` and run the \
         command again, or state what the release goes without with `--allow-drop <write>` \
         for a whole fix or `--allow-drop <write>:<file>` for one listed file",
        unread.join("; ")
    );
    // Parent-role validation also excludes active writes of another name.
    // This does not supply Pins, which use only the reader's scoped events.
    let withdrawn = knives::release_model::Withdrawn::read(ledger);
    let other_writes: Vec<_> = ledger
        .iter()
        .filter_map(|event| {
            let subject = event
                .subject
                .as_deref()
                .filter(|subject| *subject != name)?;
            let write = knives::release_model::recorded_write(event, subject)?;
            if withdrawn.withdraws(subject, &write.commit) {
                return None;
            }
            opened.resolve_commit(write.commit.as_str()).ok()
        })
        .collect();
    let parents = opened.parent_commits(commit.as_str())?;
    let mut members = Vec::with_capacity(input.members.len());
    for member in input.members {
        let member = opened.resolve_commit(member)?;
        anyhow::ensure!(
            !members.contains(&member),
            "refusing historical record {commit}: member {member} was supplied twice"
        );
        members.push(member);
    }
    anyhow::ensure!(
        parents.len() == members.len() && members.iter().all(|member| parents.contains(member)),
        "refusing historical record {commit}: the supplied member set does not equal its real \
         Git parents {}",
        parents
            .iter()
            .map(CommitId::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    );
    anyhow::ensure!(
        !members.is_empty()
            && parents
                .iter()
                .all(|parent| !writes.contains(parent) && !other_writes.contains(parent)),
        "refusing historical record {commit}: each real parent must be a member, not a carrier \
         or recorded write"
    );
    let tree = opened.resolved_tree(commit)?;
    anyhow::ensure!(
        tree.as_deref() == Some(input.tree),
        "refusing historical record {commit}: supplied tree {} does not equal its resolved \
         Git tree {}",
        input.tree,
        tree.as_deref().unwrap_or("none")
    );
    // A member built on the predecessor inherits it, so the predecessor must
    // be the newest applicable write in its history. A member built below
    // the predecessor, on a commit of its history or of the trunk, inherits
    // none of it and may hold only writes the predecessor holds, so the
    // newest write the record inherits is still the predecessor; its own
    // change is read from where its history meets the predecessor's
    // ([`HistoricalRecord::require_predecessor_bases`]). At least one member
    // must be built on the predecessor, or the record inherits nothing of it.
    let mut below = Vec::new();
    for member in &parents {
        anyhow::ensure!(
            predecessor != *member,
            "refusing historical record {commit}: predecessor {predecessor} is not strictly \
             before real member {member}"
        );
        if !opened.is_ancestor(&predecessor, member)? {
            below.push(member.clone());
        }
    }
    anyhow::ensure!(
        below.len() < parents.len(),
        "refusing historical record {commit}: predecessor {predecessor} is not strictly before \
         any real member, so the record would inherit nothing of it"
    );
    // Every active write of this name, newest first, as the ledger gives it,
    // read for a member built below the predecessor. Each one the member
    // holds is read, never only its newest: writes neither of which holds the
    // other keep the ledger's order, so the newest one the member holds may
    // be one the predecessor holds while an older one is not. A write this
    // repository does not hold is in no history it holds, and the member's
    // whole history is held ([`knives::jj::Repo::in_history_of`]).
    let mut recorded = None;
    let mut met_at = Vec::new();
    for member in &parents {
        if below.contains(member) {
            let writes: &Vec<CommitId> = recorded.get_or_insert_with(|| {
                knives::release_model::recorded_write_events(ledger, name)
                    .map(|(_, write)| write.commit)
                    .collect()
            });
            let writes: Vec<&CommitId> = writes.iter().collect();
            let held: Vec<&CommitId> = writes
                .iter()
                .zip(opened.in_history_of(&writes, member)?)
                .filter_map(|(write, held)| held.then_some(*write))
                .collect();
            let lacked = held
                .iter()
                .zip(opened.in_history_of(&held, &predecessor)?)
                .find_map(|(write, inherited)| (!inherited).then_some(*write));
            if let Some(write) = lacked {
                anyhow::bail!(
                    "refusing historical record {commit}: member {member} does not hold \
                     predecessor {predecessor} and holds {name}'s recorded write {write}, which \
                     that predecessor does not hold"
                );
            }
            // A later reader reads the member from where its history meets the
            // predecessor's, where that is at or above the member's ordinary
            // base, and from that ordinary base otherwise
            // ([`knives::release_pins::Pins::member_base`]); where they meet at
            // no one commit below the member, no reader could agree with the
            // record on where its own change starts. The audit of the record
            // is held to the base later readers take
            // ([`HistoricalRecord::require_predecessor_bases`]).
            let met = opened.fork_point_of(std::slice::from_ref(member), &predecessor)?;
            anyhow::ensure!(
                met != predecessor && met != *member && opened.is_ancestor(&met, member)?,
                "refusing historical record {commit}: member {member} is built below \
                 predecessor {predecessor}, and their histories meet at no one commit, so no \
                 reader can tell where its own change starts; nothing was recorded"
            );
            // Every later reader takes a parent the trunk holds as a base,
            // never a member (`members --verify` leaves it out of its audit),
            // so a record that kept it would record a member nothing reads.
            anyhow::ensure!(
                !opened.is_ancestor(member, &trunk)?,
                "refusing historical record {commit}: member {member} is built below \
                 predecessor {predecessor} and the trunk already holds it, so no later reader \
                 reads it as a member; nothing was recorded"
            );
            let ordinary = opened.unpinned_member_base(member, &trunk, &parents)?;
            let later = if opened.is_ancestor(&ordinary, &met)? {
                met
            } else {
                ordinary
            };
            met_at.push((member.clone(), later));
            continue;
        }
        let mut newest = None;
        for write in &active {
            if opened.is_resolved_ancestor(write, member)? {
                newest = Some(write);
                break;
            }
        }
        anyhow::ensure!(
            newest == Some(&predecessor),
            "refusing historical record {commit}: {predecessor} is not the newest applicable \
             recorded write in member {member}'s history ({})",
            newest.map_or("none", CommitId::as_str)
        );
    }
    Ok(Some(HistoricalRecord {
        evidence: knives::ledger::Historical {
            predecessor: predecessor.as_str().to_owned(),
            tree: input.tree.to_owned(),
        },
        publication_tags,
        publication_notes: notes.for_commits(&[&predecessor, commit]),
        predecessor,
        // Preserve Git's order. Supplied order does not fabricate parent roles.
        members: parents,
        below: met_at,
        unread_drops,
    }))
}

/// What a release invocation asks a cut to do ([`requested_cut`]).
struct RequestedCut<'a> {
    /// The name a cut takes; `None` for a plan.
    name: Option<String>,
    /// What `--allow-drop` names and the reason `--allow-loss` gives.
    allow_drop: AllowDrop,
    /// The file of the approved packet `--expect` names, which the cut
    /// reads once, before it reads anything else ([`ApprovedPacket::read`]).
    expect: Option<&'a std::path::Path>,
    /// The commit `--at` records the name at.
    at: Option<&'a str>,
    /// The recorded write `--corrects` withdraws.
    corrects: Option<&'a str>,
    historical: Option<HistoricalInput<'a>>,
    /// What `--new-base` and `--new-base-proof` state ([`NewBaseInput`]).
    new_base: Option<NewBaseInput<'a>>,
    /// Whether the global `--json` asks for the findings report of a
    /// refusal over lost lines ([`AllowDrop::report`]).
    json: bool,
}

/// What `--new-base REASON --new-base-proof LINK` states: why the chain of
/// records starts afresh on a new upstream base, and where the proof of
/// what became of every earlier change lives. knives stores the link and
/// judges no proof ([`checked_new_base`]).
#[derive(Debug, Clone, Copy)]
struct NewBaseInput<'a> {
    reason: &'a str,
    proof: &'a str,
}

/// What `--new-base` and `--new-base-proof` gave, as the invocation carries
/// them ([`ReleaseInvocation::Cut`]). The grammar asks for both together,
/// so the pair is one object from the start.
#[derive(Debug)]
pub(crate) struct NewBaseArgs {
    pub(crate) reason: String,
    pub(crate) proof: String,
}

/// The name a cut takes, `--allow-drop` with `--allow-loss`, the commit
/// `--at` records the name at, the write `--corrects` withdraws, and what
/// `--new-base` states, or the usage error's exit after saying why.
fn requested_cut<'a>(
    invocation: &'a ReleaseInvocation,
    scheme: &knives::ids::ReleaseScheme,
    entry: &knives::config::RepoEntry,
) -> Result<RequestedCut<'a>, Exit> {
    match invocation {
        ReleaseInvocation::Plan => Ok(RequestedCut {
            name: None,
            allow_drop: AllowDrop::new(Vec::new(), None),
            expect: None,
            at: None,
            corrects: None,
            historical: None,
            new_base: None,
            json: false,
        }),
        ReleaseInvocation::Cut {
            name,
            allow_drop,
            allow_loss,
            at,
            corrects,
            predecessor,
            member,
            tree,
            new_base,
            json,
        } => {
            let historical = match (predecessor.as_deref(), member.as_slice(), tree.as_deref()) {
                (None, [], None) => None,
                (Some(predecessor), members, Some(tree))
                    if !members.is_empty()
                        && at.is_some()
                        && matches!(scheme, ReleaseScheme::Fixed(_)) =>
                {
                    Some(HistoricalInput {
                        predecessor,
                        members,
                        tree,
                    })
                }
                _ => {
                    eprintln!(
                        "--predecessor, repeated --member, and --tree are one evidence object \
                         for fixed-branch `cut --at`; supply all of them with --at"
                    );
                    return Err(Exit::Usage);
                }
            };
            if corrects.is_some() && !matches!(scheme, ReleaseScheme::Fixed(_)) {
                eprintln!(
                    "--corrects withdraws a recorded write of a fixed release branch as a plain \
                     `knives release cut` records its published commit, and this repo has no \
                     fixed release branch"
                );
                return Err(Exit::Usage);
            }
            // The grammar asks for both halves together, so the pair is one
            // object; only the fork's shape is left to answer for.
            let new_base = match new_base.as_deref() {
                None => None,
                Some(args) if matches!(scheme, ReleaseScheme::Fixed(_)) => Some(NewBaseInput {
                    reason: &args.reason,
                    proof: &args.proof,
                }),
                Some(_) => {
                    eprintln!(
                        "--new-base records a fixed release branch's published commit as the \
                         start of a new upstream base, and this repo has no fixed release branch"
                    );
                    return Err(Exit::Usage);
                }
            };
            // A series' own prefix is refused first, with its own reason: the
            // grammar would refuse it too, as a name with no date.
            match name
                .as_deref()
                .map_or(Ok(()), |name| {
                    release::clear_of_series_prefixes(entry, name)
                })
                .and_then(|()| release::cut_name(scheme, name.as_deref()))
            {
                Ok(name) => Ok(RequestedCut {
                    name: Some(name),
                    allow_drop: AllowDrop::new(
                        allow_drop.clone(),
                        allow_loss.as_ref().map(|loss| loss.reason.clone()),
                    ),
                    expect: allow_loss.as_ref().and_then(|loss| loss.expect.as_deref()),
                    at: at.as_deref(),
                    corrects: corrects.as_deref(),
                    historical,
                    new_base,
                    json: *json,
                }),
                Err(message) => {
                    eprintln!("{message}");
                    Err(Exit::Usage)
                }
            }
        }
    }
}

/// What a record that starts a new upstream base states, once the ledger
/// and the repository have answered for it ([`checked_new_base`]).
#[derive(Debug)]
struct NewBaseRecord {
    /// The upstream commit every member parent of the recorded release
    /// stands on: their one common fork point with the trunk. A member
    /// still on the old base holds this down to the old base, and the
    /// record is refused ([`checked_new_base`]).
    base: CommitId,
    /// The old chain's last record, the branch's newest recorded write,
    /// whose own base `base` is above. The event names it, so a reader of
    /// the record finds the chain it leaves.
    last: RecordedCut,
    /// The upstream commit `last` stands on.
    last_base: CommitId,
    /// The old chain's ends that no event records: each parent of the
    /// recorded release that holds `last` and that a `record: published`
    /// note of the branch names by its full id ([`old_chain_ends`]). Empty
    /// where no parent is one, as where the release merges `last` itself,
    /// or a write the ledger records, and nothing published above it. The
    /// event names each, so a reader of the record knows that the proof
    /// answers for the releases published after `last` too.
    ends: Vec<CommitId>,
    /// The old chain's previous cut, which the record's own line names as
    /// every record of a published commit names it
    /// ([`recorded_published_line`]).
    previous_cut: Option<RecordedCut>,
    /// Why the chain starts afresh, from `--new-base`.
    reason: String,
    /// Where the proof of what became of every earlier change lives, from
    /// `--new-base-proof`.
    proof: String,
}

impl NewBaseRecord {
    /// What the cut event says about the new base: where the release
    /// stands, why the chain starts afresh, the proof of the earlier
    /// changes, the old chain's last record with the base that one stood
    /// on, and the old chain's ends that no event records, if any
    /// ([`Self::ends_text`]). The reason and the link are the operator's
    /// words, kept raw as a loss reason is, and the record of the old chain
    /// follows them, so neither is read as a mark at the end of the text
    /// ([`cut_event`]).
    fn event_text(&self) -> String {
        format!(
            "; starts a new upstream base at {}; why the new base: {}; proof of the earlier \
             changes: {}; the old chain's last record is {} {}, which stood on {}{}",
            self.base.as_str(),
            self.reason,
            self.proof,
            self.last.name,
            self.last.commit.short(),
            self.last_base.short(),
            self.ends_text()
        )
    }

    /// The part of the event and of the line that names the old chain's
    /// ends that no event records ([`Self::ends`]), or nothing.
    fn ends_text(&self) -> String {
        if self.ends.is_empty() {
            return String::new();
        }
        let shorts: Vec<&str> = self.ends.iter().map(CommitId::short).collect();
        format!(
            "; the old chain ends at {}, which no event records",
            shorts.join(", ")
        )
    }

    /// What the record prints beside the line of a recorded published
    /// composition. The record's name and commit are a ledger entry's
    /// subject and evidence, so each is escaped.
    fn line(&self, repo: &RepoName) -> String {
        format!(
            "{repo}: it starts a new upstream base at {}: the old chain's last record is {} {}, \
             which stood on {}{}; proof of the earlier changes: {}",
            self.base.short(),
            inline_human_text(&self.last.name),
            inline_human_text(self.last.commit.short()),
            self.last_base.short(),
            self.ends_text(),
            inline_human_text(&self.proof)
        )
    }
}

/// Whether the release's parents rule out a record on a new upstream base:
/// no member of its own, a parent that holds the newest recorded write and
/// that no `record: published` note names (`old_chain.unpublished`,
/// [`old_chain_ends`]), a member that the upstream trunk already holds, no
/// earlier write of the branch among them, or old chain ends none of which
/// holds every other earlier write among them ([`holding_end`]). True is
/// the refusal, already reported.
fn new_base_parents_refused(
    (refusing, name): (&str, &str),
    opened: &knives::jj::Repo,
    (recorded, last): (&str, &str),
    (members, carriers, old_chain, trunk): (&[CommitId], &[CommitId], &OldChainEnds, &CommitId),
) -> anyhow::Result<bool> {
    let unpublished = &old_chain.unpublished;
    if members.is_empty() {
        println!(
            "{refusing}: no parent of {recorded} is a member of its own: a release that merges \
             recorded writes alone stands where they stand, so it is no new base; nothing was \
             written"
        );
        return Ok(true);
    }
    // A parent above the newest recorded write that no `record: published`
    // note of the branch names by its full id may be a stacked member as
    // well as a release nobody recorded, and nothing here tells the two
    // apart: read as a member it stands on the old base, read as the old
    // chain's end it would take a branch out of the member audit.
    if !unpublished.is_empty() {
        let shorts: Vec<&str> = unpublished.iter().map(CommitId::short).collect();
        let evidence: Vec<String> = unpublished
            .iter()
            .map(|parent| format!("--evidence {}", parent.as_str()))
            .collect();
        println!(
            "{refusing}: {} of {recorded}'s parents ({}) hold {last}, {name}'s newest recorded \
             write, and no `record: published` note of {name} names it by its full id, so \
             nothing tells it from a branch stacked on the release, and it is no release of the \
             old chain for this record to end (a tag names no branch, and a shorter id may name \
             another commit, so neither is enough); where {name} was published there, record \
             it with `knives notch {name} -m \"record: published ...\"` and its full id ({}), \
             then cut again; nothing was written",
            shorts.len(),
            shorts.join(", "),
            evidence.join("; "),
        );
        return Ok(true);
    }
    // A member the upstream trunk already holds is upstream's own work
    // now: its fork point with the trunk is itself, so it would read as a
    // base above the old one however old the member is, and this
    // repository reads no line of its own, so a line of it that the
    // release lost is named nowhere.
    let mut held: Vec<String> = Vec::new();
    for member in members {
        if opened.is_ancestor(member, trunk)? {
            held.push(member.short().to_owned());
        }
    }
    if !held.is_empty() {
        println!(
            "{refusing}: the upstream trunk holds {} of {recorded}'s member parent(s) ({}), so \
             they stand where the trunk stands and this repository reads no line of their own; \
             leave each of them out of the release, or record this release with an ordinary cut \
             (without `--new-base`), which reads the old chain; nothing was written",
            held.len(),
            held.join(", ")
        );
        return Ok(true);
    }
    // Without an earlier write among the parents, recorded or the old
    // chain's published end ([`old_chain_ends`]), there is no release for
    // this one to be read against: what changed with nothing to explain it
    // has no tree to be read from, and a file of the release that none of
    // its members holds would be named nowhere. An ordinary cut of such a
    // release names that file; this record is no way past it.
    if carriers.is_empty() {
        println!(
            "{refusing}: no parent of {recorded} is an earlier recorded write of {name}, or a \
             release of it published after {last}, so this repository has no release to read it \
             against, and a file of it that none of its members holds would be named nowhere; \
             merge {last}, or the release of {name} published last, into the release, then push \
             and cut again; nothing was written"
        );
        return Ok(true);
    }
    // The drift is read from one release, the old chain's end the published
    // commit was made on ([`drift_carrier`]). Where no end holds every
    // other earlier write among the parents, by descent or through a
    // rewrite in its metadata alone, each end lacks what another of them
    // holds, and whichever were read, a file the release keeps unchanged
    // from another would read as a change by hand, named by the parents'
    // order alone.
    if !old_chain.ends.is_empty() && holding_end(opened, carriers, &old_chain.ends)?.is_none() {
        let ends: Vec<&str> = old_chain.ends.iter().map(CommitId::short).collect();
        let others: Vec<&str> = carriers.iter().map(CommitId::short).collect();
        println!(
            "{refusing}: no end of the old chain among {recorded}'s parents ({}) holds every \
             other earlier write of {name} among them ({}), by descent or through a rewrite \
             that changed nothing but its metadata, so there is no one release to read this \
             record against; leave out each earlier write that the end the release was made on \
             does not hold, or merge them into one release of {name} first, then push and cut \
             again; nothing was written",
            ends.join(", "),
            others.join(", "),
        );
        return Ok(true);
    }
    Ok(false)
}

/// Whether a record on a new upstream base may be made, and what it states
/// ([`NewBaseRecord`]). `None` is the refusal, already reported: nothing is
/// written.
///
/// Such a record holds the release to no member of the old chain, so it is
/// allowed only where the release really stands on a newer upstream commit
/// than the branch's newest recorded write: the one upstream commit that
/// every one of `members`, the release's own member parents, stands on
/// must be above that write's own fork point with the trunk, and the two
/// must differ. One member still on the old base holds that commit down to
/// the old base, and the record is refused, naming it. A carrier is no
/// member, so a release whose own members all stand on the new base,
/// merged onto the old record, passes: knives cannot tell that from a line
/// rebuilt on the new base, and the reason and the proof link stand in the
/// record for whoever reads it.
///
/// The old chain's end may be a release published after the newest
/// recorded write that no event records ([`old_chain_ends`]): the record
/// names each such end, and the proof answers for its changes as for every
/// other change of the old chain. A parent that holds that write and that
/// no `record: published` note of the branch names is no release of the
/// old chain, and the record is refused, naming it: it would otherwise be
/// read as a member on the old base, or as a release nothing says the
/// branch was ever published at.
///
/// It records the fixed branch's published commit, the composition in
/// hand, as an ordinary cut records it: a release of plain commits on a
/// recorded write stands where that write stands, so it is no new base,
/// and the evidence routes are refused by the grammar ([`requested_cut`]).
fn checked_new_base(
    (repo, opened): (&RepoName, &knives::jj::Repo),
    (name, in_hand, published): (&str, Option<&CommitId>, Option<&CommitId>),
    (baseline, trunk, ordinary): (&CompositionBaseline<'_>, &CommitId, bool),
    (members, carriers, old_chain, input): (
        &[CommitId],
        &[CommitId],
        &OldChainEnds,
        NewBaseInput<'_>,
    ),
) -> anyhow::Result<Option<NewBaseRecord>> {
    let refusing = format!("{repo}: refusing to cut {name} --new-base");
    let Some(recorded) = in_hand
        .zip(published)
        .and_then(|(in_hand, published)| (in_hand == published).then_some(published))
    else {
        println!(
            "{refusing}: a record on a new upstream base records the composition in hand where \
             the publish remote holds it; push the release, then cut again; nothing was written"
        );
        return Ok(None);
    };
    if !ordinary {
        println!(
            "{refusing}: {} is a release of plain commits on a recorded write, which stands \
             where that write stands; nothing was written",
            recorded.short()
        );
        return Ok(None);
    }
    let Some(last) = baseline.newest_write.as_ref() else {
        println!(
            "{refusing}: the ledger records no write of {name}, so there is no base to leave; an \
             ordinary cut records the first one; nothing was written"
        );
        return Ok(None);
    };
    if opened.resolve_commit(last.commit.as_str()).is_err() {
        println!(
            "{refusing}: this repository does not hold {}, {name}'s newest recorded write, so it \
             cannot read the upstream base that write stands on; run `knives sync`, then cut \
             again; nothing was written",
            inline_human_text(last.commit.short())
        );
        return Ok(None);
    }
    if new_base_parents_refused(
        (&refusing, name),
        opened,
        (recorded.short(), last.commit.short()),
        (members, carriers, old_chain, trunk),
    )? {
        return Ok(None);
    }
    let last_base = opened.fork_point(&last.commit, trunk)?;
    let Some(base) = opened.common_ancestor(members, trunk)? else {
        println!(
            "{refusing}: the histories of {}'s members and of the upstream trunk meet at more \
             than one commit, so this repository cannot read the one upstream base the members \
             stand on; rebase them onto one upstream commit, then push and cut again; nothing \
             was written",
            recorded.short()
        );
        return Ok(None);
    };
    if base == last_base || !opened.is_ancestor(&last_base, &base)? {
        // Which members hold the base down, so the operator knows what to
        // rebase. Where the members' own bases are all above the old one and
        // their common base is not, no single member is the reason.
        let mut below = Vec::new();
        for member in members {
            let own = opened.fork_point(member, trunk)?;
            if own == last_base || !opened.is_ancestor(&last_base, &own)? {
                below.push(member.short().to_owned());
            }
        }
        let which = if below.is_empty() {
            "no member alone stands on the old base: the members' own bases differ, and the one \
             they share is no higher than the old base"
                .to_owned()
        } else {
            format!(
                "member(s) no higher than the old base: {}; rebase each of them onto the new \
                 upstream commit, then push and cut again",
                below.join(", ")
            )
        };
        println!(
            "{refusing}: the newest upstream commit that every member of {} stands on is {}, and \
             {}, {name}'s newest recorded write, stands on {}; a new base is one the old base is \
             below; {which}; nothing was written",
            recorded.short(),
            base.short(),
            inline_human_text(last.commit.short()),
            last_base.short()
        );
        return Ok(None);
    }
    Ok(Some(NewBaseRecord {
        base,
        last: last.clone(),
        last_base,
        ends: old_chain.ends.clone(),
        previous_cut: baseline.previous_cut.clone(),
        reason: input.reason.to_owned(),
        proof: input.proof.to_owned(),
    }))
}

/// The parents of a release that a record on a new upstream base reads as
/// the old chain's ends though no event records them ([`old_chain_ends`]).
#[derive(Debug, Default)]
struct OldChainEnds {
    /// Each parent that holds the branch's newest recorded write and that a
    /// `record: published` note of the branch names by its full id: a
    /// release of the old chain published after its last record. The
    /// record holds it as an earlier write, a carrier and no member, and
    /// names it ([`NewBaseRecord::ends`]).
    ends: Vec<CommitId>,
    /// Each parent that holds that write other than through the upstream
    /// trunk and that no such note names, which
    /// [`new_base_parents_refused`] refuses, naming it.
    unpublished: Vec<CommitId>,
}

/// The parents of `release`, the composition in hand of the fixed branch
/// `name` that a record on a new upstream base records, that end the old
/// chain where no event records them ([`OldChainEnds`]).
///
/// A parent counts only where it is no earlier write `writes` already holds,
/// no commit the upstream `trunk` holds, and holds the branch's newest
/// recorded write other than as that write itself, by way of a commit that
/// stands for it ([`versions_of`]): it descends from it, is the same change,
/// or descends from a standing rewrite of it, such as a copy re-signed
/// before its first push, or from a rewrite of it that another clone made,
/// whose operation this clone never recorded ([`holds_a_version`]). A commit
/// the write replaced with another tree, such as the cut an `adopt`
/// rewrote, stands for nothing: it lacks the write's fix. Such a parent is
/// a release of the old chain made on the write and never recorded, or a
/// branch stacked on it, and only a `record: published` note of `name` that
/// names it by its full id tells the two apart
/// ([`release::PublishedNotes::note_names_in_full`]). A tag
/// does not: it is read in this clone, any clone may set one, and it names
/// no branch, so a tag on a branch stacked on the release would take that
/// branch out of the member audit. Nor does a prefix of its id, which may
/// name another commit. A parent with no such note is `unpublished` where
/// it holds the write apart from the trunk; one that holds it through the
/// trunk's history alone, as a branch made on a trunk that merged the
/// release does, is a member as on every other cut. Where the ledger
/// records no write of `name`, or this repository does not hold the newest
/// one, nothing counts, and [`checked_new_base`] refuses the record for that
/// reason.
fn old_chain_ends(
    opened: &knives::jj::Repo,
    (ledger, name, entry): (&[knives::ledger::Entry], &str, &knives::config::RepoEntry),
    (release, trunk): (&CommitId, &CommitId),
    writes: &EarlierWrites,
) -> anyhow::Result<OldChainEnds> {
    let mut found = OldChainEnds::default();
    let Some(newest) = CompositionBaseline::read(ledger, entry, None).newest_write else {
        return Ok(found);
    };
    let Ok(last) = opened.resolve_commit(newest.commit.as_str()) else {
        return Ok(found);
    };
    let notes = release::PublishedNotes::read(ledger, name);
    let versions = versions_of(opened, writes, &last)?;
    for parent in opened.parent_commits(release.as_str())? {
        if writes.contains(&parent) || parent == last || opened.is_ancestor(&parent, trunk)? {
            continue;
        }
        let apart = opened.reaches_apart_from(&parent, &versions, trunk)?;
        if !apart && !holds_a_version(opened, writes, (&last, &versions), &parent)? {
            continue;
        }
        if notes.note_names_in_full(&parent) {
            found.ends.push(parent);
        } else if apart {
            found.unpublished.push(parent);
        }
    }
    Ok(found)
}

/// `last`, the branch's newest recorded write, and each commit that stands
/// for it here: each copy of it ([`copies_of`]), a commit of its change or a
/// standing rewrite of it, other than one that `last` replaced with another
/// tree ([`replaced_by_last`]), such as the cut or the fix by hand that an
/// `adopt` rewrote into `last`, which lacks the fix. A rewrite another clone
/// made of `last`, whose operation this repository never recorded, stands
/// for it.
///
/// A parent holds `last` apart from the upstream `trunk` where it reaches
/// one of these along a path that holds no commit the trunk holds before
/// it ([`knives::jj::Repo::reaches_apart_from`]). So a release of the old
/// chain made on `last` holds it apart from the trunk whether or not it
/// merged the trunk too, and so does every commit when the trunk does not
/// hold `last`; a branch made on a trunk that merged the release holds it
/// only through the trunk, and so does one that also merges a commit
/// `last` replaced.
fn versions_of(
    opened: &knives::jj::Repo,
    writes: &EarlierWrites,
    last: &CommitId,
) -> anyhow::Result<Vec<CommitId>> {
    let mut versions = vec![last.clone()];
    for copy in copies_of(opened, last)? {
        if !replaced_by_last(opened, writes, &copy, last)? {
            versions.push(copy);
        }
    }
    Ok(versions)
}

/// Whether `last`, the branch's newest recorded write, replaced `copy`, a
/// commit of its change or a rewrite of it, with another tree: this
/// repository's operation log shows `copy` a predecessor of `last`
/// ([`knives::jj::Repo::replaced_by`]), or an event records `copy` itself as
/// an earlier write of the branch ([`EarlierWrites::records`]), which
/// `last`, the newest, came after, and its tree is not `last`'s. Every clone
/// reads the ledger, so a recorded cut that an `adopt` rewrote stands for
/// nothing wherever the record runs. A fix by hand that no event records is
/// told only from the operation log of the clone that made it: from another
/// clone it reads as a rewrite of `last` that clone made, which stands for
/// it.
fn replaced_by_last(
    opened: &knives::jj::Repo,
    writes: &EarlierWrites,
    copy: &CommitId,
    last: &CommitId,
) -> anyhow::Result<bool> {
    Ok(opened.replaced_by(copy, last)?
        || (copy != last && writes.records(copy) && !opened.same_tree(copy, last)?))
}

/// Whether `parent` holds `last`, the branch's newest recorded write, by
/// way of `versions`, the commits that stand for it ([`versions_of`]): it
/// is one of them or descends from one, or it is a commit of `last`'s
/// change that `last` did not replace with another tree.
fn holds_a_version(
    opened: &knives::jj::Repo,
    writes: &EarlierWrites,
    (last, versions): (&CommitId, &[CommitId]),
    parent: &CommitId,
) -> anyhow::Result<bool> {
    for version in versions {
        if version == parent || opened.is_ancestor(version, parent)? {
            return Ok(true);
        }
    }
    Ok(
        opened.change_id_of(parent.as_str())? == opened.change_id_of(last.as_str())?
            && !replaced_by_last(opened, writes, parent, last)?,
    )
}

/// The visible commits of `commit`'s change and its standing rewrites
/// ([`knives::jj::Repo::standing_rewrites_of`]), other than `commit`, each
/// once.
fn copies_of(opened: &knives::jj::Repo, commit: &CommitId) -> anyhow::Result<Vec<CommitId>> {
    let change = opened.change_id_of(commit.as_str())?;
    let mut copies: Vec<CommitId> = Vec::new();
    for copy in opened
        .visible_commits_of_change(change.as_str())?
        .into_iter()
        .chain(opened.standing_rewrites_of(commit)?)
    {
        if copy != *commit && !copies.contains(&copy) {
            copies.push(copy);
        }
    }
    Ok(copies)
}

/// Whether `end`, an old chain's end ([`old_chain_ends`]), holds `other`, an
/// earlier write among the same parents: `other` is `end`, a Git ancestor
/// of it, or a commit whose rewrite in its metadata alone is a Git ancestor
/// of it ([`knives::jj::Repo::is_metadata_rewrite`]), as a release made on
/// a re-signed copy of the last record is. A rewrite that changed `other`'s
/// tree or parents does not count: `end` lacks what `other` holds, or holds
/// changes `other` lacks, so neither tree reads the release's drift alone.
fn end_holds(opened: &knives::jj::Repo, end: &CommitId, other: &CommitId) -> anyhow::Result<bool> {
    if other == end || opened.is_ancestor(other, end)? {
        return Ok(true);
    }
    for copy in copies_of(opened, other)? {
        if opened.is_ancestor(&copy, end)?
            && opened.is_metadata_rewrite(other.as_str(), copy.as_str())?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The first of `carriers`, an old chain's end among `ends`, that holds
/// every other carrier ([`end_holds`]): the release the published commit
/// was made on. `None` where no end holds them all, or there is no end.
fn holding_end<'c>(
    opened: &knives::jj::Repo,
    carriers: &'c [CommitId],
    ends: &[CommitId],
) -> anyhow::Result<Option<&'c CommitId>> {
    'ends: for end in carriers.iter().filter(|carrier| ends.contains(carrier)) {
        for other in carriers {
            if !end_holds(opened, end, other)? {
                continue 'ends;
            }
        }
        return Ok(Some(end));
    }
    Ok(None)
}

/// The carrier the published commit's drift is read from. On a record on
/// a new upstream base, the old chain's end that holds every other carrier
/// ([`holding_end`]), so a release that merges the last record as well as
/// its end reads as one that merges the end alone, in either order; where
/// there is an end and none holds them all, [`new_base_parents_refused`]
/// already refused the record. Else, and on every other record, the first
/// carrier, `None` where there is none.
fn drift_carrier<'c>(
    opened: &knives::jj::Repo,
    carriers: &'c [CommitId],
    ends: &[CommitId],
) -> anyhow::Result<Option<&'c CommitId>> {
    Ok(holding_end(opened, carriers, ends)?.or_else(|| carriers.first()))
}

/// A correction's ordinary withdrawals and the transient qualification
/// witnesses that authorized its new chain steps.
#[derive(Default)]
struct Correction {
    withdrawals: Vec<Withdrawal>,
    supersessions: release::SupersessionEvidence,
}

/// The withdrawal of a recorded write of a fixed release branch that the
/// publish remote never held, which `cut --corrects` writes just before the
/// event that records the branch's published commit in its place
/// ([`knives::release_model::Withdrawn`]): one for the write it names, and
/// one for each earlier write withdrawn with it ([`correction`]).
struct Withdrawal {
    /// The fixed branch.
    name: String,
    kind: RecordedWriteKind,
    /// The withdrawn write.
    write: CommitId,
    /// The members its event records
    /// ([`knives::release_model::recorded_write_members`]).
    members: Vec<CommitId>,
    /// The parent list its event records, a carrier among them
    /// ([`knives::release_model::recorded_write_parents`]): never its
    /// members, which for a record of plain commits are kept members and no
    /// parents.
    parents: Vec<CommitId>,
    /// The publish remote and its commit of the branch.
    remote: String,
    published: CommitId,
}

impl Withdrawal {
    /// The event's text as the reads before the record see it, which the
    /// recorded text begins with ([`Self::recorded_text`]).
    fn text(&self) -> String {
        knives::release_model::withdrawal_text(
            &self.name,
            (self.kind, &self.write),
            (&self.remote, &self.published),
        )
    }

    /// The event's text as it is recorded and printed: [`Self::text`], then
    /// each member of the withdrawn write that the published commit does not
    /// carry, of `drops` ([`Self::drops`]), or that it carries every one.
    /// The names are raw.
    fn recorded_text(&self, drops: &[release::RecordedMember]) -> String {
        let published = self.published.short();
        if drops.is_empty() {
            return format!("{}; {published} carries every member of it", self.text());
        }
        let names: Vec<&str> = drops.iter().map(|member| member.name.as_str()).collect();
        format!(
            "{}; {published} does not carry {} member(s) of it: {}",
            self.text(),
            names.len(),
            names.join(", ")
        )
    }

    fn evidence(&self) -> Vec<String> {
        vec![
            self.write.as_str().to_owned(),
            self.published.as_str().to_owned(),
        ]
    }

    /// The event as the ledger will hold it, for the reads before it is
    /// written: its subject and evidence are what [`Self::event`] writes,
    /// and its text is what the recorded text begins with, all that a read
    /// takes from it ([`knives::release_model::withdrawn_write`]).
    fn entry(&self) -> knives::ledger::Entry {
        knives::ledger::Entry {
            ts: String::new(),
            owner: String::new(),
            email: None,
            subject: Some(self.name.clone()),
            kind: Kind::Event,
            historical: None,
            inherited_predecessor: None,
            disposition: None,
            statement: None,
            text: self.text(),
            evidence: self.evidence(),
            anchor: None,
            anchor_ref: None,
            pr: None,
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
        }
    }

    /// Each member of the withdrawn write that the published commit does not
    /// carry: the members of that write alone, each held against the
    /// published commit as the composition gate holds a recorded write's
    /// ([`release::uncarried_recorded_members`]), with the gate's base, trunk
    /// and tips. `parents` are the members that read as carried with no
    /// reading of their lines: the members the cut event keeps
    /// ([`kept_members`]), for a merge with the gate's parents among them,
    /// for a release of plain commits those its record keeps. `members` are
    /// the members of the published commit, which the drop rule and the
    /// trunk guard read ([`release::CompositionDelta::members`]): for a merge
    /// the members of the release in hand at the base, as the gate itself
    /// reads them ([`CompositionGate::members`]); for a release of plain
    /// commits, which merges no member and whose parents are plain commits,
    /// those its record keeps, its carrier's recorded members, which it
    /// carries through its history. So the withdrawal names as not carried
    /// no member that the cut event keeps, such as one whose line the
    /// published commit lost, which the cut event records as lost. The gate
    /// itself holds the published commit against the writes the withdrawal
    /// leaves, so only this names what leaves the record with the withdrawn
    /// write.
    fn drops(
        &self,
        gate: &CompositionGate<'_>,
        (parents, members): (&[CommitId], &[CommitId]),
    ) -> anyhow::Result<Vec<release::RecordedMember>> {
        // The withdrawn write is the one write this check reads, with the
        // members and the parent list its event records: each of its members
        // is read against it, and with no write after it, no write left one
        // out ([`CompositionBaseline::left_out`]): each is read by its lines.
        let write = RecordedCut {
            kind: self.kind,
            name: self.name.clone(),
            commit: self.write.clone(),
            members: self.members.clone(),
            parents: self.parents.clone(),
            predecessor: None,
        };
        let baseline = CompositionBaseline::of_write(write, gate.entry.release_scheme());
        let check = release::uncarried_recorded_members(
            gate.opened,
            gate.path,
            &mut release::CutSubject::Committed(&self.published),
            &release::CompositionDelta {
                baseline: &baseline,
                pins: &gate.pins,
                parents,
                members,
                base: gate.base,
                trunk: gate.trunk,
                tips: gate.tips,
                fixes: &release::SeriesFixes::default(),
            },
        )?;
        Ok(check.dropped)
    }

    /// The event, its text naming `drops` ([`Self::recorded_text`]), built
    /// before anything is written; the cut appends it, then prints its text
    /// as the line that says so, only once its write lands.
    fn event(&self, drops: &[release::RecordedMember]) -> EventDraft {
        EventDraft {
            subject: Some(self.name.clone()),
            historical: None,
            inherited_predecessor: None,
            text: self.recorded_text(drops),
            evidence: self.evidence(),
            parents: Vec::new(),
            fix_files: Vec::new(),
            loss_references: Vec::new(),
        }
    }
}

/// The withdrawals `cut --corrects WRITE` asks for, the one of WRITE first,
/// or the refusal's exit after saying why, writing nothing.
///
/// WRITE must name the newest recorded write of `name`, the fixed branch,
/// in `ledger`; the composition in hand, `previous`, must be the publish
/// remote's commit of the branch, or with `--at` (`at`) the commit it names,
/// which the publish remote holds ([`fixed_record_at`]); the publish
/// remote's commit must be neither the write, nor a rewrite that stands for
/// it, nor a descendant of either, as a write it holds was published
/// ([`unpushed_newest_write`]); no tag or `record: published` note may name
/// the write; and this repository's operation history must show the exact
/// write visible before it became hidden
/// ([`knives::jj::Repo::local_abandonment`]): a correction withdraws only a
/// write that this clone made and then abandoned. A hidden import proves
/// nothing, and one clone never withdraws another clone's live write.
///
/// With WRITE it withdraws each earlier write that WRITE replaces, directly
/// or through the writes below it, that the publish remote never held and
/// that no tag or `record: published` note names ([`replaced_writes`]):
/// each write an `adopt` names, whether or not this repository holds it,
/// and each write the chain steps to below an edit by `include`, `drop`,
/// `advance` or `rebase` that this repository holds and abandoned, or that
/// a later recorded write of the branch, held here and published without
/// holding it, supersedes while this clone does not keep it visible.
/// Withdrawn alone, WRITE could leave such a write as the newest recorded
/// write, and the record would be refused. Any other write ends the chain
/// and stays recorded.
///
/// Each refusal of a write that this clone did not abandon says how to
/// keep it, and the way on without it, each by a command that works in
/// this clone ([`unwithdrawable`]).
fn correction(
    (repo, opened, entry, tips): (
        &RepoName,
        &knives::jj::Repo,
        &knives::config::RepoEntry,
        &knives::detect::BookmarkTips,
    ),
    (name, corrects, at): (&str, &str, bool),
    (ledger, previous): (&[knives::ledger::Entry], Option<&(BookmarkRef, CommitId)>),
) -> anyhow::Result<Result<Correction, Exit>> {
    let remote = entry.publish_remote();
    let shown = inline_human_text(name);
    let refuse = |why: String| -> anyhow::Result<Result<Correction, Exit>> {
        println!(
            "{repo}: refusing to cut {shown} --corrects {}: {why}; nothing was written",
            shell_word(corrects)
        );
        Ok(Err(Exit::Incomplete))
    };
    let Some(published) = tips.get(&BookmarkRef::Remote {
        branch: BranchName::new(name),
        remote: RemoteName::new(remote),
    }) else {
        return refuse(format!(
            "{shown}@{remote} names no commit, and a correction records that commit"
        ));
    };
    let Some((_, recorded)) = previous.filter(|(_, commit)| at || commit == published) else {
        return refuse(format!(
            "the composition in hand is not {shown}@{remote} ({}), the commit a correction \
             records: `jj bookmark set {} -r {} --allow-backwards` moves it there",
            published.short(),
            shell_word(name),
            published.short()
        ));
    };
    let Some((event, newest)) = knives::release_model::recorded_write_events(ledger, name).next()
    else {
        return refuse(format!("the ledger records no write of {shown}"));
    };
    if !names_commit(corrects, &newest.commit) {
        return refuse(format!(
            "{shown}'s newest write is {}, and --corrects withdraws only that one",
            inline_human_text(&release::described_write(&newest))
        ));
    }
    let Ok(identity) = opened.resolve_commit(newest.commit.as_str()) else {
        return refuse(format!(
            "this repository does not hold {}, so nothing here can tell that the publish remote \
             never held it; fetch it with `knives sync` first",
            inline_human_text(newest.commit.short())
        ));
    };
    if unpushed_newest_write(opened, (ledger, name), published)?.is_none() {
        return refuse(format!(
            "{shown}@{remote} ({}) holds that write or a rewrite of it, so it was published",
            published.short()
        ));
    }
    let baseline = CompositionBaseline::read(ledger, entry, None);
    if let Some(proof) = baseline.independent_publication(opened, name, &identity)? {
        return refuse(format!(
            "{} was published: {}; a correction never withdraws a published write",
            identity.short(),
            inline_human_text(&proof),
        ));
    }
    let evidence = opened.local_abandonment(&newest.commit)?;
    if let Some(why) = unwithdrawable(
        opened,
        (ledger, name, remote),
        (&newest, published, recorded, at),
        evidence,
    )? {
        return refuse(why);
    }
    let ReplacedWrites {
        writes: replaced,
        supersessions,
    } = replaced_writes(opened, (ledger, name), &baseline, (&identity, published))?;
    for line in supersessions.lines() {
        println!("{line}");
    }
    let withdrawals = std::iter::once((event, newest))
        .chain(replaced)
        .map(|(event, write)| Withdrawal {
            name: name.to_owned(),
            kind: write.kind,
            members: knives::release_model::recorded_write_members(event, name),
            parents: knives::release_model::recorded_write_parents(event),
            write: write.commit,
            remote: remote.to_owned(),
            published: recorded.clone(),
        })
        .collect();
    Ok(Ok(Correction {
        withdrawals,
        supersessions,
    }))
}

/// Why `cut --corrects` refuses `newest`, the newest recorded write of the
/// fixed branch `name`, which `published`, the commit of `remote`, the
/// publish remote, does not hold, where `evidence` shows no abandonment of
/// it in this clone ([`knives::jj::Repo::local_abandonment`]), with how to
/// keep it and the way on without it; `None` where this clone abandoned it,
/// the one write a correction withdraws. `recorded` is the commit the
/// correction records, which `--at` names where `at` says so. Each command
/// it names works in this clone.
///
/// A write is kept by the move of the branch to it, pushed, only where that
/// move leaves nothing the publish remote holds behind
/// ([`moves_behind_published`]); otherwise by the record of `recorded` as
/// it is, then the carry of what the write held past `published`
/// ([`fix_forward`]), since knives never moves the branch behind its publish
/// remote. The way on without it:
///
/// - A visible write is still to be pushed: it is abandoned, then the
///   correction runs again, which records `recorded`; past the published
///   commit, that abandon and correction are the record that keeping it
///   takes.
/// - An import that this clone never kept visible is another clone's write:
///   the plain cut with `--allow-drop` naming it records `recorded` not held
///   against it, as a clone without it would ([`run_release`]); past the
///   published commit, that cut is the record that keeping it takes.
/// - A write whose history the walk read only to its bound
///   ([`knives::jj::MAX_HISTORY_OPS`]) may still be this clone's own: the
///   correction runs in the clone that made it. Past the published commit,
///   the plain cut, which holds it as a write this clone holds, records
///   `recorded` with each drop that it names stated.
fn unwithdrawable(
    opened: &knives::jj::Repo,
    (ledger, name, remote): (&[knives::ledger::Entry], &str, &str),
    (newest, published, recorded, at): (
        &knives::release_model::RecordedWrite,
        &CommitId,
        &CommitId,
        bool,
    ),
    evidence: LocalAbandonment,
) -> anyhow::Result<Option<String>> {
    let behind = || moves_behind_published(opened, (ledger, name), (published, &newest.commit));
    let (write, p, r) = (newest.commit.short(), published.short(), recorded.short());
    let described = || inline_human_text(&release::described_write(newest));
    let keep = || keep_write(name, &newest.commit);
    let words = CorrectionWords {
        name,
        remote,
        write: &newest.commit,
        published,
        recorded,
        at,
    };
    let import = || {
        format!(
            "{} is another clone's write: this clone holds it only as an import that it never \
             kept visible, and a correction withdraws only a write that this clone made and then \
             abandoned",
            described()
        )
    };
    let unproven = || {
        format!(
            "this clone's operation log shows {} visible in none of the {} operations read back \
             from its head, and holds more, so nothing here proves that this clone made it and \
             then abandoned it, the only write a correction withdraws",
            described(),
            knives::jj::MAX_HISTORY_OPS
        )
    };
    let elsewhere = "to withdraw it, run this correction in the clone that made it";
    Ok(Some(match evidence {
        LocalAbandonment::Abandoned => return Ok(None),
        LocalAbandonment::Visible if behind()? => format!(
            "{} is visible, so it is not abandoned, and a correction withdraws only a write \
             nothing keeps; {}: abandon it (`jj abandon {write}`) and run this again, which \
             records {p} and names each member of it that {p} lacks; then, {}",
            described(),
            words.past(),
            words.forward()
        ),
        LocalAbandonment::Visible => format!(
            "{} is visible, so it is not abandoned, and a correction withdraws only a write \
             nothing keeps: to keep it, {}; to withdraw it, abandon it first (`jj abandon \
             {write}`)",
            described(),
            keep()
        ),
        LocalAbandonment::NeverVisible if behind()? => {
            format!("{}. {}", import(), words.record_and_fix_forward())
        }
        LocalAbandonment::NeverVisible => format!(
            "{}. To keep it, {}; to record {r} without it, {}",
            import(),
            keep(),
            words.without()
        ),
        LocalAbandonment::Unknown if behind()? => format!(
            "{}. {}: to keep it, record {r} as it is with `knives release cut{}`, naming with \
             --allow-drop each drop that it names; then, {}; {elsewhere}",
            unproven(),
            words.past(),
            words.at_rev(),
            words.forward()
        ),
        LocalAbandonment::Unknown => format!("{}. To keep it, {}; {elsewhere}", unproven(), keep()),
    }))
}

/// How `cut --corrects` says to keep `write`, the newest recorded write of
/// the fixed branch `name`, by the move of the branch to it, pushed: the way
/// to keep it where that move leaves nothing the publish remote holds behind
/// ([`moves_behind_published`]). The plain cut's refusal says it in these
/// words where this clone holds the write only as an import
/// ([`imported_remedy`]). The name and the commit are a ledger entry's
/// subject and first evidence string: the name shown escaped, and each
/// quoted for the shell inside the command.
fn keep_write(name: &str, write: &CommitId) -> String {
    format!(
        "move {} to it (`jj bookmark set {} -r {} --allow-backwards`) and push it",
        inline_human_text(name),
        shell_word(name),
        shell_word(write.short())
    )
}

/// How `cut --corrects` names the ways on with `write`, the newest recorded
/// write of the fixed branch `name`, that `published`, the commit of its
/// publish remote `remote`, does not hold, other than the move of the branch
/// to it ([`keep_write`]): the cut that records `recorded` not held against
/// it, with `--at` where `at` says so, and, where the move would leave
/// `published` behind ([`moves_behind_published`]), the carry of what the
/// write held past `published` once that cut is recorded ([`fix_forward`]),
/// since knives never moves the branch behind its publish remote
/// ([`unwithdrawable`]). The plain cut's refusal says the record and the
/// fix-forward in these words where this clone holds the write only as an
/// import ([`imported_remedy`]). The name is a ledger entry's subject, shown
/// escaped; the remote is a registry value, like every other, and not escaped.
#[derive(Clone, Copy)]
struct CorrectionWords<'a> {
    name: &'a str,
    remote: &'a str,
    write: &'a CommitId,
    published: &'a CommitId,
    recorded: &'a CommitId,
    at: bool,
}

impl CorrectionWords<'_> {
    /// Why the move is not named: the publish remote's commit holds commits
    /// that the write lacks, and knives never moves the branch behind it.
    fn past(self) -> String {
        format!(
            "{shown}@{} ({}) holds commits that it lacks, and knives never moves {shown} behind \
             its publish remote",
            self.remote,
            self.published.short(),
            shown = inline_human_text(self.name)
        )
    }

    /// The carry of what the write held past the publish remote's commit.
    fn forward(self) -> String {
        fix_forward(self.name, self.published, ("what it held", ""))
    }

    /// ` --at REV` where the cut records REV, else nothing.
    fn at_rev(self) -> String {
        if self.at {
            format!(" --at {}", self.recorded.short())
        } else {
            String::new()
        }
    }

    /// The plain cut that records `recorded` not held against the write.
    fn without(self) -> String {
        format!(
            "run `knives release cut --allow-drop {}{}`, which records {} not held against it",
            shell_word(self.write.short()),
            self.at_rev(),
            self.recorded.short()
        )
    }

    /// Past the publish remote's commit: the record of `recorded` not held
    /// against the write, then the carry of what it held past that commit.
    fn record_and_fix_forward(self) -> String {
        format!(
            "{}: {}; then, {}",
            self.past(),
            self.without(),
            self.forward()
        )
    }
}

/// The writes [`replaced_writes`] withdraws, each beside its event, and the
/// same-name supersession of each write that a compose-afresh step crossed
/// only because a later recorded published write of the name supersedes it.
#[derive(Default)]
struct ReplacedWrites<'a> {
    writes: Vec<(
        &'a knives::ledger::Entry,
        knives::release_model::RecordedWrite,
    )>,
    supersessions: release::SupersessionEvidence,
}

/// The recorded writes of `name`, a fixed branch, that `cut --corrects`
/// withdraws with its newest recorded write in `ledger`, `newest` by its
/// full identity: each earlier write that the newest write replaces,
/// directly or through the writes below it, and that `published`, the
/// publish remote's commit of the branch, never held, the newest first.
///
/// An `adopt` event names the write it replaces
/// ([`knives::release_model::adopt_replaces`]): the newest recorded write
/// older than the adopt, in the order of `ledger`
/// ([`knives::release_model::order_writes_by_history`]), whose commit begins
/// as the event says. That write is withdrawn whether or not this
/// repository holds its commit: a write this repository does not hold is in
/// no history it holds, `published`'s among them.
///
/// Below an edit by `include`, `drop`, `advance` or `rebase`
/// ([`knives::release_model::composes_afresh`]), the chain steps to the next
/// older recorded write in that order. Nothing proves that write is the one
/// the edit was made on: another clone's write can sit between them in the
/// ledger, and an edit can be made on an older write than the newest. So a
/// write reached by that step is withdrawn only where this repository holds
/// it and its operation log shows it abandoned here
/// ([`knives::jj::Repo::local_abandonment`]), as `cut --corrects` requires
/// of the newest write, or where the shared same-name rule proves that a
/// later recorded write of the name, held and published, supersedes it
/// ([`CompositionBaseline::supersession`]) and this clone does not keep it
/// visible: that needs neither its object nor its operation log. Any other
/// write ends the chain and stays recorded: another clone's write, one this
/// clone still keeps visible, or one whose abandonment the walk cannot
/// show. The composition gate then holds the record against it as the
/// newest write.
///
/// The chain goes on from each withdrawn write's own event. It ends after a
/// write whose event is neither an `adopt` that names a write nor such an
/// edit, a cut among them; where no older recorded write is the one an
/// `adopt` names, or no older write is left; and before a published write,
/// which stays recorded: one this repository holds that `published` holds
/// ([`published_holds`]), or one that a tag or a `record: published` note
/// names ([`CompositionBaseline::independent_publication`]). A commit
/// recorded twice, as an adopt of an older recorded write is, or by a short
/// and a full identity, is withdrawn once, by its commit
/// ([`knives::release_model::Withdrawn`]).
fn replaced_writes<'a>(
    opened: &knives::jj::Repo,
    (ledger, name): (&'a [knives::ledger::Entry], &'a str),
    baseline: &CompositionBaseline<'_>,
    (newest, published): (&CommitId, &CommitId),
) -> anyhow::Result<ReplacedWrites<'a>> {
    let mut writes = knives::release_model::recorded_write_events(ledger, name);
    let Some((mut link, _)) = writes.next() else {
        return Ok(ReplacedWrites::default());
    };
    let mut chain = ReplacedWrites::default();
    let mut withdrawn = vec![newest.clone()];
    // Each search goes on from the last write reached, so only an older
    // write answers.
    loop {
        let (replaced, stepped) = match knives::release_model::adopt_replaces(link, name) {
            Some(prefix) => (
                writes.find(|(_, older)| older.commit.short() == prefix),
                false,
            ),
            None if knives::release_model::composes_afresh(link) => (writes.next(), true),
            None => break,
        };
        let Some((event, write)) = replaced else {
            break;
        };
        let held = opened.resolve_commit(write.commit.as_str()).ok();
        let is_held = held.is_some();
        let identity = held.map_or_else(|| baseline.write_identity(opened, &write.commit), Ok)?;
        if (is_held && published_holds(opened, &identity, published)?)
            || baseline
                .independent_publication(opened, name, &identity)?
                .is_some()
        {
            break;
        }
        let qualified = if stepped
            && (!is_held || opened.local_abandonment(&identity)? != LocalAbandonment::Abandoned)
        {
            let Some(recorded) = baseline
                .writes
                .iter()
                .find(|recorded| recorded.name == name && recorded.commit == write.commit)
            else {
                break;
            };
            let Some(proof) = baseline.supersession(opened, recorded)? else {
                break;
            };
            if is_held && opened.is_visible(&identity)? {
                break;
            }
            Some(proof)
        } else {
            None
        };
        link = event;
        if !withdrawn.contains(&identity) {
            withdrawn.push(identity);
            chain.supersessions.extend_writes(qualified);
            chain.writes.push((event, write));
        }
    }
    Ok(chain)
}

/// The newest recorded write of `name`, a fixed branch, in `ledger`, which
/// orders its writes by their history
/// ([`knives::release_model::order_writes_by_history`]), where
/// `published`, the publish remote's commit of the branch, never held it:
/// this repository holds the write, and `published` does not
/// ([`published_holds`]). `None` otherwise, and where this repository does
/// not hold the write: nothing here can tell that write from one a fetch
/// would bring, and the composition gate refuses to be held against it
/// ([`release::CompositionCheck::absent_write`]).
fn unpushed_newest_write(
    opened: &knives::jj::Repo,
    (ledger, name): (&[knives::ledger::Entry], &str),
    published: &CommitId,
) -> anyhow::Result<Option<knives::release_model::RecordedWrite>> {
    let Some((_, newest)) = knives::release_model::recorded_write_events(ledger, name).next()
    else {
        return Ok(None);
    };
    if opened.resolve_commit(newest.commit.as_str()).is_err()
        || published_holds(opened, &newest.commit, published)?
    {
        return Ok(None);
    }
    Ok(Some(newest))
}

/// The newest recorded write of `name`, a fixed branch, that the publish
/// remote's commit of the branch, which `tips` read, does not hold
/// ([`unpushed_newest_write`]), with how this clone's operation log holds it
/// ([`knives::jj::Repo::local_abandonment`]); `None` where the publish
/// remote names no commit of the branch, or where there is no such write.
fn unpushed_newest(
    opened: &knives::jj::Repo,
    (ledger, name): (&[knives::ledger::Entry], &str),
    (entry, tips): (&knives::config::RepoEntry, &knives::detect::BookmarkTips),
) -> anyhow::Result<Option<(knives::release_model::RecordedWrite, LocalAbandonment)>> {
    let Some(published) = tips.get(&BookmarkRef::Remote {
        branch: BranchName::new(name),
        remote: RemoteName::new(entry.publish_remote()),
    }) else {
        return Ok(None);
    };
    let Some(write) = unpushed_newest_write(opened, (ledger, name), published)? else {
        return Ok(None);
    };
    let evidence = opened.local_abandonment(&write.commit)?;
    Ok(Some((write, evidence)))
}

/// Whether a move of the release `name` to `write`, its newest recorded
/// write, would leave `published`, the publish remote's commit of it,
/// behind: `published` is not the write, nor in the write's history, nor a
/// write of the name that the ledger records or a rewrite of one (the same
/// change), which the newest write supersedes. A commit published outside
/// knives, on the write or beside it, is such a commit; knives never moves
/// a release behind what its publish remote holds, so a refusal then says
/// to record that commit as it is, naming what it lacks, and to carry that
/// past it ([`fix_forward`]).
/// Where this repository does not hold the write, nothing here can read
/// the write's history, so only a recorded write keeps the move. A ledger
/// may give a commit short, so a recorded id names a commit only where it
/// gives at least 12 characters of it, as `--corrects` reads one
/// ([`names_commit`]): an empty or shorter id, as a peer's ledger can
/// carry, names no commit, and never brings the move back.
fn moves_behind_published(
    opened: &knives::jj::Repo,
    (ledger, name): (&[knives::ledger::Entry], &str),
    (published, write): (&CommitId, &CommitId),
) -> anyhow::Result<bool> {
    let held =
        |id: &CommitId| id.as_str().len() >= 12 && opened.resolve_commit(id.as_str()).is_ok();
    if names_commit(write.as_str(), published)
        || (held(write) && opened.is_ancestor(published, write)?)
    {
        return Ok(false);
    }
    let change = opened.change_id_of(published.as_str())?;
    for (_, recorded) in knives::release_model::recorded_write_events(ledger, name) {
        if names_commit(recorded.commit.as_str(), published)
            || (held(&recorded.commit) && opened.change_id_of(recorded.commit.as_str())? == change)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The composition that a fixed branch's `cut --at REV` records: REV, under
/// the branch's ref, where it is the publish remote's commit of the branch
/// or in its history; or the refusal's exit after saying why, writing
/// nothing. A record names a commit the publish remote holds, so releases
/// published one on the other are recorded in order, each by its own
/// commit, the oldest first, and a published release that a newer recorded
/// write descends from, or whose own record is an edit or an `adopt`, is
/// recorded as one the ledger missed ([`missed_release`]).
fn fixed_record_at(
    repo: &RepoName,
    (opened, entry, tips): (
        &knives::jj::Repo,
        &knives::config::RepoEntry,
        &knives::detect::BookmarkTips,
    ),
    (name, at): (&str, &str),
) -> anyhow::Result<Result<(BookmarkRef, CommitId), Exit>> {
    let remote = entry.publish_remote();
    let shown = inline_human_text(name);
    let refuse = |why: String| -> anyhow::Result<Result<(BookmarkRef, CommitId), Exit>> {
        println!(
            "{repo}: refusing to cut {shown} --at {}: {why}; nothing was written",
            inline_human_text(at)
        );
        Ok(Err(Exit::Incomplete))
    };
    let commit = match opened.resolve_commit(at) {
        Ok(commit) => commit,
        Err(error) => {
            return refuse(format!(
                "it does not resolve to one commit ({})",
                problem_human_text(&error.to_string())
            ));
        }
    };
    let Some(published) = tips.get(&BookmarkRef::Remote {
        branch: BranchName::new(name),
        remote: RemoteName::new(remote),
    }) else {
        return refuse(format!(
            "{shown}@{remote} names no commit, and a record of {shown} names a commit it holds"
        ));
    };
    if commit != *published && !opened.is_ancestor(&commit, published)? {
        return refuse(format!(
            "{shown}@{remote} ({}) does not hold {}, and a record of {shown} names a commit it \
             holds",
            published.short(),
            commit.short()
        ));
    }
    Ok(Ok((BookmarkRef::Local(BranchName::new(name)), commit)))
}

/// A published release of a fixed branch that the ledger missed, which
/// `cut --at` records ([`missed_release`]).
struct MissedRelease {
    /// The newest recorded write that descends from the release; `None`
    /// where none does and the release's own record is an edit or an
    /// `adopt`, which is no cut event.
    newer: Option<knives::release_model::RecordedWrite>,
    /// The newest recorded write the release descends from, which its
    /// record is read against.
    follows: knives::release_model::RecordedWrite,
}

impl MissedRelease {
    /// What the record of `published`, the release, says after the
    /// recorded line where a newer recorded write descends from it: where
    /// it stands among the writes of `name`; `None` where none does. The
    /// name is a ledger entry's subject and each write a ledger entry's
    /// first evidence string, so each is escaped.
    fn line(&self, repo: &RepoName, (name, published): (&str, &CommitId)) -> Option<String> {
        let newer = self.newer.as_ref()?;
        let shown = inline_human_text(name);
        let newer = inline_human_text(newer.commit.short());
        Some(format!(
            "{repo}: {} is a release in the history of {shown}'s recorded write {newer}, \
             published and not recorded before: it was read against {}, the recorded write it \
             follows, and every reader of {shown}'s writes takes it as older than {newer}",
            published.short(),
            inline_human_text(&release::described_write(&self.follows))
        ))
    }
}

/// Whether `cut --at REV` on the fixed branch `name` records a release the
/// ledger missed, and the ledger that record reads.
///
/// Such a REV is one that a recorded write this repository holds descends
/// from: a release published before that write and recorded after it. It
/// is also one that no such write descends from whose own record is an edit
/// or an `adopt` this repository holds, such as the fast-forward recipe's
/// `adopt` before a later release was published on it: an edit or an
/// `adopt` is no cut event, so it is no record of a release. Otherwise
/// `Ok(None)`, and the record reads the whole ledger, as one of a commit
/// newer than every recorded write does; a REV that a cut event records is
/// then refused by [`run_release`]'s fixed-branch gate. REV is recorded only
/// where no cut event records it (else it `is already recorded`), and where
/// a tag or a `record: published` note of `name` names it: a commit in the
/// branch's history that nothing publishes, such as a member, or a merge
/// never released, is no release. It is then read against the newest
/// recorded write in its history, never against its own edit or `adopt` nor
/// a later write: `ledger` keeps no write that the order of the branch's
/// writes puts after that one ([`knives::release_model::ledger_as_of`]), so
/// a newer write, held here or not, neither holds REV to its members nor
/// stops the record. With no recorded write in its history, nothing records
/// the release REV was published on, and it is refused. Releases published
/// one on the other are so recorded in the order of their history, the
/// oldest first: REV whose parent is an older release no event records is
/// refused, naming that parent ([`refuse_unknown_release_parents`]). `Err`
/// is the exit of a refusal, after saying why; nothing is written.
fn missed_release(
    repo: &RepoName,
    (opened, ledger): (&knives::jj::Repo, &mut Vec<knives::ledger::Entry>),
    (name, commit): (&str, &CommitId),
) -> anyhow::Result<Result<Option<MissedRelease>, Exit>> {
    let shown = inline_human_text(name);
    let refuse = |why: String| -> anyhow::Result<Result<Option<MissedRelease>, Exit>> {
        println!(
            "{repo}: refusing to cut {shown} --at {}: {why}; nothing was written",
            commit.short()
        );
        Ok(Err(Exit::Incomplete))
    };
    let recorded = ledger.as_slice();
    let cut = knives::release_model::recorded_writes(recorded, name).any(|write| {
        write.kind == RecordedWriteKind::Cut && names_commit(write.commit.as_str(), commit)
    });
    let newer = knives::release_model::newest_write_after(opened, (recorded, name), commit)?;
    // Where REV stands among the recorded writes, which each refusal below
    // names: in the history of `newer`, or the commit of its own edit or
    // `adopt`.
    let standing = match &newer {
        Some(newer) => {
            // `newer`'s commit is a ledger entry's first evidence string.
            let shown_newer = inline_human_text(newer.commit.short());
            if cut {
                // `newer` is the newest recorded write that this repository
                // holds and whose history holds REV, which is the branch's
                // newest recorded write only where no newer one is recorded.
                let standing = if knives::release_model::recorded_writes(recorded, name)
                    .next()
                    .is_some_and(|newest| newest.commit == newer.commit)
                {
                    format!(
                        "it is {shown}'s newest recorded write ({shown_newer}) or in its history"
                    )
                } else {
                    format!("it is in the history of {shown}'s recorded write {shown_newer}")
                };
                return refuse(format!("{standing}, and a cut of it is already recorded"));
            }
            format!("it is in the history of {shown}'s recorded write {shown_newer}")
        }
        None if cut => return Ok(Ok(None)),
        None => {
            let Some(own) = knives::release_model::recorded_writes(recorded, name).find(|write| {
                write.kind == RecordedWriteKind::Edit
                    && opened
                        .resolve_commit(write.commit.as_str())
                        .is_ok_and(|held| held == *commit)
            }) else {
                return Ok(Ok(None));
            };
            // `own`'s commit is a ledger entry's first evidence string.
            format!(
                "it is the commit of {}, which is no cut event",
                inline_human_text(&release::described_write(&own))
            )
        }
    };
    if !release::PublishedNotes::read(recorded, name).tag_or_note_publishes(opened, commit)? {
        return refuse(format!(
            "{standing}, and it is not published: no tag names it, and no `record: published` \
             note of {shown} names it, so it is no release the ledger missed"
        ));
    }
    let Some(follows) = knives::release_model::ledger_as_of(opened, (ledger, name), commit)? else {
        return refuse(format!(
            "{standing}, and no recorded write of {shown} is in its own history, so nothing \
             records the release it was published on"
        ));
    };
    Ok(Ok(Some(MissedRelease { newer, follows })))
}

/// A fixed branch's published release of plain commits on a recorded write
/// ([`plain_release`]), which its cut records.
struct PlainRelease {
    /// The recorded write the commits are on: the record's carrier.
    carrier: CommitId,
    /// The files whose content the commits changed over the carrier's tree,
    /// listed as an `adopt` lists its fix by hand: the record's fix by hand,
    /// which every later cut holds file by file
    /// ([`knives::release_model::plain_commits_carrier`]).
    fix: Vec<knives::ledger::FixFile>,
    /// Whether a merge is among the commits: the event and the line then say
    /// `commits, merges among them,` where commits of one parent each say
    /// `plain commit(s)`. No reader parses either: every one knows the
    /// record by its shape.
    merges: bool,
}

impl PlainRelease {
    /// What the cut event says in place of the member parents it has none
    /// of: the commits, `plain commit(s)` or `commits, merges among them,`,
    /// the write they are on, and the files of the fix by hand. The event
    /// keeps each path raw.
    fn event_text(&self) -> String {
        let commits = if self.merges {
            "commits, merges among them,"
        } else {
            "plain commit(s)"
        };
        let files: Vec<&str> = self.fix.iter().map(|file| file.path.as_str()).collect();
        if files.is_empty() {
            return format!(
                "{commits} on {}, which change no file of it",
                self.carrier.short()
            );
        }
        format!(
            "{commits} on {}, whose change over it is held as a fix by hand in {} file(s): {}",
            self.carrier.short(),
            files.len(),
            files.join(", ")
        )
    }

    /// What the record of `published`, the release of `name`, says after
    /// the recorded line. The name is a ledger entry's subject and each path
    /// is read from the repository, so each is escaped.
    fn line(&self, repo: &RepoName, (name, published): (&str, &CommitId)) -> String {
        let files: Vec<String> = self
            .fix
            .iter()
            .map(|file| inline_human_text(&file.path))
            .collect();
        let listed = if files.is_empty() {
            String::new()
        } else {
            format!(": {}", files.join(", "))
        };
        let (commits, merges) = if self.merges {
            (
                "commits, merges among them,",
                ", and no merge among them is recorded as a release of its own",
            )
        } else {
            ("plain commits", "")
        };
        format!(
            "{repo}: {} is a release of {commits} on {}'s recorded write {}, its carrier: it \
             merges no member and keeps that write's, and its change over that write, in {} \
             file(s){listed}, is recorded as a fix by hand, which every later cut holds file by \
             file{merges}",
            published.short(),
            inline_human_text(name),
            self.carrier.short(),
            files.len()
        )
    }
}

/// Whether `commit`, the composition in hand of the fixed branch `name`, is
/// a published release of plain commits on a recorded write, which the cut
/// records as one cut event whose carrier is that write.
///
/// Such a release is published, a tag or a `record: published` note of
/// `name` naming it, and no event records it as a write (`writes`, where a
/// commit made on top of the release counts only as one that nothing
/// publishes, [`EarlierWrites::published_on_top`]). It is a commit of one
/// parent, as a change by hand pushed on a release is: a published merge is
/// the ordinary record's, which reads its parents as carriers and members
/// ([`refuse_unknown_release_parents`]). Its history reaches a recorded write,
/// the carrier, through one or more commits that no event records: commits
/// of one parent each, or commits with merges among them, as a merge made
/// outside knives of the write and a side line, with changes by hand on it,
/// is. The carrier is the one earlier write in the history of `commit`'s
/// parent ([`EarlierWrites::known`]) whose own history holds every other
/// one, and the commits are those that `commit`'s history holds and the
/// carrier's does not, `commit` among them. It merges no member: its
/// members are the carrier's recorded members, which the gate holds it to,
/// never one of its commits, and their change, the carrier's tree to
/// `commit`'s, file by file, what a side line merged among them brings in
/// included, is the fix by hand that its record holds ([`PlainRelease::fix`]).
/// No merge among them is recorded as a release of its own. A commit of one
/// parent on a recorded write that nothing publishes is no release: it stays
/// `adopt`'s to record ([`release::in_hand_refusal`]), and more such commits
/// are refused as a commit that does not merge the release it was made on
/// ([`refuse_unknown_release_parents`]).
///
/// The record is refused, after saying why, where its walk meets what the
/// record cannot hold, so releases are recorded in the order of their
/// history:
///
/// - where the history of `commit`'s parent holds earlier writes none of
///   which holds every other, as where a merge joins two writes made apart:
///   no one write is the carrier, and the refusal names the writes that no
///   other one holds;
/// - where one of the commits other than `commit` is a release of `name`
///   published and never recorded: a `record: published` note of `name`
///   names it, or a tag names it and its history holds an earlier write of
///   `name`, as a release of the branch is made on one (a tag on a commit
///   that holds none, such as an upstream release that a member or a side
///   line brings in, names no release of the branch). The refusal names each
///   such commit and the `knives release cut --at` of the oldest, which
///   records it first.
///
/// `Ok(None)` for every other commit, one whose parent's history holds no
/// earlier write among them; `Err` the exit of the refusal.
fn plain_release(
    repo: &RepoName,
    (opened, ledger): (&knives::jj::Repo, &[knives::ledger::Entry]),
    (name, commit): (&str, &CommitId),
    writes: &EarlierWrites,
) -> anyhow::Result<Result<Option<PlainRelease>, Exit>> {
    let parents = opened.parent_commits(commit.as_str())?;
    let [first] = parents.as_slice() else {
        return Ok(Ok(None));
    };
    let notes = release::PublishedNotes::read(ledger, name);
    // A commit made on top of the release reads as an earlier write only
    // where nothing publishes it ([`EarlierWrites::published_on_top`]).
    if (writes.contains(commit) && writes.published_on_top() != Some(commit))
        || !notes.tag_or_note_publishes(opened, commit)?
    {
        return Ok(Ok(None));
    }
    // The earlier writes in the parent's history, read in one pass: a commit
    // whose history holds none is on none.
    let known: Vec<&CommitId> = writes.known().collect();
    let reached: Vec<&CommitId> = known
        .iter()
        .zip(opened.in_history_of(&known, first)?)
        .filter_map(|(write, held)| held.then_some(*write))
        .collect();
    if reached.is_empty() {
        return Ok(Ok(None));
    }
    let shown = inline_human_text(name);
    let carrier = match newest_of(opened, &reached)? {
        Ok(carrier) => carrier,
        Err(apart) => {
            let apart: Vec<&str> = apart.iter().map(|write| write.short()).collect();
            println!(
                "{repo}: refusing to cut {shown}: {c}'s history holds {shown}'s recorded writes \
                 {}, none of which holds the others, so no one write is the carrier its \
                 commits are on: knives records a release of commits on the one recorded write \
                 whose history holds every other write in its own; nothing was written",
                apart.join(", "),
                c = commit.short()
            );
            return Ok(Err(Exit::Incomplete));
        }
    };
    let walked = opened.commit_ids_between(std::slice::from_ref(carrier), commit)?;
    // A release of the branch published and never recorded among the
    // commits, each with what publishes it, newest first.
    let mut unrecorded = Vec::new();
    for below in walked.iter().filter(|below| *below != commit) {
        let how = if notes.note_publishes(below) {
            format!("a `record: published` note of {shown} names it")
        } else {
            let tags = opened.tags_on(below)?;
            let Some(tag) = tags.first() else {
                continue;
            };
            if !opened.in_history_of(&known, below)?.contains(&true) {
                continue;
            }
            format!("tag {} names it", inline_human_text(tag))
        };
        unrecorded.push((below, how));
    }
    if let Some((oldest, _)) = unrecorded.last() {
        for (below, how) in unrecorded.iter().rev() {
            println!(
                "{repo}: {} is in {}'s history and not in {}'s, and {how}: a release of {shown} \
                 published and never recorded",
                below.short(),
                commit.short(),
                carrier.short()
            );
        }
        println!(
            "{repo}: refusing to cut {shown}: {c} stands on a release of {shown} that no ledger \
             event records; record it first (`knives release cut --at {o}`), then record {c}; \
             nothing was written",
            c = commit.short(),
            o = oldest.short()
        );
        return Ok(Err(Exit::Incomplete));
    }
    let merges = !opened
        .merge_commits_between(std::slice::from_ref(carrier), commit)?
        .is_empty();
    let changes = knives::jj::resolution_changes(
        opened,
        knives::jj::ResolutionBaseline::Written(carrier),
        commit,
    )?;
    Ok(Ok(Some(PlainRelease {
        fix: super::release_adopt::fix_files(&changes),
        carrier: carrier.clone(),
        merges,
    })))
}

/// The one of `writes`, the earlier writes in one commit's history, whose
/// own history holds every other: `Ok` that write, or `Err` the writes that
/// no other one holds, two or more, where none holds every other. A write
/// that another holds holds no write that one does not, so it is never read
/// again.
fn newest_of<'w>(
    opened: &knives::jj::Repo,
    writes: &[&'w CommitId],
) -> anyhow::Result<Result<&'w CommitId, Vec<&'w CommitId>>> {
    let mut held_by_another = vec![false; writes.len()];
    for (index, write) in writes.iter().enumerate() {
        if held_by_another.get(index).copied().unwrap_or_default() {
            continue;
        }
        let holds = opened.in_history_of(writes, write)?;
        if holds.iter().all(|held| *held) {
            return Ok(Ok(*write));
        }
        for (other, (held, slot)) in holds.into_iter().zip(&mut held_by_another).enumerate() {
            if held && other != index {
                *slot = true;
            }
        }
    }
    Ok(Err(writes
        .iter()
        .zip(held_by_another)
        .filter_map(|(write, held)| (!held).then_some(*write))
        .collect()))
}

/// Refuse the record of `published`, a commit of the fixed branch `name`
/// none of whose `parents` is an earlier write of it (`writes`), where a
/// parent holds one: nothing in the ledger says which parent is the release
/// it was made on. Each such parent may be a release of the branch published
/// on that write and never recorded, or a member built on it, as a landing
/// whose branch the forge deleted is; a parent's place, its descent and its
/// bookmarks do not tell them apart, so knives names each and records
/// nothing. Whether it refused: `false` where no parent holds a write, as in
/// a composition that holds no release of the branch. A published release
/// of plain commits on a recorded write, merges among them or not, never
/// reaches it: its cut records it ([`plain_release`]); the same commits
/// that nothing publishes do, and so does a published merge, whose parents
/// this reads.
fn refuse_unknown_release_parents(
    (repo, opened): (&RepoName, &knives::jj::Repo),
    (name, published): (&str, &CommitId),
    (parents, writes): (&[CommitId], &EarlierWrites),
) -> anyhow::Result<bool> {
    let shown = inline_human_text(name);
    let mut unknown = Vec::new();
    for parent in parents {
        for write in writes.commits() {
            if opened.is_ancestor(write, parent)? {
                unknown.push((parent, write));
                break;
            }
        }
    }
    for (parent, write) in &unknown {
        println!(
            "{repo}: {}, a parent of {}, holds {shown}'s earlier write {} and is no write the \
             ledger records: a release of {shown} published on it and never recorded, or a \
             member built on it",
            parent.short(),
            published.short(),
            write.short()
        );
    }
    if unknown.is_empty() {
        return Ok(false);
    }
    println!(
        "{repo}: refusing to cut {shown}: no parent of {} is a write of {shown} the ledger \
         records, so knives cannot tell which parent is the release it was made on; if a parent \
         above is that release, record it first (`knives release cut --at <commit>`), then cut \
         again; if each is a member, {} does not merge the release it was made on, and knives \
         records only a release that does, or one of plain commits on a recorded write that a \
         tag or a `record: published` note names; nothing was written",
        published.short(),
        published.short()
    );
    Ok(true)
}

/// What a refusal past the publish remote's commit ([`moves_behind_published`])
/// names once the write has recorded `published`, the publish remote's
/// commit of the release `name`, as it is: a merge of `published` and a
/// branch that carries `what`, made after `fetch` (each fetch a fix asks
/// for, [`unread_fetch`]), with the working copy stepped off it, pushed,
/// then the cut again. `published` is then the newest recorded write, so
/// the cut records that merge with `published` as its carrier
/// ([`knives::release_model::EarlierWrites`]) and the branch as a member,
/// and reads the branch's lines against `published`. Nothing the remote
/// holds is rewritten or left behind, and nothing is merged into a commit
/// the ledger has not recorded. A push refuses a commit with no
/// description, so the merge is given one. The name is a ledger entry's
/// subject: shown escaped, and quoted for the shell inside the commands.
fn fix_forward(name: &str, published: &CommitId, (what, fetch): (&str, &str)) -> String {
    let (shown, at) = (inline_human_text(name), published.short());
    format!(
        "to carry {what}, {fetch}make {shown} a merge of {at} and a branch that carries it (`jj \
         new {at} <branch> -m {}`, `jj bookmark set {} -r @`, then `jj new 'trunk()'`), push \
         {shown}, then cut again, which records that merge with {at} as its carrier",
        shell_word(&format!("{name}, fixed forward on {at}")),
        shell_word(name)
    )
}

/// The plan's exit, the consumer pins it scanned, and the ledger it read
/// ([`release::Fetched::plan`]). The cut judges the pins itself, against the
/// release it compares the candidate with: when every pin of that release is
/// frozen, a new dated name is the only editable composition, so the
/// identical-composition refusal must stand down for it.
fn release_plan_exit(
    fork: &Fork<'_>,
    fetched: &release::Fetched,
    consumers: &release::ConsumerInputs<'_>,
    opened: &knives::jj::Repo,
) -> anyhow::Result<(Exit, Vec<knives::pins::Pin>, Vec<knives::ledger::Entry>)> {
    let entry = fork.entry;
    let (plan, ledger) = fetched.plan(fork, consumers)?;
    println!("{}", release::render(&plan));
    let mut exit = release::exit_for(&plan);
    if let Some(lag) = release::trunk_lag(opened, plan.release.as_deref(), &entry.trunk_ref()) {
        // The line names the release, a ref read from the repository.
        println!("  !! {}", inline_human_text(&lag));
        exit = exit.worst(Exit::Findings);
    }
    Ok((exit, plan.pins, ledger))
}

/// Why a cut under a new dated name may start identical to `previous`, at
/// `tip` here and `published` on the publish remote, or `None`: every pin of
/// a dated or series release is frozen, or it is published (a tag or a
/// `record: published` note names its commit), so it cannot be edited in
/// place.
fn verbatim_cut_reason(
    opened: &knives::jj::Repo,
    (pins, scheme, ledger): (
        &[knives::pins::Pin],
        &ReleaseScheme,
        &[knives::ledger::Entry],
    ),
    (previous, tip, published): (&BookmarkRef, &CommitId, Option<&CommitId>),
) -> Result<Option<String>, knives::jj::JjError> {
    let frozen = matches!(scheme, ReleaseScheme::Dated | ReleaseScheme::Series(_))
        && release::repair_effect(pins, previous.branch(), published)
            == release::RepairEffect::NewDatedName;
    let evidence = release::published_release(
        opened,
        ledger,
        release::ReleaseAt {
            scheme,
            name: previous.branch().as_str(),
            commits: &[published, Some(tip)],
        },
    )?;
    // The previous release is a name read from the repository, and the
    // evidence names a tag on it or quotes a ledger note.
    let shown = inline_human_text(previous.branch().as_str());
    Ok(if frozen {
        Some(format!("every pin of {shown} is frozen"))
    } else {
        evidence.map(|evidence| format!("{shown} is published ({})", inline_human_text(&evidence)))
    })
}

/// Say what the audit found; refuse when it failed.
///
/// Inconclusive members are reported without failing the cut: a member
/// whose own path holds an unresolved conflict cannot be read there. Missing
/// or unexplained content refuses the cut, because naming it would look
/// exactly like success while work is gone, and so does a member that lacks
/// a line where this repository does not hold the newest recorded write
/// that lists it ([`release::CutAudit::unread`]): its row names that write
/// and its fetch. The refused candidate was never a published operation, so
/// nothing is abandoned and nothing needs cleanup.
/// A divergence carried from the release in hand reads by how that release
/// stands to its recorded writes (`carried_from`), and an unexplained file
/// names what the drift was measured from (`drift_from`, the audit's
/// [`release::AuditContext::drift_from`]). Under each inconclusive and
/// missing row, the lines name what the member lacks
/// ([`release::lost_lines`]), each line of a member of `lost` with the
/// release that lost it ([`missing_rows`]); after the rows, each line of a
/// member that the cut holds only by its words is named, whether or not the
/// audit passed ([`release::labelled_words_lines`]). Where the missing
/// members are the parents of a fixed branch's published commit whose lines
/// `--allow-loss` may record as lost (`lost`, [`lost_parents`]), the refusal
/// says so before its last line: only where the composition gate holds no
/// record, as its one refusal names those lines otherwise, with its own
/// ([`checked_committed_cut`]).
fn report_cut_audit(
    repo: &RepoName,
    audit: &release::CutAudit,
    (carried_from, drift_from): (
        release::CarriedFrom,
        Option<(&CommitId, release::DriftBase)>,
    ),
    lost: &[release::LostMember],
) -> Option<Exit> {
    for line in &audit.stand_ins {
        println!("{line}");
    }
    for line in audit.supersessions.lines() {
        println!("{line}");
    }
    for name in &audit.carried {
        println!("{}", release::carried_row(name, carried_from));
    }
    for (name, by) in &audit.unresolved {
        println!("{}", release::unresolved_row(name, by));
        for line in audit.unresolved_lines_of(name) {
            println!("{line}");
        }
    }
    // Each name is a member's bookmark, read from the repository.
    for name in &audit.inconclusive {
        println!(
            "  {}: content check inconclusive ({})",
            inline_human_text(name),
            release::INCONCLUSIVE_WHY
        );
        for line in audit.lost_lines_of(name) {
            println!("{line}");
        }
    }
    if audit.passed() {
        for line in audit.words_lines() {
            println!("{line}");
        }
        return None;
    }
    for line in missing_rows(audit, lost) {
        println!("{line}");
    }
    // A member read against a write this repository does not hold: nothing
    // here can tell whether that write already lacked the line, and no older
    // write stands in for it. The write is a ledger entry's evidence.
    for (name, write) in &audit.unread {
        println!(
            "  !! {}: the cut tree lacks a line of it, and the newest recorded write that lists \
             it, {}, is a commit this repository does not hold, so it cannot tell whether that \
             write already lacked the line; fetch {} with `knives sync`, then cut again",
            inline_human_text(name),
            inline_human_text(write.short()),
            inline_human_text(write.short())
        );
        for line in audit.lost_lines_of(name) {
            println!("{line}");
        }
    }
    // Only a drift check finds a file no member explains.
    if let Some((_, base)) = drift_from {
        for file in &audit.unexplained {
            println!("{}", release::unexplained_row(file, base));
        }
    }
    for line in audit.words_lines() {
        println!("{line}");
    }
    if !lost.is_empty() {
        println!(
            "{repo}: refusing to record the published commit without those members' lines; \
             re-run with --allow-loss <reason> to record each lost line as lost, giving the \
             review that judged the loss"
        );
    }
    println!("{repo}: cut discarded; nothing was written at all. Fix the inputs and re-cut.");
    Some(Exit::Incomplete)
}

/// The row of each member `audit` read missing, with the lines that name
/// what it lacks: each line of a member of `lost`, a parent of a fixed
/// branch's published commit whose lines it lost, with the release that
/// lost it ([`lost_release_lines`]), and each other's as the audit reads
/// it. Each name is a member's bookmark, read from the repository, so it
/// is escaped.
fn missing_rows(audit: &release::CutAudit, lost: &[release::LostMember]) -> Vec<String> {
    let mut rows = Vec::new();
    for name in &audit.missing {
        rows.push(format!(
            "  !! {}: the cut tree is missing or diverges from the member's content",
            inline_human_text(name)
        ));
        let member = audit
            .members
            .iter()
            .find(|lines| &lines.label == name)
            .and_then(|lines| lost.iter().find(|lost| lost.member.commit == lines.commit));
        rows.extend(member.map_or_else(
            || audit.lost_lines_of(name),
            |member| lost_release_lines(member, "the published commit"),
        ));
    }
    rows
}

/// The composition gate's inputs: everything the recorded-member check reads
/// beside the cut subject.
struct CompositionGate<'a> {
    /// What the cut subject is held against, read from the fork's ledger
    /// ([`Self::read_baseline`]).
    baseline: CompositionBaseline<'a>,
    pins: knives::release_pins::Pins,
    /// The release cut outside knives that `cut NAME --at` records: NAME and
    /// the commit it is recorded at. `None` for a cut knives writes, and for
    /// the fixed branch's published composition that a cut records.
    record: Option<(&'a str, &'a CommitId)>,
    /// The name whose `record: published` notes say which release lost a
    /// line ([`LossPass`]), and the commit whose history it is looked for in:
    /// on a fixed release branch, the branch and its composition in hand; on
    /// a dated line or a series, the release in hand and its commit; for the
    /// record of a release cut outside knives, NAME and the commit it is
    /// recorded at ([`Self::record`]). The subject's own history, the commit
    /// that a record records or a candidate's parents', says which recorded
    /// member the subject merges: a member it merges whose lines it lacks is
    /// lost, not dropped, unless it is a drop ([`sort_out_losses`]), on every
    /// scheme alike. `None` for a first cut, which has no composition in
    /// hand, so every member it lacks a line of is a drop.
    in_hand: Option<(&'a str, &'a CommitId)>,
    opened: &'a knives::jj::Repo,
    /// The newest recorded write that this clone holds only as an import it
    /// never kept visible, which every read of a fixed branch's plain cut
    /// takes for a commit this repository does not hold
    /// ([`knives::jj::Repo::concealing`]): a refusal names how to keep it
    /// as `cut --corrects` names it ([`HeldRecords::imported`]). `None` for
    /// every other cut and for a record.
    concealed: Option<&'a CommitId>,
    /// The fork's registry entry, whose remotes a refusal reads for the
    /// fetch of a commit this repository does not hold ([`Remotes`]).
    entry: &'a knives::config::RepoEntry,
    /// The cut's lock, which such a refusal lets go of before it reads them.
    lock: &'a ForkHold,
    /// The ledger the baseline was read from, whose recorded writes a
    /// refusal's remedy reads ([`Self::published_past`]).
    ledger: &'a [knives::ledger::Entry],
    path: &'a std::path::Path,
    /// The subject's member parents, carriers left out: a candidate's are
    /// all its parents, whose histories make up its own ([`subject_history`]).
    parents: &'a [knives::ids::CommitId],
    /// Every member of the release being checked, by the rule of the members
    /// of the release in hand
    /// ([`knives::release_model::read_release_in_hand`]), read at
    /// [`Self::base`]: the member parents of the composition in hand and
    /// each member that its record keeps through its carrier, or, for a
    /// release that no event records yet (the published commit, or the
    /// `--at` REV of a fixed branch), each member that its carriers list and
    /// that is not still removed; for a release of plain commits that the
    /// cut records, its carrier's. A release cut outside knives that `cut
    /// NAME --at` records keeps no member through a carrier: its members are
    /// its parents. The drop rule reads these as the members of the release
    /// being checked ([`release::CompositionDelta::members`]).
    members: &'a [knives::ids::CommitId],
    base: &'a knives::ids::CommitId,
    trunk: &'a knives::ids::CommitId,
    tips: &'a knives::detect::BookmarkTips,
    /// The fixes by hand that the series holds: each `adopt` of any of its
    /// releases, at each file where its hold has not ended, each held
    /// against its reference, and each adopt this repository does not hold
    /// ([`release::adopted_fixes`]).
    fixes: release::SeriesFixes,
}

impl CompositionGate<'_> {
    /// The baseline of the gate of `record` ([`Self::record`]), read from
    /// `ledger` in `entry`'s series: the name a record records is aside, as
    /// no write of it is its own baseline. With it, the fixes by hand that
    /// the series holds ([`release::adopted_fixes`]), held against the
    /// series' writes ([`knives::release_model::series_writes`]), read in
    /// `opened` with `tips`.
    fn read_baseline<'a>(
        (opened, entry): (&knives::jj::Repo, &knives::config::RepoEntry),
        (ledger, tips): (&'a [knives::ledger::Entry], &knives::detect::BookmarkTips),
        record: Option<(&str, &CommitId)>,
    ) -> anyhow::Result<(CompositionBaseline<'a>, release::SeriesFixes)> {
        let except = record.map(|(name, _)| name);
        let baseline = CompositionBaseline::read(ledger, entry, except);
        let writes = knives::release_model::series_writes(ledger, &entry.release_scheme(), except);
        let fixes = release::adopted_fixes(opened, entry, (ledger, tips), &writes)?;
        Ok((baseline, fixes))
    }

    /// The release whose decision records may decide a file of a fix by
    /// hand that a cut recording a commit leaves undecided
    /// ([`release::apply_decision_records`]): the name `cut NAME --at`
    /// records ([`Self::record`]), or the fixed release branch, whose cut
    /// records its publish remote's commit or `--at`'s. `None` on a dated
    /// line or a series otherwise: a cut knives writes there holds a
    /// candidate, which is no commit yet.
    fn decided_release(&self) -> Option<String> {
        if let Some((name, _)) = self.record {
            return Some(name.to_owned());
        }
        match self.entry.release_scheme() {
            ReleaseScheme::Fixed(branch) => Some(branch.as_str().to_owned()),
            ReleaseScheme::Dated | ReleaseScheme::Series(_) => None,
        }
    }

    /// The records of the baseline in the order the gate's messages name
    /// them, with the record the gate holds, or `None` when the ledger
    /// records neither. A cut names its previous cut first, the composition
    /// it duplicates; a record names the newest write first, the release it
    /// follows. The other record names each member that only it holds.
    fn held(&self) -> Option<HeldRecords<'_>> {
        let cut = self
            .baseline
            .previous_cut
            .as_ref()
            .map(HeldRecord::PreviousCut);
        let write = self
            .baseline
            .newest_write
            .as_ref()
            .map(HeldRecord::NewestWrite);
        let order = if self.record.is_some() {
            [write, cut]
        } else {
            [cut, write]
        };
        let mut records = order.into_iter().flatten();
        let first = records.next()?;
        Some(HeldRecords {
            first,
            other: records.next(),
            record: self.record,
            past: None,
            committed: None,
            imported: false,
        })
    }

    /// The publish remote's commit of `write`'s release, the newest write,
    /// where a move of the release to that write would leave it behind
    /// ([`moves_behind_published`]), for a refusal's remedy; `None` where
    /// the move leaves nothing behind or the remote has no commit of it.
    fn published_past(&self, write: &RecordedCut) -> anyhow::Result<Option<PublishedPast<'_>>> {
        let remote = self.entry.publish_remote();
        let Some(commit) = self.tips.get(&BookmarkRef::Remote {
            branch: BranchName::new(write.name.as_str()),
            remote: RemoteName::new(remote),
        }) else {
            return Ok(None);
        };
        if !moves_behind_published(
            self.opened,
            (self.ledger, &write.name),
            (commit, &write.commit),
        )? {
            return Ok(None);
        }
        Ok(Some(PublishedPast {
            remote,
            commit,
            held: self.opened.resolve_commit(write.commit.as_str()).is_ok(),
        }))
    }
}

/// A record of a composition gate's [`CompositionBaseline`], as its messages
/// name it.
#[derive(Clone, Copy)]
enum HeldRecord<'a> {
    /// The newest cut event of the series.
    PreviousCut(&'a RecordedCut),
    /// The newest recorded write of the newest release the ledger records in
    /// the series: its cut, its newest edit or an `adopt`.
    NewestWrite(&'a RecordedCut),
}

/// The words for each kind of record, which every message of the gate and
/// the cut event use.
impl<'a> HeldRecord<'a> {
    const fn recorded(self) -> &'a RecordedCut {
        match self {
            Self::PreviousCut(recorded) | Self::NewestWrite(recorded) => recorded,
        }
    }

    /// What the record is called, `name` its release's name as the caller
    /// renders it: `previous cut NAME`, or `NAME's newest recorded write (an
    /// edit)`.
    fn title(self, name: &str) -> String {
        match self {
            Self::PreviousCut(_) => format!("previous cut {name}"),
            Self::NewestWrite(write) => {
                let kind = match write.kind {
                    RecordedWriteKind::Cut => "a cut",
                    RecordedWriteKind::Edit => "an edit",
                };
                format!("{name}'s newest recorded write ({kind})")
            }
        }
    }

    /// The record and how many members it holds, as the cut event restates
    /// it, the name raw: `previous cut NAME recorded N member(s)`, or `NAME's
    /// newest recorded write (an edit) holds N member(s)`.
    fn restated(self) -> String {
        let recorded = self.recorded();
        let verb = match self {
            Self::PreviousCut(_) => "recorded",
            Self::NewestWrite(_) => "holds",
        };
        format!(
            "{} {verb} {} member(s)",
            self.title(&recorded.name),
            recorded.members.len()
        )
    }

    /// The record and its commit, each given by `render`: `NAME's newest
    /// recorded write (a cut) 0123456789ab`. The name and the commit are a
    /// ledger entry's subject and first evidence string, so a message escapes
    /// them ([`inline_human_text`]) and the cut event keeps them raw.
    fn with_commit(self, render: fn(&str) -> String) -> String {
        let recorded = self.recorded();
        format!(
            "{} {}",
            self.title(&render(&recorded.name)),
            render(recorded.commit.short())
        )
    }
}

/// A member's reporting source. The first record wins when both list it;
/// a member listed by neither remains an earlier-write obligation.
#[derive(Clone, Copy)]
enum MemberSource<'a> {
    First(HeldRecord<'a>),
    Other(HeldRecord<'a>),
    EarlierWrite,
}

impl<'a> MemberSource<'a> {
    const fn record(self) -> Option<HeldRecord<'a>> {
        match self {
            Self::First(record) | Self::Other(record) => Some(record),
            Self::EarlierWrite => None,
        }
    }
}

/// Member names in reporting order, without assigning earlier obligations
/// to either held record.
struct MemberPartition<'a, 'm> {
    first: Vec<&'m str>,
    other: Option<(HeldRecord<'a>, Vec<&'m str>)>,
    earlier: Vec<&'m str>,
}

/// The records a composition gate holds the cut subject against, in the
/// order its messages name them ([`CompositionGate::held`]), the record
/// the gate holds, and the commit the cut records.
#[derive(Clone, Copy)]
struct HeldRecords<'a> {
    first: HeldRecord<'a>,
    other: Option<HeldRecord<'a>>,
    /// The release cut outside knives that the gate holds
    /// ([`CompositionGate::record`]): `None` for a cut.
    record: Option<(&'a str, &'a CommitId)>,
    /// The publish remote's commit of the newest write's release where a
    /// move of the release to that write would leave it behind, read only
    /// for a refusal's remedy ([`CompositionGate::published_past`]).
    past: Option<PublishedPast<'a>>,
    /// The commit the cut records, where the subject is one
    /// ([`release::CutSubject::Committed`]): on a fixed release branch, the
    /// publish remote's commit for a plain cut and REV for `--at REV`, never
    /// the composition in hand ([`CompositionGate::in_hand`]), which is the
    /// local release where it differs. `None` for a candidate, which is no
    /// commit yet. Set by [`recorded_composition_check`]: a cut's refusal
    /// names it ([`Self::this_cut`]), and the remedy past the published
    /// commit records it ([`PublishedPast::remedy`]).
    committed: Option<&'a CommitId>,
    /// Whether this clone holds the newest write only as an import that it
    /// never kept visible ([`CompositionGate::concealed`]), which the cut
    /// reads as a write this repository does not hold. `knives sync` changes
    /// nothing there, so a refusal names neither it nor the `adopt` that
    /// follows a fetch that brings nothing: it names how to keep the write
    /// as `cut --corrects` names it ([`imported_remedy`]). Set by
    /// [`recorded_composition_check`], read only for a refusal's remedy.
    imported: bool,
}

impl<'a> HeldRecords<'a> {
    /// The source that actually lists `commit`, with first-record precedence.
    fn source(self, commit: &CommitId) -> MemberSource<'a> {
        if self.first.recorded().members.contains(commit) {
            MemberSource::First(self.first)
        } else if let Some(other) = self
            .other
            .filter(|other| other.recorded().members.contains(commit))
        {
            MemberSource::Other(other)
        } else {
            MemberSource::EarlierWrite
        }
    }

    /// The names listed by each held record, then the earlier-write obligations.
    fn split<'m>(self, members: &'m [release::RecordedMember]) -> MemberPartition<'a, 'm> {
        let (mut first, mut other, mut earlier) = (Vec::new(), Vec::new(), Vec::new());
        for member in members {
            let names = match self.source(&member.commit) {
                MemberSource::First(_) => &mut first,
                MemberSource::Other(_) => &mut other,
                MemberSource::EarlierWrite => &mut earlier,
            };
            names.push(member.name.as_str());
        }
        MemberPartition {
            first,
            other: self.other.map(|record| (record, other)),
            earlier,
        }
    }

    /// The newest write among the records, when the ledger records one.
    fn newest_write(self) -> Option<HeldRecord<'a>> {
        std::iter::once(self.first)
            .chain(self.other)
            .find(|held| matches!(held, HeldRecord::NewestWrite(_)))
    }

    /// What follows `N member(s)` where a message names members of `source`
    /// that the subject lacks, `name` the release's name escaped: `the
    /// previous cut NAME recorded`; for a cut, `which NAME's newest recorded
    /// write (an edit) holds`; for a record, which follows that release, `of
    /// NAME, the newest release that the ledger records in the series`.
    fn holds(self, source: HeldRecord<'_>, name: &str) -> String {
        match (source, self.record) {
            (HeldRecord::PreviousCut(_), _) => format!("the {} recorded", source.title(name)),
            (HeldRecord::NewestWrite(_), Some(_)) => {
                format!("of {name}, the newest release that the ledger records in the series")
            }
            (HeldRecord::NewestWrite(_), None) => format!("which {} holds", source.title(name)),
        }
    }

    /// What an `--allow-drop` line says goes ahead: `cutting`, or `recording
    /// NAME at COMMIT`, escaped. The name is the caller's, kept to the
    /// series' grammar, whose label takes any character but `/`.
    fn doing(self) -> String {
        self.record.map_or_else(
            || "cutting".to_owned(),
            |(name, at)| format!("recording {} at {}", inline_human_text(name), at.short()),
        )
    }

    /// A refusal up to the subject's verb, escaped: `REPO: refusing to cut:
    /// this cut`, `REPO: refusing to cut: this cut of COMMIT` where the cut
    /// records COMMIT ([`Self::this_cut`]), or `REPO: refusing to record NAME
    /// at COMMIT: it`.
    fn refusing(self, repo: &RepoName) -> String {
        self.record.map_or_else(
            || format!("{repo}: refusing to cut: {}", self.this_cut()),
            |(name, at)| {
                format!(
                    "{repo}: refusing to record {} at {}: it",
                    inline_human_text(name),
                    at.short()
                )
            },
        )
    }

    /// What a cut's refusal calls its subject: `this cut`, or `this cut of
    /// COMMIT` where the cut records COMMIT ([`Self::committed`]), so every
    /// refusal of a cut that records a commit names it.
    fn this_cut(self) -> String {
        self.committed.map_or_else(
            || "this cut".to_owned(),
            |commit| format!("this cut of {}", commit.short()),
        )
    }

    /// What the gate holds: `this cut`, or `this record`.
    const fn subject(self) -> &'static str {
        if self.record.is_some() {
            "this record"
        } else {
            "this cut"
        }
    }
}

/// The publish remote's commit of the newest write's release, where a move
/// of the release to that write would leave it behind
/// ([`moves_behind_published`]): a refusal then never names that move.
#[derive(Clone, Copy)]
struct PublishedPast<'a> {
    /// The publish remote, a registry value.
    remote: &'a str,
    /// Its commit of the release.
    commit: &'a CommitId,
    /// Whether this repository holds the write: where it does not, nothing
    /// here can read whether the write holds the commit.
    held: bool,
}

impl PublishedPast<'_> {
    /// What a refusal names in place of the move of the release to `write`,
    /// its newest recorded write, where `subject` (what the gate holds)
    /// lacks what that write holds, after `unread`, each fetch a fix asks
    /// for ([`unread_fetch`]). Where this repository holds the write: record
    /// `recorded`, the commit the cut records ([`HeldRecords::committed`]),
    /// or the published commit for a candidate, as it is, each drop named
    /// with `--allow-drop`; then, where that is the published commit, carry
    /// what it lacks past it ([`fix_forward`]), so every step is recorded and
    /// nothing the remote holds is rewritten or left behind. After the record
    /// of an older REV no merge is made onto it: the later releases are
    /// recorded in order. Where it does not: the fetch by `knives sync` and
    /// the cut again, which reads the write then. The release and the write
    /// are a ledger entry's subject and first evidence string: shown escaped.
    fn remedy(
        self,
        (write, subject): (&RecordedCut, &str),
        (recorded, unread): (Option<&CommitId>, &str),
    ) -> String {
        let (name, at) = (
            inline_human_text(&write.name),
            inline_human_text(write.commit.short()),
        );
        let (remote, published) = (self.remote, self.commit.short());
        if self.held {
            let recorded = recorded.unwrap_or(self.commit);
            let record = format!(
                "{name}@{remote} ({published}) holds commits that {at}, its newest recorded \
                 write, lacks, and knives never moves {name} behind its publish remote: re-run \
                 with --allow-drop naming each drop below, which records {} as it is and names \
                 each drop",
                recorded.short()
            );
            if recorded != self.commit {
                return record;
            }
            return format!(
                "{record}; then, {}",
                fix_forward(
                    &write.name,
                    self.commit,
                    (&format!("what {subject} lacks"), unread)
                )
            );
        }
        let fetch = if unread.is_empty() {
            "run `knives sync`, then "
        } else {
            unread
        };
        format!(
            "{fetch}cut again: this repository does not hold {at}, {name}'s newest recorded \
             write, so it cannot tell whether that write holds {name}@{remote} ({published}), and \
             knives never moves {name} behind its publish remote"
        )
    }
}

/// Hold the cut subject against the gate's [`CompositionBaseline`]: each
/// member the previous cut's event or the newest write records.
///
/// `Err` is the refusal, already reported. `Ok` carries what the check
/// found, for the cut event to restate. On every scheme, a member the
/// subject merges whose lines it lacks is lost, not dropped, unless it is a
/// drop ([`sort_out_losses`]), where the gate has a composition in hand
/// ([`CompositionGate::in_hand`]). `merged` are the parents of a fixed
/// branch's published commit whose lines the audit read lost
/// ([`checked_committed_cut`]), whether or not `--allow-loss` gives the
/// reason. They join the check's lost members first, so this check owns their
/// refusal and buffered success reporting alongside the recorded members'
/// losses. On success, the caller restores that prefix to [`CheckedCut::lost`]
/// for the event. The caller passes none where the gate holds no record. The
/// subject goes ahead without the drops it finds only where `allow_drop`
/// names each of them, and without such lines only where `--allow-loss` gives
/// the reason ([`AllowDrop::names_every`]).
fn recorded_composition_check(
    repo: &RepoName,
    subject: &mut release::CutSubject<'_>,
    (gate, allow_drop): (&CompositionGate<'_>, &AllowDrop),
    merged: Vec<release::LostMember>,
) -> anyhow::Result<Result<release::CompositionCheck, Exit>> {
    let Some(held) = gate.held() else {
        return Ok(Ok(release::CompositionCheck::default()));
    };
    // A record's subject is the commit the cut records, which its refusal
    // names; a candidate is no commit yet: its history is its own parents',
    // and a release that lost one of its lines is found in the composition
    // in hand's.
    let committed = match &*subject {
        release::CutSubject::Committed(commit) | release::CutSubject::Adopted(commit) => {
            Some(*commit)
        }
        release::CutSubject::Candidate(_) => None,
    };
    let held = HeldRecords { committed, ..held };
    let mut check = release::uncarried_recorded_members(
        gate.opened,
        gate.path,
        subject,
        &release::CompositionDelta {
            baseline: &gate.baseline,
            pins: &gate.pins,
            parents: gate.parents,
            members: gate.members,
            base: gate.base,
            trunk: gate.trunk,
            tips: gate.tips,
            fixes: &gate.fixes,
        },
    )?;
    // A cut that records a commit reads its release's decision records for
    // each file it leaves undecided, and only those: no flag lets a cut go
    // ahead over an undecided fix, and only a record bound to that file's
    // exact bytes at that commit decides it ([`release::apply_decision_records`]).
    if let (release::CutSubject::Committed(commit), Some(release)) =
        (&*subject, gate.decided_release())
    {
        let cut = release::DecidableCut {
            release,
            commit: (*commit).clone(),
        };
        release::apply_decision_records(gate.opened, gate.ledger, cut, &mut check)?;
    }
    for line in check.stand_ins.iter().chain(&check.decided) {
        println!("{line}");
    }
    for line in check.supersessions.lines() {
        println!("{line}");
    }
    if let Some((name, in_hand)) = gate.in_hand {
        sort_out_losses(
            gate,
            &mut check,
            (name, committed.unwrap_or(in_hand), committed),
        )?;
    }
    // The audit's lost parents come first, so its one refusal names every
    // lost line; a member there whose lines the gate also found lost, a
    // fix's lines charged to it among them, is named once.
    let gate_lost = std::mem::replace(&mut check.lost, merged);
    for lost in gate_lost {
        check.add_lost(lost);
    }
    let allowed = check.refuses() && allow_drop.names_every(held, &check);
    let loss_given = allow_drop.loss().is_some() && loss_blocker(&check).is_some();
    let on_drop = match (allowed, &*subject, loss_given) {
        (true, _, _) => DropDisposition::Allowed,
        (false, release::CutSubject::Candidate(_), false) => {
            DropDisposition::RefuseDiscardingCandidate
        }
        (false, release::CutSubject::Candidate(_), true) => {
            DropDisposition::RefuseDiscardingCandidateWithLoss
        }
        (false, release::CutSubject::Committed(_) | release::CutSubject::Adopted(_), false) => {
            DropDisposition::RefuseRecordingNothing
        }
        (false, release::CutSubject::Committed(_) | release::CutSubject::Adopted(_), true) => {
            DropDisposition::RefuseRecordingNothingWithLoss
        }
    };
    // The fork's remotes are read only where the refusal names the fetch of
    // a commit this repository does not hold, and then once, after the cut
    // lets its lock go ([`Remotes`]).
    let remotes = Remotes::of(gate.entry, gate.lock);
    // Drops that `--allow-drop` names, and losses `--allow-loss` gives the
    // reason for, are stated once every gate has asked and each value has
    // named a drop ([`AllowDrop::settle`]).
    if allowed {
        allow_drop.state(uncarried_cut_lines(repo, held, &check, (on_drop, &remotes)));
        return Ok(Ok(check));
    }
    // A refusal's remedy reads where the publish remote's commit of the
    // newest write's release stands against that write, and whether this
    // clone holds that write only as an import.
    let past = held
        .newest_write()
        .filter(|_| check.refuses())
        .map(|write| gate.published_past(write.recorded()))
        .transpose()?
        .flatten();
    let imported = held.newest_write().is_some_and(|write| {
        gate.concealed
            .is_some_and(|concealed| *concealed == write.recorded().commit)
    });
    let held = HeldRecords {
        past,
        imported,
        ..held
    };
    if let Some(exit) = report_uncarried_cut(repo, held, &check, (on_drop, &remotes)) {
        // A refusal that `--allow-loss` alone would lift waits for the
        // findings report, where the pass prints one: it goes on, writing
        // nothing, to where the cut event is built ([`reported_findings`]).
        let waivable = !check.lost.is_empty() && allow_drop.names_every_but_loss(held, &check);
        if waivable && allow_drop.defer_refusal(exit) {
            return Ok(Ok(check));
        }
        return Ok(Err(exit));
    }
    Ok(Ok(check))
}

/// Move out of `check`'s drops each member that the subject merges, as a
/// parent or through a carrier or another member, and whose lines the check
/// read: it is lost, not dropped ([`release::CompositionCheck::lost`]), each
/// line with the release that lost it ([`LossPass::lost_member`]). `name` is
/// the fixed release branch, or the release in hand of a dated line or a
/// series, and `merged_by`, a commit of it, is only where a release that
/// lost a line is looked for: the published commit a record records, or the
/// composition in hand for a candidate
/// ([`CompositionGate::in_hand`]). `subject` is that published commit, or
/// `None` for a candidate, which is no commit yet. The subject merges a
/// member that its own history holds: the published commit's, or a
/// candidate's own parents', never a carrier of the composition in hand that
/// the candidate leaves out ([`subject_history`]). A drop for the release
/// being checked stays a drop, though a carrier's history holds it
/// ([`release::CompositionCheck::removed`]), and so do a member the subject's
/// history does not hold, one this repository cannot resolve and one that
/// the trunk holds: no line of it was read.
fn sort_out_losses(
    gate: &CompositionGate<'_>,
    check: &mut release::CompositionCheck,
    (name, merged_by, subject): (&str, &CommitId, Option<&CommitId>),
) -> anyhow::Result<()> {
    let history = subject_history(gate, subject);
    let mut pass = LossPass::new(gate, (name, merged_by, subject));
    for member in std::mem::take(&mut check.dropped) {
        if check.removed.contains(&member.commit) {
            check.dropped.push(member);
            continue;
        }
        let read = check.members.iter().find(|lines| {
            lines.commit == member.commit && lines.lost.iter().any(|lost| !lost.carried_forward)
        });
        let Some(lines) = read else {
            check.dropped.push(member);
            continue;
        };
        if !history_holds(gate.opened, &member.commit, history)? {
            check.dropped.push(member);
            continue;
        }
        let reference = check
            .references
            .iter()
            .find(|(commit, _)| *commit == member.commit)
            .map(|(_, reference)| reference);
        let supersession = check.supersessions.used_for(&member.commit);
        let lost = pass.lost_member((member, lines), (reference, supersession))?;
        check.add_lost(lost);
    }
    Ok(())
}

/// The commits whose histories make up the cut subject's: `subject`, the
/// published commit a record records; or, for a candidate, which is no
/// commit yet, its own parents ([`CompositionGate::parents`]), which leave
/// out the carriers of the composition in hand.
fn subject_history<'a>(
    gate: &CompositionGate<'a>,
    subject: Option<&'a CommitId>,
) -> &'a [CommitId] {
    subject.map_or(gate.parents, std::slice::from_ref)
}

/// Whether the history of one of `history`, the commits whose histories
/// make up a cut subject's ([`subject_history`]), holds `member`, a commit
/// this repository holds.
fn history_holds(
    opened: &knives::jj::Repo,
    member: &CommitId,
    history: &[CommitId],
) -> anyhow::Result<bool> {
    for tip in history {
        if opened.is_ancestor(member, tip)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// One pass of [`sort_out_losses`] or [`lost_parents`] over the members
/// whose lines `merged_by`, a commit of the release `name` (a fixed release
/// branch, or a dated or series release in hand),
/// lost ([`Self::lost_member`]), with what every member's reading shares,
/// each read once in the pass: the branch's `record: published` notes, and
/// the merges in the history of `merged_by` past the trunk and each write a
/// member is read after ([`Self::losing_releases`]).
struct LossPass<'a> {
    gate: &'a CompositionGate<'a>,
    name: &'a str,
    merged_by: &'a CommitId,
    /// What a line that no published release lost is lost in: the subject
    /// itself, the published commit a record records, or `None` for a
    /// candidate.
    subject: Option<&'a CommitId>,
    /// The `record: published` notes of `name`, read where a merge is first
    /// asked whether it is published.
    notes: std::cell::OnceCell<release::PublishedNotes<'a>>,
    /// For each write a member was read after, or `None`: that write where
    /// this repository holds it, and the merges past the trunk and it, oldest
    /// first.
    merges: std::collections::BTreeMap<Option<CommitId>, (Option<CommitId>, Vec<CommitId>)>,
}

impl<'a> LossPass<'a> {
    const fn new(
        gate: &'a CompositionGate<'a>,
        (name, merged_by, subject): (&'a str, &'a CommitId, Option<&'a CommitId>),
    ) -> Self {
        Self {
            gate,
            name,
            merged_by,
            subject,
            notes: std::cell::OnceCell::new(),
            merges: std::collections::BTreeMap::new(),
        }
    }

    /// `member`, whose reading against the subject is `lines`, as a member
    /// whose lines the subject lost ([`release::LostMember`]): each line
    /// that the reading did not carry forward, with the release that lost
    /// it, read after `reference`, the reference its reader selected
    /// ([`release::member_reference`]), which after same-name supersession
    /// is the effective one, never an absent superseded write
    /// ([`Self::losing_releases`]), else [`Self::subject`]. `supersession`
    /// says whether that comparison used qualified supersession.
    fn lost_member(
        &mut self,
        (member, lines): (release::RecordedMember, &MemberLines),
        (reference, supersession): (Option<&release::ListingReference>, bool),
    ) -> anyhow::Result<release::LostMember> {
        let after = reference.map(|reference| &reference.write.commit);
        let open: Vec<&Lost> = lines
            .lost
            .iter()
            .filter(|lost| !lost.carried_forward)
            .collect();
        let releases = self.losing_releases(after, (lines, &open))?;
        Ok(release::LostMember {
            reference: reference.cloned(),
            supersession,
            member,
            lines: open
                .into_iter()
                .zip(releases)
                .map(|(lost, found)| release::LostLine {
                    lost: lost.clone(),
                    release: found.or_else(|| self.subject.cloned()),
                    fix: None,
                })
                .collect(),
            word_step_skipped: lines.word_step_skipped.clone(),
        })
    }

    /// The release that lost each line of `open`, the lines of `lines`, one
    /// member's reading against the subject, that the reading did not carry
    /// forward, in its order: the oldest published release in the history
    /// of `merged_by`, the subject's commit or the composition in hand,
    /// after `after`, the newest recorded write that lists the member, whose
    /// tree lacks the line; `None` where none does, as the subject itself
    /// lost it.
    ///
    /// Such a release is a merge in that history and not in the trunk's or
    /// `after`'s, other than `merged_by`, that descends from `after` and
    /// holds the member, read oldest first. It is published only where a tag
    /// names its commit or a `record: published` note of `name`, the fixed
    /// release branch or the release in hand, names it
    /// ([`release::PublishedNotes::tag_or_note_publishes`]): a write the
    /// ledger records that nothing publishes is none. Its tree lacks a line
    /// where the member's reading against it, from the same base and at the
    /// paths of those lines, lacks the line of the same kind at the same path
    /// and line. Where this repository does not hold `after`, the releases
    /// are read past the trunk alone.
    fn losing_releases(
        &mut self,
        after: Option<&CommitId>,
        (lines, open): (&MemberLines, &[&Lost]),
    ) -> anyhow::Result<Vec<Option<CommitId>>> {
        let (gate, name, merged_by) = (self.gate, self.name, self.merged_by);
        let opened = gate.opened;
        let mut releases: Vec<Option<CommitId>> = vec![None; open.len()];
        let paths: Vec<String> = open
            .iter()
            .map(|lost| lost.path.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let publishes = |candidate: &CommitId| {
            self.notes
                .get_or_init(|| release::PublishedNotes::read(gate.ledger, name))
                .tag_or_note_publishes(opened, candidate)
        };
        let (after, merges) = &*match self.merges.entry(after.cloned()) {
            std::collections::btree_map::Entry::Occupied(found) => found.into_mut(),
            std::collections::btree_map::Entry::Vacant(slot) => {
                let held = after.filter(|after| opened.resolve_commit(after.as_str()).is_ok());
                let bases: Vec<CommitId> =
                    std::iter::once(gate.trunk).chain(held).cloned().collect();
                let mut merges: Vec<CommitId> = opened
                    .merge_commits_between(&bases, merged_by)?
                    .into_iter()
                    .map(|(merge, _)| merge)
                    .collect();
                merges.reverse();
                slot.insert((held.cloned(), merges))
            }
        };
        for candidate in merges {
            if releases.iter().all(Option::is_some) {
                break;
            }
            if candidate == merged_by
                || !opened.is_ancestor(&lines.commit, candidate)?
                || !publishes(candidate)?
            {
                continue;
            }
            if let Some(after) = after.as_ref()
                && !opened.is_ancestor(after, candidate)?
            {
                continue;
            }
            let reading = opened.member_lines_at(
                &lines.label,
                (&lines.fork_point, &lines.commit),
                (candidate, &paths),
            )?;
            for (lost, found) in open.iter().zip(releases.iter_mut()) {
                if found.is_none()
                    && reading.lost.iter().any(|at| {
                        at.kind == lost.kind && at.path == lost.path && at.line == lost.line
                    })
                {
                    *found = Some(candidate.clone());
                }
            }
        }
        Ok(releases)
    }
}

/// What a cut does about recorded members it lacks and a given loss reason.
#[derive(Clone, Copy)]
enum DropDisposition {
    /// `--allow-drop` names each drop, and `--allow-loss` gives the reason
    /// for each lost line: state them and carry on.
    Allowed,
    /// Refuse; the candidate commit was never published, so it is simply gone.
    RefuseDiscardingCandidate,
    /// Refuse; the composition is already on origin, so nothing changes there.
    RefuseRecordingNothing,
    /// Refuse a candidate for an unwaivable blocker after a loss reason was given.
    RefuseDiscardingCandidateWithLoss,
    /// Refuse a record for an unwaivable blocker after a loss reason was given.
    RefuseRecordingNothingWithLoss,
}

impl DropDisposition {
    const fn loss_given(self) -> bool {
        matches!(
            self,
            Self::RefuseDiscardingCandidateWithLoss | Self::RefuseRecordingNothingWithLoss
        )
    }
}

/// The unwaivable reason that still refuses a cut after a loss was explained.
const fn loss_blocker(check: &release::CompositionCheck) -> Option<&'static str> {
    match (
        check.undecided_fixes.is_empty(),
        check.unread.is_empty(),
        check.unproven.is_empty(),
    ) {
        (false, _, _) => Some("the undecided fix"),
        (true, false, false) => Some("unread and unproven member evidence"),
        (true, false, true) => Some("unread member evidence"),
        (true, true, false) => Some("an unproven member drop"),
        (true, true, true) => None,
    }
}

/// Say what the recorded-composition check found; refuse when members are
/// gone, when this repository does not hold the newest write, or when the
/// subject lacks a fix by hand that the series holds, an `adopt` of any of
/// its releases, at a file where its hold has not ended
/// ([`release::CompositionCheck::refuses`]).
///
/// Inconclusive members are reported without refusing, for the same reason the
/// audit's are: a member whose own path holds an unresolved conflict cannot be
/// read there. A member the cut subject does not carry refuses the cut,
/// the recorded writes' ledger events are the only surviving record of the
/// composition — every edit moves the bookmark and abandons the commit it
/// replaced. A refused candidate was never published and a refused
/// record leaves origin as it was, so nothing is abandoned and nothing needs
/// cleanup.
fn report_uncarried_cut(
    repo: &RepoName,
    held: HeldRecords<'_>,
    check: &release::CompositionCheck,
    (on_drop, remotes): (DropDisposition, &Remotes<'_>),
) -> Option<Exit> {
    for line in uncarried_cut_lines(repo, held, check, (on_drop, remotes)) {
        println!("{line}");
    }
    (check.refuses() && !matches!(on_drop, DropDisposition::Allowed)).then_some(Exit::Incomplete)
}

/// The lines [`report_uncarried_cut`] prints, which name each member with
/// its source ([`HeldRecords::source`]), the newest write
/// that this repository does not hold, and each adopt whose fix the subject
/// lacks, with the files where it lacks it ([`fix_lines`]). A refusal's
/// remedy names the fetch of a commit that this repository does not hold
/// only where one of `remotes` has a branch or tag at it ([`fix_remedy`]).
/// Under each inconclusive member, and after a refusal or the `--allow-drop`
/// and `--allow-loss` lines for each member they name, the lines name what
/// the member lacks, each line of a member the subject merges with the
/// release that lost it ([`lacking_lines`]); last, whether or not the check
/// refuses, each line of a member that the subject holds only by its words
/// ([`release::labelled_words_lines`]).
///
/// The recorded release's name and its members are a ledger entry's subject
/// and evidence, which a peer's pulled ledger can carry any text in; a member
/// is rendered with the bookmark that holds it, a name read from the
/// repository. Each is escaped here; the cut event keeps them raw.
fn uncarried_cut_lines(
    repo: &RepoName,
    held: HeldRecords<'_>,
    check: &release::CompositionCheck,
    (on_drop, remotes): (DropDisposition, &Remotes<'_>),
) -> Vec<String> {
    let mut lines = Vec::new();
    for (member, twin) in &check.twins {
        lines.push(format!(
            "{repo}: {} is carried by {}, which has the same tree",
            inline_human_text(member),
            twin.short()
        ));
    }
    for member in &check.inconclusive {
        let holder = held.source(&member.commit).record();
        let title = holder.map(|holder| holder.title(&inline_human_text(&holder.recorded().name)));
        lines.push(format!(
            "  {}: recorded by {} {}; carry check inconclusive ({})",
            inline_human_text(&member.name),
            if holder.is_some() { "the" } else { "an" },
            title.as_deref().unwrap_or("earlier recorded write"),
            release::INCONCLUSIVE_WHY
        ));
        lines.extend(check.lost_lines_of(&member.commit));
    }
    // A fix whose file the cut leaves conflicted is unanswerable until the
    // conflict is resolved: the person resolves it in place and adopts.
    for fix in &check.inconclusive_fixes {
        lines.push(format!(
            "  {}{}: carry check inconclusive (the cut leaves those files conflicted; resolve them \
             in place, then run `knives release adopt`)",
            fix_title((&fix.name, &fix.commit), inline_human_text),
            fix_files(&fix.files, inline_human_text)
        ));
    }
    // An adopt this repository does not hold holds nothing here.
    for adopt in &check.absent_adopts {
        lines.push(format!(
            "{repo}: {} holds nothing here: this repository does not hold {}, so nothing here \
             can tell what it changed; fetch it with `knives sync` to hold {} against it",
            fix_title((&adopt.name, &adopt.commit), inline_human_text),
            inline_human_text(adopt.commit.short()),
            held.subject()
        ));
    }
    if check.refuses() {
        lines.extend(refusal_lines(repo, held, check, (on_drop, remotes)));
    }
    lines.extend(check.words_lines());
    lines
}

/// The lines of [`uncarried_cut_lines`] for a check that refuses: each
/// member the subject lacks with the record that names it
/// ([`dropped_lines`]), each member it merges whose lines it lacks
/// ([`merged_loss_lines`]), the newest write that this repository does not
/// hold, each adopt whose fix the subject lacks ([`fix_lines`]), and each
/// adopt whose fix it leaves undecided ([`undecided_lines`]); under
/// `--allow-drop` and `--allow-loss` each as a statement, else as a refusal
/// with its remedy. If an undecided fix, unread member or unproven drop still
/// refuses a cut after a loss reason was given, the loss is named without
/// asking for that reason again. After them, what each member lacks follows
/// ([`lacking_lines`]). An undecided fix is never stated: no flag lets the
/// subject go ahead over it. Only a decision record of the release, which
/// its owner records with evidence (`knives release decide`), bound to that
/// file's exact bytes at the commit a cut records, decides it, and the file
/// is then no longer undecided ([`release::apply_decision_records`]).
fn refusal_lines(
    repo: &RepoName,
    held: HeldRecords<'_>,
    check: &release::CompositionCheck,
    (on_drop, remotes): (DropDisposition, &Remotes<'_>),
) -> Vec<String> {
    let mut lines = Vec::new();
    let absent = held.newest_write().filter(|_| check.absent_write);
    let allowed = matches!(on_drop, DropDisposition::Allowed);
    let MemberPartition {
        first,
        other,
        earlier,
    } = held.split(&check.dropped);
    let mut sources = Vec::new();
    for (source, dropped) in std::iter::once((MemberSource::First(held.first), first))
        .chain(other.map(|(record, names)| (MemberSource::Other(record), names)))
        .chain(std::iter::once((MemberSource::EarlierWrite, earlier)))
    {
        if !dropped.is_empty() {
            lines.extend(dropped_lines(repo, (held, source), &dropped, allowed));
            sources.push(source);
        }
    }
    if !check.lost.is_empty() {
        if on_drop.loss_given() {
            let subject = if held.record.is_some() {
                held.subject().to_owned()
            } else {
                held.this_cut()
            };
            let blocker = loss_blocker(check).unwrap_or("the remaining blocker");
            lines.push(format!(
                "{repo}: --allow-loss gives the reason for {} merged member(s)' lost lines; \
                 {blocker} still refuses {subject}",
                check.lost.len()
            ));
        } else {
            lines.extend(merged_loss_lines(repo, held, &check.lost, allowed));
        }
    }
    if let Some(write) = absent {
        lines.push(if allowed {
            format!(
                "{repo}: --allow-drop: {} without holding it against {}, which this repository \
                 does not hold",
                held.doing(),
                write.with_commit(inline_human_text)
            )
        } else {
            format!(
                "{} cannot be held against {}: this repository does not hold that commit, so it \
                 cannot tell what that write carries",
                held.refusing(repo),
                write.with_commit(inline_human_text)
            )
        });
    }
    lines.extend(unread_lines(repo, held, &check.unread));
    lines.extend(unproven_lines(repo, held, &check.unproven));
    lines.extend(fix_lines(repo, held, &check.dropped_fixes, allowed));
    lines.extend(undecided_lines(
        repo,
        held,
        (&check.undecided_fixes, check.decidable.as_ref()),
    ));
    if !allowed {
        let drops = drop_names(held, check);
        lines.push(refusal_remedy(
            held,
            (
                &sources,
                absent,
                &check.dropped_fixes,
                unread_fetch_remedy((&check.unread, &check.unproven), remotes),
            ),
            (
                on_drop,
                remotes,
                (
                    !drops.is_empty(),
                    !check.lost.is_empty() && !on_drop.loss_given(),
                ),
            ),
        ));
        if !drops.is_empty() {
            lines.push(drop_flags_line(&drops));
        }
    }
    lines.extend(lacking_lines(check, held.subject()));
    lines
}

/// Each recorded write of `unread` once, in the order the check met them,
/// with the names of the members read against it
/// ([`release::CompositionCheck::unread`]).
fn unread_writes(unread: &[release::UnreadMember]) -> Vec<(&release::UnreadMember, Vec<&str>)> {
    let mut firsts: Vec<&release::UnreadMember> = Vec::new();
    for member in unread {
        if !firsts
            .iter()
            .any(|first| first.write.commit == member.write.commit)
        {
            firsts.push(member);
        }
    }
    firsts
        .into_iter()
        .map(|first| {
            let names = unread
                .iter()
                .filter(|member| member.write.commit == first.write.commit)
                .map(|member| member.member.name.as_str())
                .collect();
            (first, names)
        })
        .collect()
}

/// The lines of [`uncarried_cut_lines`] that name each recorded write that
/// this repository does not hold and that is the newest to list a member
/// the subject lacks a line of ([`release::CompositionCheck::unread`]),
/// once each, with those members. Nothing here can tell whether that write
/// already lacked the line, and no older write it holds stands in for it.
/// The write's release and commit are a ledger entry's subject and first
/// evidence string, and each member is rendered with the bookmark that
/// holds it: each is escaped here.
fn unread_lines(
    repo: &RepoName,
    held: HeldRecords<'_>,
    unread: &[release::UnreadMember],
) -> Vec<String> {
    unread_writes(unread)
        .into_iter()
        .map(|(first, names)| {
            let shown: Vec<String> = names.iter().map(|name| inline_human_text(name)).collect();
            format!(
                "{} lacks lines of {} member(s) that {} of {} lists, the newest recorded write \
                 that lists each: {}; {}",
                held.refusing(repo),
                shown.len(),
                inline_human_text(&release::described_write(&first.write)),
                inline_human_text(&first.release),
                shown.join(", "),
                release::UNREAD_REFERENCE
            )
        })
        .collect()
}

/// The lines of [`uncarried_cut_lines`] that name each member whose drop
/// nothing here proves ([`release::CompositionCheck::unproven`]): no member
/// of the release being checked is it, stands for it or holds it, and
/// whether the first write after the newest that lists it that no member
/// parent this repository holds shows kept it left it out needs the history
/// of a member parent of that write that this repository does not hold. The
/// line names that write as the one whose member parent is to be fetched,
/// never as one that left the member out, which is not known before the
/// fetch; `--allow-drop` does not state it. The write's release and commit
/// and that parent are a ledger entry's subject and evidence, and each
/// member is rendered with the bookmark that holds it: each is escaped here.
fn unproven_lines(
    repo: &RepoName,
    held: HeldRecords<'_>,
    unproven: &[release::UnprovenDrop],
) -> Vec<String> {
    unproven
        .iter()
        .map(|drop| {
            format!(
                "{} lacks lines of {}, and whether {} of {}, a later write, left it out needs \
                 the history of {}, a member parent of that write, which this repository does \
                 not hold: nothing proves the drop, and --allow-drop does not state it",
                held.refusing(repo),
                inline_human_text(&drop.member.name),
                inline_human_text(&release::described_write(&drop.write)),
                inline_human_text(&drop.release),
                inline_human_text(drop.parent.short())
            )
        })
        .collect()
}

/// What a refusal asks for about the commits that this repository does not
/// hold and must read: the fetch of each write that `unread` names
/// ([`unread_lines`]), then of each later write's member parent that
/// `unproven` names ([`unproven_lines`]), once and each on its own, from
/// the remote and the branch or tag that has it now where one of `remotes`
/// has one at it (`fetch REMOTE's REF, which holds COMMIT`), else by its
/// commit with knives' own fetch, which also brings the writes the publish
/// remote keeps and their ancestors (``fetch COMMIT with `knives sync` ``),
/// then the cut again. `None` where there is no such commit.
fn unread_fetch_remedy(
    (unread, unproven): (&[release::UnreadMember], &[release::UnprovenDrop]),
    remotes: &Remotes<'_>,
) -> Option<String> {
    let mut commits: Vec<&CommitId> = unread_writes(unread)
        .into_iter()
        .map(|(first, _)| &first.write.commit)
        .collect();
    for drop in unproven {
        if !commits.contains(&&drop.parent) {
            commits.push(&drop.parent);
        }
    }
    if commits.is_empty() {
        return None;
    }
    let fetches: Vec<String> = commits
        .into_iter()
        .map(|commit| {
            remotes.at(commit).map_or_else(
                || {
                    format!(
                        "fetch {} with `knives sync`",
                        inline_human_text(commit.short())
                    )
                },
                |(remote, reference)| format!("fetch {}", fetch_at(remote, reference, commit)),
            )
        })
        .collect();
    Some(format!("{}, then cut again", fetches.join(", and ")))
}

/// What the members that a refusal, `--allow-drop` or `--allow-loss` names
/// lack, after the whole block, so that each line of the block stays as it
/// reads: under the line `lines each member lacks:`, each such member that
/// the check read, a member it drops, then a member read against a write
/// that this repository does not hold ([`release::CompositionCheck::unread`]),
/// then a member whose drop nothing here proves
/// ([`release::CompositionCheck::unproven`]), then a member it merges whose
/// lines it lost, by its name, with the lines that name what it lacks
/// ([`release::lost_lines`]), each lost one with the release that lost it,
/// `subject` where that is the subject itself ([`lost_release_lines`]).
/// None where the check read no line that such a member lacks.
fn lacking_lines(check: &release::CompositionCheck, subject: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let unread = check.unread.iter().map(|unread| &unread.member);
    let unproven = check.unproven.iter().map(|drop| &drop.member);
    for member in check.dropped.iter().chain(unread).chain(unproven) {
        let lost = check.lost_lines_of(&member.commit);
        if !lost.is_empty() {
            if let Some((_, reference)) = check
                .references
                .iter()
                .find(|(commit, _)| *commit == member.commit)
            {
                lines.push(format!(
                    "    {}: {}, its newest listing write",
                    inline_human_text(&member.name),
                    release::read_against_text(&reference.write, &reference.release)
                ));
            }
            lines.push(format!("    {}:", inline_human_text(&member.name)));
            lines.extend(lost);
        }
    }
    for lost in &check.lost {
        lines.push(format!("    {}:", inline_human_text(&lost.member.name)));
        lines.extend(lost_release_lines(lost, subject));
    }
    if !lines.is_empty() {
        lines.insert(0, "  lines each member lacks:".to_owned());
    }
    lines
}

/// The lines that name what `lost`, a member whose lines the subject lost,
/// lacks ([`release::lost_lines`]), each ending ` (lost in <release>)` with
/// the release that lost it, or `subject` where that is the subject itself
/// and no commit yet; a line of a fix by hand charged to the member ends
/// ` (a line of the fix by hand of <release>'s adopt <commit>, lost in
/// <release>)` ([`release::LostLine::fix`]). The lines are grouped by their
/// release and fix, in the order each first loses one. Each text is read
/// from the repository, so [`release::lost_lines`] escapes it, and so is
/// each fix's name, escaped here.
fn lost_release_lines(lost: &release::LostMember, subject: &str) -> Vec<String> {
    type Group<'l> = (
        Option<&'l CommitId>,
        Option<&'l release::LostFix>,
        Vec<Lost>,
    );
    let mut groups: Vec<Group<'_>> = Vec::new();
    for line in &lost.lines {
        let (by, fix) = (line.release.as_ref(), line.fix.as_ref());
        match groups
            .iter_mut()
            .find(|(at, of, _)| *at == by && *of == fix)
        {
            Some((.., entries)) => entries.push(line.lost.clone()),
            None => groups.push((by, fix, vec![line.lost.clone()])),
        }
    }
    let mut lines = Vec::new();
    for (by, fix, entries) in groups {
        let by = by.map_or(subject, CommitId::short);
        let of = fix.map_or_else(String::new, |fix| {
            format!(
                "a line of {}, ",
                fix_title((&fix.name, &fix.commit), inline_human_text)
            )
        });
        lines.extend(
            release::lost_lines(
                (&entries, &lost.word_step_skipped),
                release::LOST_LINE_INDENT,
            )
            .into_iter()
            .map(|line| format!("{line} ({of}lost in {by})")),
        );
    }
    lines
}

/// What a refusal or a statement says, after `lost`'s member, of the lines
/// it lost: the write its own lines were read against, where any of its
/// own lines is lost or no fix's line is charged to it, then, for the
/// lines of fixes by hand charged to it, `its own commits change lines of`
/// each such fix ([`fix_title`]), each once. Each name is escaped.
fn lost_member_reference(lost: &release::LostMember) -> String {
    let mut fixes: Vec<&release::LostFix> = Vec::new();
    for fix in lost.lines.iter().filter_map(|line| line.fix.as_ref()) {
        if !fixes.contains(&fix) {
            fixes.push(fix);
        }
    }
    let mut said = Vec::new();
    if fixes.is_empty() || lost.lines.iter().any(|line| line.fix.is_none()) {
        said.push(lost.reference.as_ref().map_or_else(
            || "no recorded write lists this member".to_owned(),
            |reference| release::read_against_text(&reference.write, &reference.release),
        ));
    }
    if !fixes.is_empty() {
        let titles: Vec<String> = fixes
            .iter()
            .map(|fix| fix_title((&fix.name, &fix.commit), inline_human_text))
            .collect();
        said.push(format!(
            "its own commits change lines of {}",
            titles.join(", ")
        ));
    }
    said.join("; ")
}

/// The lines of [`refusal_lines`] that name each member of `lost`, which
/// the subject merges and whose lines it lacks: under `--allow-loss`
/// (`allowed`) one statement, else a refusal's heading and a line for each
/// member. Each line it lacks, with the release that lost it, follows the
/// block ([`lacking_lines`]). A member is rendered with the bookmark that
/// holds it, a name read from the repository, so it is escaped.
fn merged_loss_lines(
    repo: &RepoName,
    held: HeldRecords<'_>,
    lost: &[release::LostMember],
    allowed: bool,
) -> Vec<String> {
    let names: Vec<String> = lost
        .iter()
        .map(|lost| {
            format!(
                "{} ({})",
                inline_human_text(&lost.member.name),
                lost_member_reference(lost)
            )
        })
        .collect();
    if allowed {
        return vec![format!(
            "{repo}: --allow-loss: {} without lines of {} member(s) that it merges, each line \
             recorded as lost with the release that lost it: {}",
            held.doing(),
            names.len(),
            names.join(", ")
        )];
    }
    std::iter::once(format!(
        "{} lacks lines of {} member(s) that it merges:",
        held.refusing(repo),
        names.len()
    ))
    .chain(names.iter().map(|name| format!("    {name}")))
    .collect()
}

/// The lines of [`uncarried_cut_lines`] that name each adopt of `fixes`,
/// whose fix the subject lacks ([`fix_title`]), with the files where it
/// lacks it ([`fix_files`]). `allowed` says whether `--allow-drop` names
/// each drop and lets the subject go ahead.
fn fix_lines(
    repo: &RepoName,
    held: HeldRecords<'_>,
    fixes: &[release::LackedFix],
    allowed: bool,
) -> Vec<String> {
    fixes
        .iter()
        .map(|fix| {
            let named = format!(
                "{}{}",
                fix_title((&fix.name, &fix.commit), inline_human_text),
                fix_files(&fix.files, inline_human_text)
            );
            if allowed {
                format!("{repo}: --allow-drop: {} without {named}", held.doing())
            } else {
                format!("{} does not carry {named}", held.refusing(repo))
            }
        })
        .collect()
}

/// What follows [`fix_title`]: `, in N file(s): F, G`, the files of the fix
/// that the subject lacks, each given by `render`. They are the
/// repository's paths, so a message escapes them ([`inline_human_text`])
/// and the cut event keeps them raw.
fn fix_files(files: &[release::HeldFile], render: fn(&str) -> String) -> String {
    let shown: Vec<String> = files.iter().map(|file| render(&file.path)).collect();
    in_files(&shown)
}

/// `, in N file(s): F, G`, the files `shown`, each as given
/// ([`fix_files`], [`undecided_lines`]).
fn in_files(shown: &[String]) -> String {
    format!(", in {} file(s): {}", shown.len(), shown.join(", "))
}

/// The lines of [`refusal_lines`] that name each adopt of `fixes`, whose
/// fix nothing here reads whether the subject carries at the files it
/// names ([`release::CompositionCheck::undecided_fixes`]): one line that
/// names the adopt and those files, `<repo>: refusing to cut: this cut of
/// <commit> leaves undecided the fix by hand of <release>'s adopt <commit>,
/// in <n> file(s): <files>` ([`HeldRecords::refusing`], [`fix_title`],
/// [`in_files`]), then a line for each file that says why
/// ([`undecided_line`]), and how a decision record settles it
/// ([`decision_remedy`]) at `decidable`, the cut whose commit decision
/// records may name ([`release::CompositionCheck::decidable`]). No waiver
/// states one, so there is no statement to give. The adopt's release and
/// commit and each path are escaped ([`inline_human_text`]).
fn undecided_lines(
    repo: &RepoName,
    held: HeldRecords<'_>,
    (fixes, decidable): (&[release::UndecidedFix], Option<&release::DecidableCut>),
) -> Vec<String> {
    let mut lines = Vec::new();
    for fix in fixes {
        let title = fix_title((&fix.name, &fix.commit), inline_human_text);
        let paths: Vec<String> = fix
            .files
            .iter()
            .map(|file| inline_human_text(&file.path))
            .collect();
        lines.push(format!(
            "{} leaves undecided {title}{}",
            held.refusing(repo),
            in_files(&paths)
        ));
        for (file, path) in fix.files.iter().zip(&paths) {
            lines.push(format!(
                "{}{}",
                undecided_line(repo, (path, &title), &file.why),
                decision_remedy(file, decidable)
            ));
        }
    }
    lines
}

/// What follows [`undecided_line`] in a cut's refusal over `file`: how a
/// decision record settles it at `decidable`, the cut that records a commit
/// ([`release::apply_decision_records`]). Where that commit holds no one
/// regular file at the path ([`release::FileAtCut::held`]), no record can
/// bind its bytes and `decide` would refuse one, so it says that no decision
/// record can decide it (`; no decision record can decide it, since the file
/// is not one regular file at <commit>`) and names no command. Otherwise,
/// where the release's records name the file at that commit with another
/// SHA-256, that they decide nothing (`; a decision record of <release>
/// names <path> at <commit> with sha256 <hex>, but the file there has sha256
/// <hex>, so it decides nothing`); then the command that records one, the
/// cut's full commit and the path filled in for the owner to copy (`; once a
/// review rules this file correct, the release owner records that with
/// `knives release decide <release> --at <commit> --path <path> --evidence
/// <link>`, …`). A candidate, which is no commit yet (`None`), has no commit
/// to fill in. The release, a ledger entry's subject, the path and each
/// SHA-256 are escaped ([`inline_human_text`]), and the release and the path
/// quoted for the shell inside the command ([`shell_word`]).
fn decision_remedy(
    file: &release::UndecidedFile,
    decidable: Option<&release::DecidableCut>,
) -> String {
    let Some(cut) = decidable else {
        return "; a decision record (`knives release decide`) decides a file only at a commit \
                that a cut records, and this cut is no commit yet"
            .to_owned();
    };
    let unmatched = match file.at_cut.as_ref() {
        Some(release::FileAtCut { held: None, .. }) => {
            return format!(
                "; no decision record can decide it, since the file is not one regular file at {}",
                cut.commit.short()
            );
        }
        Some(release::FileAtCut {
            held: Some(held),
            recorded,
        }) if !recorded.is_empty() => {
            let recorded: Vec<String> = recorded
                .iter()
                .map(|sha256| inline_human_text(sha256))
                .collect();
            format!(
                "; a decision record of {} names {} at {} with sha256 {}, but the file there has \
                 sha256 {}, so it decides nothing",
                inline_human_text(&cut.release),
                inline_human_text(&file.path),
                cut.commit.short(),
                recorded.join(" or "),
                inline_human_text(held)
            )
        }
        Some(_) | None => String::new(),
    };
    format!(
        "{unmatched}; once a review rules this file correct, the release owner records that with \
         `knives release decide {} --at {} --path {} --evidence <link>`, which decides this file \
         at this commit while it holds these bytes",
        shell_word(&cut.release),
        cut.commit.as_str(),
        shell_word(&file.path)
    )
}

/// The line of [`undecided_lines`] for one file, `path`, of the fix by hand
/// that `title` names ([`fix_title`]), both escaped: `<repo>: <path>:`, why
/// nothing here reads whether the release carries that fix there, with the
/// files that the clean orders of the members' changes give (each `<value>
/// from <n> clean order(s), such as <order>`, joined by `; `), or the
/// members that change the file, then that `--allow-drop` does not settle
/// it. The cause is the one the reading hit ([`knives::jj::Undecided`]): a
/// member whose base's line origins a cut cannot prove, a placement of a cut
/// whose file is not the release's, the bound of either reading, or no clean
/// order. Each member's name, a bookmark read from the repository, and each
/// line of a file are escaped ([`inline_human_text`]). An edit's refusal ends
/// with it; a cut's adds how a decision record settles it
/// ([`decision_remedy`]).
pub(crate) fn undecided_line(
    repo: &RepoName,
    (path, title): (&str, &str),
    why: &knives::jj::Undecided,
) -> String {
    let names = |named: &[String]| -> String {
        let shown: Vec<String> = named.iter().map(|name| inline_human_text(name)).collect();
        shown.join(", ")
    };
    let (reason, found) = match why {
        knives::jj::Undecided::Ambiguous(results) => {
            let shown: Vec<String> = results
                .iter()
                .map(|result| {
                    format!(
                        "{} from {} clean order(s), such as {}",
                        result.value,
                        result.orders,
                        names(&result.first)
                    )
                })
                .collect();
            (
                "its members' changes applied in different clean orders give different files"
                    .to_owned(),
                shown.join("; "),
            )
        }
        knives::jj::Undecided::NoCleanOrder(members) => (NO_CLEAN_ORDER.to_owned(), names(members)),
        knives::jj::Undecided::Bound(members) => (
            format!(
                "{} members change it, more than the {} whose orders knives reads",
                members.len(),
                knives::jj::MAX_ORDERED_MEMBERS
            ),
            names(members),
        ),
        knives::jj::Undecided::UnprovenOrigin(members, origin) => {
            (unproven_origin_reason(origin), names(members))
        }
        knives::jj::Undecided::Placements(members, placements) => {
            (placements_reason(placements), names(members))
        }
        knives::jj::Undecided::PlacementBound(members, limit) => {
            let bound = match limit {
                knives::jj::PlacementLimit::Lines => format!(
                    "the cut does not read their placements, since a version of the file it \
                     reads has more than {} lines",
                    knives::jj::MAX_PLACEMENT_LINES
                ),
                knives::jj::PlacementLimit::Steps => format!(
                    "the cut's proof takes more than the {} steps knives reads",
                    knives::jj::MAX_PLACEMENT_STEPS
                ),
            };
            (format!("{NO_CLEAN_ORDER}, and {bound}"), names(members))
        }
    };
    format!(
        "{repo}: {path}: {reason}, so knives cannot read whether this release carries {title}: \
         {found}; --allow-drop does not settle this, since the release may hold that fix"
    )
}

/// Why no order of an undecided file's members' changes is clean, which
/// each cut-only cause follows ([`undecided_line`]).
const NO_CLEAN_ORDER: &str = "its members' changes conflict in every order";

/// Why a cut does not read the placements of a file whose members' line
/// origins it cannot prove ([`knives::jj::Undecided::UnprovenOrigin`]): the
/// first such member, its base, and what breaks the proof.
fn unproven_origin_reason(origin: &knives::jj::UnprovenOrigin) -> String {
    use knives::jj::OriginGap;
    let member = inline_human_text(&origin.member);
    let base = origin
        .base
        .as_ref()
        .map_or_else(String::new, |base| format!(" {}", base.short()));
    let traced = format!("{member}'s base{base} cannot be traced to the adopt's baseline");
    let why = match &origin.gap {
        OriginGap::Automerge => {
            format!("{traced}, an automerge of its parents that no commit holds")
        }
        OriginGap::Rebuilt { write } => format!(
            "{traced}, the write {} rebuilt on its members, which no commit holds",
            write.short()
        ),
        OriginGap::NoBaseCommit => format!("{member}'s base is not one commit"),
        OriginGap::FileDiffers { baseline } => format!(
            "{member}'s base{base} holds a different file from the adopt's baseline {}",
            baseline.short()
        ),
        OriginGap::PathChanges { baseline, at } => format!(
            "{member}'s base{base} comes from the adopt's baseline {} through {}, which holds a \
             different file",
            baseline.short(),
            at.short()
        ),
        OriginGap::NotFromBaseline { baseline, at } if at.as_str().bytes().all(|b| b == b'0') => {
            format!(
                "{member}'s base{base} does not descend from the adopt's baseline {}",
                baseline.short()
            )
        }
        OriginGap::NotFromBaseline { baseline, at } => format!(
            "{member}'s base{base} comes from {}, which does not descend from the adopt's \
             baseline {}",
            at.short(),
            baseline.short()
        ),
        OriginGap::Bound { baseline } => format!(
            "{member}'s base{base} is more than {} commits from the adopt's baseline {}",
            knives::jj::MAX_ORIGIN_COMMITS,
            baseline.short()
        ),
    };
    format!(
        "{NO_CLEAN_ORDER}, and the cut does not read their placements, since the origins of their \
         lines are not proved: {why}"
    )
}

/// A line of a file as a refusal names it: escaped, between `‹` and `›`,
/// without its line ending, or marked where it has none.
fn shown_line(text: &str) -> String {
    text.strip_suffix('\n').map_or_else(
        || format!("‹{}› with no line ending", inline_human_text(text)),
        |body| format!("‹{}›", inline_human_text(body)),
    )
}

/// The placements of a cut whose files differ
/// ([`knives::jj::Undecided::Placements`]): one that gives the release's
/// file, where the proof reached one, and one that does not, each by the
/// order in which it applies the members, with the first line where the
/// second differs. Where both apply the members in one order, that order
/// gives two files. Where none gives the release's file, that holds only of
/// a proof that read every placement.
fn placements_reason(placements: &knives::jj::Placements) -> String {
    let order = |members: &[String]| -> String {
        let shown: Vec<String> = members.iter().map(|name| inline_human_text(name)).collect();
        shown.join(" then ")
    };
    let placed = placements.placed.as_deref().map_or_else(
        || format!("no line {}", placements.line),
        |text| format!("{} at line {}", shown_line(text), placements.line),
    );
    let held = placements
        .held
        .as_deref()
        .map_or_else(|| "no line".to_owned(), shown_line);
    let differs = format!("has {placed} where this release has {held}");
    let applying = order(&placements.order);
    match (&placements.matched, placements.exhaustive) {
        (Some(matched), _) if *matched == placements.order => format!(
            "{NO_CLEAN_ORDER}, and one order of them, applying {applying}, gives two files: one is \
             this release's, and the other {differs}"
        ),
        (Some(matched), _) => format!(
            "{NO_CLEAN_ORDER}, and their placements give different files: one, applying {}, gives \
             this release's file, and one, applying {applying}, {differs}",
            order(matched)
        ),
        (None, true) => format!(
            "{NO_CLEAN_ORDER}, and no placement of the fix and their changes gives this release's \
             file: one, applying {applying}, {differs}"
        ),
        (None, false) => format!(
            "{NO_CLEAN_ORDER}, and their placements do not all give this release's file: one, \
             applying {applying}, {differs}"
        ),
    }
}

/// The line that closes a refusal of [`uncarried_cut_lines`]: what each
/// refused finding asks for, or `--allow-drop`, whose value for each drop
/// the next line gives ([`drop_flags_line`]). `sources` are the sources
/// whose members the subject lacks, `absent` the newest write where this
/// repository does not hold it, `fixes` the fixes by hand that the series
/// holds the subject lacks, and `fetch` the fetch of each older write that
/// this repository does not hold and that a member the subject lacks a
/// line of is read against ([`unread_fetch_remedy`]), asked first.
///
/// A record is built again after a fetch when this repository does not
/// hold that write, or a write that a lacked file's reference needs, where
/// one of `remotes` has a branch or tag at it ([`unread_fetch`]). A cut gets
/// back a member of the previous cut with `include`, after the move to the
/// newest write where the refusal names one, and after the `adopt` that
/// takes the move's place where the refusal names that too. A member only
/// the newest write holds, a write not held here, and a fix that the newest
/// write carries and the cut lacks mean the release here is older than that
/// write, as on a machine that has not fetched it: so the cut is made again
/// once that write's release is moved to it, after the fetch of each write
/// that [`unread_fetch`] names, and an `include` on the older commit would
/// write a second, divergent write. A write not held here may be one no
/// fetch brings, so both refusals then name `adopt` too ([`adopt_remedy`]),
/// but where this clone holds it only as an import ([`imported_remedy`]).
/// A fix that the subject changes on purpose is kept by an `adopt` of the
/// new content ([`fix_adopt_remedy`]). A record is asked for a commit that
/// carries a fix only where a commit can carry it
/// ([`FixRemedy::commit`]): a fix whose every lacked file has no reference
/// here keeps the adopt of the new content, which gives those files one.
/// What each fix asks for is [`fix_remedy`]'s, read once for the refusal.
/// `--allow-drop` closes the line only where the refusal names a drop
/// (`drops`): a newest write not held here is no drop. `--allow-loss`
/// closes it where the refusal names a member that the subject merges and
/// whose lines it lacks (`losses`), as the way to record each such line as
/// lost.
///
/// The move is never named where the publish remote's commit of the newest
/// write's release holds commits that the write lacks ([`HeldRecords::past`]):
/// it would leave that commit behind. The record as it is of the commit the
/// cut records ([`HeldRecords::committed`]), or of the published commit for
/// a candidate, each drop named, then, where that commit is the published
/// one, the fix-forward past it, takes its place, or, where this repository
/// does not hold the write, its fetch by `knives sync` and the cut again
/// ([`PublishedPast::remedy`]); and the edit by hand is not named, as it
/// would rewrite the commit the remote holds. Where this clone holds the
/// newest write only as an import that it never kept visible
/// ([`HeldRecords::imported`]), the fetch changes nothing, so the remedy is
/// how `cut --corrects` says to keep that write ([`imported_remedy`]).
fn refusal_remedy(
    held: HeldRecords<'_>,
    (sources, absent, fixes, fetch): (
        &[MemberSource<'_>],
        Option<HeldRecord<'_>>,
        &[release::LackedFix],
        Option<String>,
    ),
    (on_drop, remotes, (drops, losses)): (DropDisposition, &Remotes<'_>, (bool, bool)),
) -> String {
    let asks: Vec<FixRemedy<'_>> = fixes.iter().map(|fix| fix_remedy(fix, remotes)).collect();
    let adopt_fixes = held
        .newest_write()
        .filter(|_| !asks.is_empty() && held.past.is_none())
        .map(fix_adopt_remedy);
    if held.record.is_some() {
        let remedies: Vec<String> = fetch
            .into_iter()
            .chain(record_remedy((sources, absent, &asks)))
            .chain(adopt_fixes)
            .collect();
        return closing_line(
            "nothing was recorded",
            &remedies,
            (remotes.unread(), (drops, losses)),
        );
    }
    let outcome = match on_drop {
        DropDisposition::RefuseDiscardingCandidate
        | DropDisposition::RefuseDiscardingCandidateWithLoss => "the candidate was discarded",
        DropDisposition::Allowed
        | DropDisposition::RefuseRecordingNothing
        | DropDisposition::RefuseRecordingNothingWithLoss => "nothing was recorded",
    };
    // `include` follows the move to the newest write, and the `adopt` that
    // takes the move's place where `knives sync` does not bring that write:
    // the release here is older than that write, and an `include` on it
    // would write a second, divergent write.
    let restore = if sources
        .iter()
        .any(|source| matches!(source.record(), Some(HeldRecord::PreviousCut(_))))
    {
        Some(
            "`knives release include <branch>` restores a member the previous cut recorded"
                .to_owned(),
        )
    } else {
        sources
            .iter()
            .any(|source| matches!(source, MemberSource::EarlierWrite))
            .then(|| {
                "`knives release include <branch>` restores a member from an earlier recorded \
                 write"
                    .to_owned()
            })
    };
    let mut remedies: Vec<String> = fetch.into_iter().collect();
    let newer = sources
        .iter()
        .filter_map(|source| source.record())
        .find(|source| matches!(source, HeldRecord::NewestWrite(_)))
        .or(absent)
        .or_else(|| held.newest_write().filter(|_| !asks.is_empty()));
    if let Some(write) = newer {
        let recorded = write.recorded();
        let (name, commit) = (&recorded.name, recorded.commit.short());
        let unread = unread_fetch(&asks);
        remedies.push(if held.imported {
            imported_remedy(held, recorded, &unread)
        } else {
            held.past.map_or_else(
                || {
                    let fetch = if unread.is_empty() {
                        "run `knives sync`, then "
                    } else {
                        unread.as_str()
                    };
                    format!(
                        "{fetch}move {} to {}, its newest recorded write: `jj bookmark set {} -r \
                         {} --allow-backwards`",
                        inline_human_text(name),
                        inline_human_text(commit),
                        shell_word(name),
                        shell_word(commit)
                    )
                },
                |past| past.remedy((recorded, held.subject()), (held.committed, &unread)),
            )
        });
    }
    if let Some(write) = absent.filter(|_| !held.imported) {
        remedies.push(adopt_remedy(write));
    }
    remedies.extend(restore);
    remedies.extend(adopt_fixes);
    // Only an emitted published-past remedy already says to name each drop.
    let drops = drops && !(newer.is_some() && held.past.is_some_and(|past| past.held));
    closing_line(outcome, &remedies, (remotes.unread(), (drops, losses)))
}

/// What a refusal names in place of the move of the release to `write`, its
/// newest recorded write, where this clone holds that write only as an
/// import that it never kept visible ([`HeldRecords::imported`]), after
/// `unread`, each fetch a fix asks for ([`unread_fetch`]): how
/// `cut --corrects` says to keep it ([`unwithdrawable`]). That is the move of
/// the release to the write, pushed ([`keep_write`]), where it leaves nothing
/// the publish remote holds behind;
/// otherwise the record of the commit the cut records, or of the published
/// commit for a candidate, not held against the write, then the carry of
/// what the write held past the published commit
/// ([`CorrectionWords::record_and_fix_forward`]). `knives sync` is never
/// named: this clone holds the write already, so that fetch changes nothing,
/// and the cut again would be refused the same way. The write is a ledger
/// entry's first evidence string: shown escaped.
fn imported_remedy(held: HeldRecords<'_>, write: &RecordedCut, unread: &str) -> String {
    let remedy = held.past.map_or_else(
        || {
            format!(
                "to keep {}, {}",
                inline_human_text(write.commit.short()),
                keep_write(&write.name, &write.commit)
            )
        },
        |past| {
            let recorded = held.committed.unwrap_or(past.commit);
            CorrectionWords {
                name: &write.name,
                remote: past.remote,
                write: &write.commit,
                published: past.commit,
                recorded,
                at: recorded != past.commit,
            }
            .record_and_fix_forward()
        },
    );
    format!("{unread}{remedy}")
}

/// What a refusal asks for about a fix by hand that the subject lacks
/// ([`fix_remedy`]): a commit that carries the fix at the files that the
/// subject lacks, where `commit` says that a commit can, after `fetches`,
/// the fetch of each write that a lacked file's reference needs; and the
/// adopt that keeps the subject's new content there instead
/// ([`fix_adopt_remedy`]).
#[derive(Clone, PartialEq, Eq)]
struct FixRemedy<'r> {
    commit: bool,
    fetches: Vec<Fetch<'r>>,
}

/// The fetch of `commit`, which this repository does not hold, from
/// `remote`, which has `reference` at it now ([`Remotes::at`]).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Fetch<'r> {
    remote: &'r str,
    reference: &'r str,
    commit: &'r CommitId,
}

/// The fetch of `commit` from `remote`, which has `reference` at it now, as
/// a refusal names it: `REMOTE's REF, which holds COMMIT`. The ref is the
/// remote's and the commit a ledger entry's evidence, so both are escaped.
fn fetch_at(remote: &str, reference: &str, commit: &CommitId) -> String {
    format!(
        "{}'s {}, which holds {}",
        inline_human_text(remote),
        inline_human_text(reference),
        inline_human_text(commit.short())
    )
}

/// What a refusal asks for about `fix`, a fix by hand that the subject
/// lacks: the one place that reads the shape of a lacked fix for its
/// remedy ([`refusal_remedy`]).
///
/// A fix lacked at its files keeps the adopt of the subject's new content
/// there. A commit carries it at a file of the adopt's change
/// ([`release::HeldFile::replayed`]), which a commit that the change
/// replays empty onto carries, or at a file with a reference
/// ([`release::FixReference::Write`]). A file whose reference walk stopped
/// at a write that this repository does not hold
/// ([`release::FixReference::Unread`]) is carried after the fetch of that
/// write, where one of `remotes` has a branch or tag at it, and by no commit
/// here otherwise; and no commit carries a file that has no reference at all
/// ([`release::FixReference::Conflicted`]) until an adopt gives it one.
fn fix_remedy<'r>(fix: &'r release::LackedFix, remotes: &'r Remotes<'_>) -> FixRemedy<'r> {
    let (mut commit, mut fetches) = (fix.files.is_empty(), Vec::new());
    for file in &fix.files {
        let referenced = match &file.reference {
            release::FixReference::Write(_) => true,
            release::FixReference::Conflicted => false,
            release::FixReference::Unread { commit: write, .. } => remotes
                .at(write)
                .map(|(remote, reference)| Fetch {
                    remote,
                    reference,
                    commit: write,
                })
                .is_some_and(|found| {
                    if !fetches.contains(&found) {
                        fetches.push(found);
                    }
                    true
                }),
        };
        commit |= file.replayed || referenced;
    }
    FixRemedy { commit, fetches }
}

/// The last line of a refusal ([`refusal_remedy`]): `outcome`, then
/// `remedies`, what the refused findings ask for, `or` the `--allow-drop`
/// that states each drop, given on the line after it
/// ([`drop_flags_line`]), where the refusal names a drop (`drops`), and the
/// `--allow-loss` that records each lost line of a member the subject
/// merges, where it names such a line (`losses`). Where it names neither
/// and asks for nothing, as for a fix by hand whose carriage nothing here
/// reads ([`undecided_lines`]), which no waiver states, the outcome stands
/// alone. Where a remote could not be read for a fetch, `unread` names it.
fn closing_line(
    outcome: &str,
    remedies: &[String],
    (unread, (drops, losses)): (&[&str], (bool, bool)),
) -> String {
    const ALLOW: &str = "re-run with --allow-drop to state the drop is intended";
    const LOSS: &str = "--allow-loss <reason> to record each lost line as lost, giving the \
                        review that judged the loss";
    let unread = if unread.is_empty() {
        String::new()
    } else {
        format!("; {} could not be read", unread.join(" and "))
    };
    let allow = match (drops, losses) {
        (true, true) => format!("{ALLOW}, and with {LOSS}"),
        (false, true) => format!("re-run with {LOSS}"),
        (_, false) => ALLOW.to_owned(),
    };
    match (remedies.is_empty(), drops || losses) {
        (true, true) => format!("  {outcome}; {allow}{unread}"),
        (true, false) => format!("  {outcome}{unread}"),
        (false, true) => format!("  {outcome}; {}, or {allow}{unread}", remedies.join("; ")),
        (false, false) => format!("  {outcome}; {}{unread}", remedies.join("; ")),
    }
}

/// What a refused record asks for ([`refusal_remedy`]) about the members
/// that `sources` hold, the newest write where `absent` names it, and
/// `asks`, what each fix by hand that it lacks asks for, after each fetch
/// that they ask for ([`unread_fetch`]). It asks for a commit that carries
/// a fix only where a commit can carry it ([`FixRemedy::commit`]), so
/// `None` where nothing else is lacked: the adopt of the new content, or
/// `--allow-drop`, is then the way on.
fn record_remedy(
    (sources, absent, asks): (
        &[MemberSource<'_>],
        Option<HeldRecord<'_>>,
        &[FixRemedy<'_>],
    ),
) -> Option<String> {
    let holdable = asks.iter().filter(|ask| ask.commit).count();
    let remedy = match absent {
        Some(write) => format!(
            "run `knives sync`, then record a commit that carries what {} carries; {}",
            inline_human_text(write.recorded().commit.short()),
            adopt_remedy(write)
        ),
        None if sources.is_empty() && holdable == 0 => return None,
        None if sources.is_empty() && holdable == 1 => {
            "record a commit that carries that fix".to_owned()
        }
        None if sources.is_empty() => "record a commit that carries those fixes".to_owned(),
        None if holdable > 0 => "record a commit that carries each of them and each fix".to_owned(),
        None => "record a commit that carries each of them".to_owned(),
    };
    Some(format!("{}{remedy}", unread_fetch(asks)))
}

/// What a refusal says first where a fix needs a commit that this
/// repository does not hold and origin or the publish remote has: each
/// fetch that `asks`, what each fix asks for ([`fix_remedy`]), names: the
/// fetch of the write where the walk for the reference of a file that the
/// subject lacks stopped, a recorded write that this repository does not
/// hold ([`release::FixReference::Unread`]). No commit carries such a file
/// until this repository holds that write. Each names the remote and the
/// branch or tag that has the commit now, once: `fetch REMOTE's REF, which
/// holds COMMIT, then `. Empty where no fix asks for a fetch. The ref is
/// the remote's and the commit a ledger entry's evidence, so both are
/// escaped.
fn unread_fetch(asks: &[FixRemedy<'_>]) -> String {
    let mut fetches: Vec<Fetch<'_>> = Vec::new();
    for fetch in asks.iter().flat_map(|ask| &ask.fetches) {
        if !fetches
            .iter()
            .any(|seen| (seen.remote, seen.reference) == (fetch.remote, fetch.reference))
        {
            fetches.push(*fetch);
        }
    }
    if fetches.is_empty() {
        return String::new();
    }
    let named: Vec<String> = fetches
        .iter()
        .map(|fetch| fetch_at(fetch.remote, fetch.reference, fetch.commit))
        .collect();
    format!("fetch {}, then ", named.join(" and "))
}

/// The fork's remotes, read at most once, where a refusal first asks where
/// a commit that this repository does not hold can be fetched from
/// ([`fix_remedy`]): origin, and the publish remote where it is another
/// remote. Each is read with one `git ls-remote` of its branches and tags
/// ([`knives::jj::remote_refs`]), so what a remedy names is what the remote
/// has now, not what this repository last fetched. The cut lets its lock go
/// before the first read ([`ForkHold`]): only a refusal reads them.
struct Remotes<'a> {
    /// The remotes to read, each by name with its URL.
    urls: Vec<(&'a str, &'a str)>,
    /// What they have, once read.
    read: OnceCell<Advertised<'a>>,
    /// The cut's lock, let go before the first read; `None` in a test.
    lock: Option<&'a ForkHold>,
}

impl<'a> Remotes<'a> {
    /// The remotes of `entry`, not read yet, for a cut that holds `lock`.
    fn of(entry: &'a knives::config::RepoEntry, lock: &'a ForkHold) -> Self {
        let mut urls = vec![("origin", entry.remote(Role::Origin))];
        if entry.has_split_release() {
            urls.push(("release", entry.remote(Role::Release)));
        }
        Self {
            urls,
            read: OnceCell::new(),
            lock: Some(lock),
        }
    }

    /// Remotes that have `advertised`, read already.
    #[cfg(test)]
    fn read_as(advertised: Advertised<'a>) -> Self {
        Self {
            urls: Vec::new(),
            read: OnceCell::from(advertised),
            lock: None,
        }
    }

    /// What the remotes have, read on the first call, once the cut has let
    /// its lock go.
    fn advertised(&self) -> &Advertised<'a> {
        self.read.get_or_init(|| {
            if let Some(lock) = self.lock {
                lock.release();
            }
            let mut advertised = Advertised::default();
            for &(name, url) in &self.urls {
                match knives::jj::remote_refs(url, &["refs/heads/*", "refs/tags/*"]) {
                    Ok(refs) => advertised.refs.push((name, refs)),
                    Err(_) => advertised.unread.push(name),
                }
            }
            advertised
        })
    }

    /// The remote and the branch or tag that has `commit` now
    /// ([`Advertised::at`]), reading the remotes if they are not read yet.
    fn at(&self, commit: &CommitId) -> Option<(&str, &str)> {
        self.advertised().at(commit)
    }

    /// The remotes that could not be read, where they were read: empty
    /// where no refusal asked.
    fn unread(&self) -> &[&'a str] {
        match self.read.get() {
            Some(advertised) => &advertised.unread,
            None => &[],
        }
    }
}

/// What the fork's remotes have now ([`Remotes::advertised`]).
#[derive(Debug, Default)]
struct Advertised<'a> {
    /// Each remote that was read, by name, with each of its branches and
    /// tags and that ref's commit.
    refs: Vec<(&'a str, BTreeMap<String, CommitId>)>,
    /// Each remote that could not be read, by name.
    unread: Vec<&'a str>,
}

impl Advertised<'_> {
    /// The first remote, in the order read, and the first of its branches
    /// and tags, in name order, whose commit is `commit`. A ledger may give
    /// the commit short, so a ref's full commit is `commit` where it starts
    /// with it, as the audit compares a recorded commit with a commit it
    /// reads; an empty commit names none. A peeled tag's `^{}` is left out.
    fn at(&self, commit: &CommitId) -> Option<(&str, &str)> {
        let recorded = commit.as_str();
        if recorded.is_empty() {
            return None;
        }
        self.refs.iter().find_map(|(remote, refs)| {
            refs.iter()
                .find(|(_, at)| at.as_str().starts_with(recorded))
                .map(|(reference, _)| (*remote, reference.strip_suffix("^{}").unwrap_or(reference)))
        })
    }
}

/// What a refusal over a fix by hand that the subject lacks says to keep
/// the subject's own content at the fix's files instead: change those files
/// by hand on the release of `write`, the newest recorded write, and run
/// `knives release adopt` on it, so that the new adopt holds them. The
/// release is a ledger entry's subject: shown escaped, and quoted for the
/// shell inside the command.
fn fix_adopt_remedy(write: HeldRecord<'_>) -> String {
    let name = &write.recorded().name;
    format!(
        "to keep the new content of those files, edit {} by hand to hold it and run `knives \
         release adopt {}`",
        inline_human_text(name),
        shell_word(name)
    )
}

/// What a refusal over `write`, a newest write this repository does not
/// hold, says after its fetch by `knives sync`: where that fetch does not
/// bring that commit, as when git refused the push of a write that `adopt`
/// had recorded, that `knives release adopt <release>` records the commit
/// this repository holds as the release's newest write. The release and the
/// commit are a ledger entry's subject and first evidence string: shown
/// escaped, and the release quoted for the shell inside the command.
fn adopt_remedy(write: HeldRecord<'_>) -> String {
    let recorded = write.recorded();
    let (name, commit) = (&recorded.name, recorded.commit.short());
    format!(
        "if `knives sync` does not bring {}, `knives release adopt {}` records the commit this \
         repository holds as {}'s newest write",
        inline_human_text(commit),
        shell_word(name),
        inline_human_text(name)
    )
}

/// The lines of [`uncarried_cut_lines`] that name `dropped`, members that
/// `source` requires and the cut subject does not carry: one
/// statement under `--allow-drop`, else a refusal's heading and a line for
/// each member.
///
/// A cut names a member of the previous cut as it always has, and a member
/// only the newest write holds with that release and its write; a cut that
/// records a commit names that commit in either heading
/// ([`HeldRecords::this_cut`]). A record names a member of the newest write
/// with that release, as the newest the ledger records in the series, and a
/// member only the previous cut holds with that cut
/// ([`HeldRecords::holds`]).
fn dropped_lines(
    repo: &RepoName,
    (held, source): (HeldRecords<'_>, MemberSource<'_>),
    dropped: &[&str],
    allowed: bool,
) -> Vec<String> {
    let count = dropped.len();
    let name = source.record().map_or_else(String::new, |record| {
        inline_human_text(&record.recorded().name)
    });
    let dropped: Vec<String> = dropped
        .iter()
        .map(|member| inline_human_text(member))
        .collect();
    let holds = source.record().map_or_else(
        || "from earlier recorded write(s)".to_owned(),
        |record| held.holds(record, &name),
    );
    if allowed {
        return vec![format!(
            "{repo}: --allow-drop: {} without {count} member(s) {holds}: {}",
            held.doing(),
            dropped.join(", ")
        )];
    }
    let heading = match (source.record(), held.record) {
        (Some(source @ HeldRecord::PreviousCut(_)), None) => format!(
            "{repo}: refusing to cut: the {} recorded {count} member(s) {} does not carry:",
            source.title(&name),
            held.this_cut()
        ),
        _ => format!(
            "{} does not carry {count} member(s) {holds}:",
            held.refusing(repo)
        ),
    };
    std::iter::once(heading)
        .chain(dropped.iter().map(|member| format!("    {member}")))
        .collect()
}

/// What a cut that recorded the published composition says: that, and the
/// previous recorded cut it follows. The previous cut's name and commit are a
/// ledger entry's subject and first evidence string, so each is escaped.
fn recorded_published_line(
    repo: &RepoName,
    (name, publish_remote): (&str, &str),
    published: &knives::ids::CommitId,
    previous: Option<&RecordedCut>,
) -> String {
    let previous = previous.map_or_else(
        || "no previous recorded cut".to_owned(),
        |recorded| {
            format!(
                "previous recorded cut {} was {}",
                inline_human_text(&recorded.name),
                inline_human_text(recorded.commit.short())
            )
        },
    );
    format!(
        "{repo}: recorded published composition {name}@{publish_remote} ({}) as the cut; \
         {previous}",
        published.short()
    )
}

struct CompletedCut<'a> {
    name: &'a str,
    request: &'a release::Cut,
    created: &'a knives::ids::CommitId,
    /// The parents of `created` that are earlier writes of its name, never
    /// members: a fixed branch's published commit that a cut records may
    /// have the release it followed as a parent. The event records each with
    /// the carrier label ([`knives::release_model::carrier_label`]).
    carriers: &'a [CommitId],
    audit: &'a release::CutAudit,
    /// Each parent of a fixed branch's published commit whose lines the
    /// audit read missing and that `--allow-loss` let the record go ahead
    /// without ([`lost_parents`]): the event records each of those lines as
    /// lost, with the release that lost it.
    lost: &'a [release::LostMember],
    /// The reason `--allow-loss` gave, which the event records after the
    /// lost lines of `lost` and of [`release::CompositionCheck::lost`].
    loss: Option<&'a str>,
    /// The recorded members of the previous cut and the newest recorded
    /// write that a fixed branch's published commit carries but does not
    /// merge, through a carrier or a rewrite
    /// ([`release::CompositionCheck::held`]), and each it merges whose lines
    /// it lost ([`release::CompositionCheck::lost`]): the event keeps each
    /// in its evidence. An inherited plain record keeps superseded tips
    /// separately in [`Self::loss_references`].
    kept_members: &'a [CommitId],
    /// Tips and accepted lost members kept so later reads use this write as
    /// their listing reference instead of charging the same lost lines again.
    /// A loss reference creates no member, parent, or evidence role; those
    /// roles may independently name the same commit
    /// ([`knives::ledger::Entry::loss_references`]).
    loss_references: &'a [CommitId],
    scheme: &'a ReleaseScheme,
    /// The records the cut was held against ([`CompositionGate::held`]), for
    /// its event to restate.
    held: Option<HeldRecords<'a>>,
    check: &'a release::CompositionCheck,
    /// What `--allow-drop` let the cut go ahead without, said after the reap.
    stated_drop: Option<&'a OrphanedLineage>,
    /// The release logs the cut wrote as the union of their sides.
    unions: &'a [knives::jj::UnionedFile],
    /// The mark the event ends with when knives could not check the release
    /// the cut duplicates ([`release::unchecked_suffix`]); empty otherwise.
    unchecked: &'a str,
    /// The composition of a release composed outside knives that `cut NAME
    /// --at` records: its members, every parent the trunk holds left out
    /// ([`record_hand_cut`]). The event records it, and says the release was
    /// composed outside knives ([`RECORDED_OUTSIDE`]). `None` for a cut
    /// knives wrote or recorded as published, whose event reads its
    /// composition from the commit ([`release::parent_sources`]).
    composition: Option<&'a [(String, CommitId)]>,
    /// The release of plain commits on a recorded write that a fixed
    /// branch's cut records ([`plain_release`]): its event records no member
    /// parent, the write as its carrier, and the change of those commits as
    /// its fix by hand. `None` for every other cut.
    plain: Option<&'a PlainRelease>,
    historical: Option<&'a knives::ledger::Historical>,
    /// The parts a Historical record's event states for each fix by hand it
    /// goes without that this repository does not hold
    /// ([`HistoricalRecord::unread_drops`]).
    unread_drops: &'a [String],
    inherited_predecessor: Option<&'a CommitId>,
    /// What a record that starts a new upstream base states, which its
    /// event names after the members it merges ([`NewBaseRecord`]); `None`
    /// for every other cut.
    new_base: Option<&'a NewBaseRecord>,
}

impl CompletedCut<'_> {
    /// The exit of the cut's checks: findings where the audit or the
    /// composition gate could not read a member, or a fix by hand, for an
    /// unresolved conflict, or the audit read a member unresolved
    /// ([`release::CutAudit::unresolved`]); else 0.
    const fn exit(&self) -> Exit {
        if self.audit.inconclusive.is_empty()
            && self.audit.unresolved.is_empty()
            && !self.check.is_inconclusive()
        {
            Exit::Ok
        } else {
            Exit::Findings
        }
    }
}

/// The event that records which branches and commits became a published
/// release cut, built before its write lands, so the second pass of a
/// recording command compares the whole event before it moves anything or
/// appends it ([`super::release_recording::record_in_two_passes`]).
///
/// The text names the cut's change id beside its commit id. Resolving the
/// cut's conflicts before pushing rewrites the merge, so the commit the event
/// names is not the commit the release remote ends up holding, while the
/// change id survives the
/// rewrite and still resolves to the release. Evidence keeps the commit first:
/// the composition gate parses it from that position. The release logs the
/// cut unioned close the text, after everything a reader of the event parses,
/// and a cut composed outside knives says so before them. The lines that
/// `--allow-loss` let the cut go ahead without, then its reason
/// ([`lost_event_text`]), come before the records the cut was held against
/// ([`restated_delta`]), and so before every part a reader takes from the
/// end of the text, the unchecked mark: a cut that lost a member's line was
/// held against a record, whose restatement follows the reason, or against
/// none, as a release the ledger records no write of, whose `no record`
/// mark follows it, so a reason that ends like a mark is never read as one.
/// The parents recorded are the cut's composition
/// ([`CompletedCut::composition`], else [`release::parent_sources`] of
/// `written`'s parents, read through `opened`); a release of plain commits
/// records none but its carrier, and lists the files of its fix by hand as
/// an `adopt` event lists them ([`CompletedCut::plain`],
/// [`knives::ledger::Entry::fix_files`]). `written` is the recorded commit's
/// facts, [`CompletedCut::created`]'s: a staged cut's commit is in no head
/// yet, so its change and parents are read from the stage.
fn cut_event(
    entry: &knives::config::RepoEntry,
    opened: &knives::jj::Repo,
    cut: &CompletedCut<'_>,
    written: &knives::jj::WriteFacts,
) -> anyhow::Result<EventDraft> {
    let change = &written.change;
    let members = event_members(entry, opened, cut, written)?;
    let members_text = cut
        .plain
        .map_or_else(|| members_event_text(&members), PlainRelease::event_text);
    let historical = cut.historical.map_or_else(String::new, |evidence| {
        format!(
            "; historical predecessor {}, tree {}",
            evidence.predecessor, evidence.tree
        )
    });
    let historical: String = std::iter::once(historical)
        .chain(cut.unread_drops.iter().map(|part| format!("; {part}")))
        .collect();
    let carried_writes = if cut.carriers.is_empty() {
        String::new()
    } else {
        let shorts: Vec<&str> = cut.carriers.iter().map(CommitId::short).collect();
        format!(
            "; carries {}'s earlier write(s), not members: {}",
            cut.name,
            shorts.join(", ")
        )
    };
    let parents: Vec<CommitId> = members.iter().map(|(_, commit)| commit.clone()).collect();
    let mut evidence = vec![cut.created.as_str().to_owned()];
    evidence.extend(parents.iter().map(|commit| commit.as_str().to_owned()));
    // An unverified member stays in evidence so the next gate rechecks it:
    // dropping it from the baseline here would let one conflicted cut launder
    // a member out of the composition without anyone ever stating the drop.
    let unverified: Vec<String> = cut
        .check
        .inconclusive
        .iter()
        .map(|member| member.commit.as_str().to_owned())
        .filter(|sha| !evidence.contains(sha))
        .collect();
    evidence.extend(unverified);
    let kept_text = keep_recorded_members(cut.kept_members, &mut evidence);
    let delta = restated_delta(cut.held, cut.check);
    let mut recorded = recorded_parents(opened, entry, &parents)?;
    recorded.extend(
        cut.carriers
            .iter()
            .map(|carrier| knives::ledger::RecordedParent {
                commit: carrier.as_str().to_owned(),
                branches: vec![knives::release_model::carrier_label(cut.name)],
            }),
    );
    let lost = lost_event_text(
        cut.lost.iter().chain(&cut.check.lost),
        (cut.loss, cut.created),
    );
    // A record that starts a new upstream base says so after the members it
    // merges and the writes it carries, and before the lines it lost: it
    // ends with the old chain's last record, so the operator's words in it
    // are never the last thing a reader of the end of the text sees
    // ([`NewBaseRecord::event_text`]).
    let new_base = cut
        .new_base
        .map(NewBaseRecord::event_text)
        .unwrap_or_default();
    Ok(EventDraft {
        subject: Some(cut.name.to_owned()),
        historical: cut.historical.cloned(),
        inherited_predecessor: cut.inherited_predecessor.map(ToString::to_string),
        text: format!(
            "cut {} as {} (change {}) with {} parent(s): \
             {members_text}{historical}{carried_writes}{kept_text}{new_base}{lost}{delta}{}{}{}",
            cut.name,
            cut.created.short(),
            change.short(),
            members.len(),
            if cut.composition.is_some() {
                RECORDED_OUTSIDE
            } else {
                ""
            },
            union_event_text(cut.unions),
            cut.unchecked
        ),
        evidence,
        parents: recorded,
        fix_files: cut.plain.map_or_else(Vec::new, |plain| plain.fix.clone()),
        loss_references: cut
            .loss_references
            .iter()
            .map(|tip| tip.as_str().to_owned())
            .collect(),
    })
}

/// The members `cut`'s event merges, each with its name, as its text names
/// them ([`cut_event`]): its composition where knives did not compose it
/// ([`CompletedCut::composition`]); none for a release of plain commits
/// ([`CompletedCut::plain`]); else each parent of `written` that is no
/// carrier, named by [`release::parent_sources`].
fn event_members<'c>(
    entry: &knives::config::RepoEntry,
    opened: &knives::jj::Repo,
    cut: &CompletedCut<'c>,
    written: &knives::jj::WriteFacts,
) -> anyhow::Result<Cow<'c, [(String, CommitId)]>> {
    if let Some(composition) = cut.composition {
        return Ok(Cow::Borrowed(composition));
    }
    if cut.plain.is_some() {
        return Ok(Cow::Borrowed(&[]));
    }
    let parents: Vec<CommitId> = written
        .parents
        .iter()
        .filter(|&parent| !cut.carriers.contains(parent))
        .cloned()
        .collect();
    Ok(Cow::Owned(release::parent_sources(
        opened, entry, cut.scheme, &parents,
    )?))
}

/// Read the approved packet at `file`, which `--expect` names, and bound
/// `allow_drop`'s `--allow-loss` by it ([`AllowDrop::expecting`]); the
/// cut is of `name`. A packet that is unreadable ([`ApprovedPacket::read`])
/// refuses the cut: exit 3, before the cut itself reads the fork, so nothing
/// is written; only the checks every `release` command makes before it
/// starts, such as that each release series' base resolves, come first.
fn expecting(
    repo: &RepoName,
    name: &str,
    allow_drop: AllowDrop,
    file: &std::path::Path,
) -> Result<AllowDrop, Exit> {
    match ApprovedPacket::read(file) {
        Ok(packet) => Ok(allow_drop.expecting(packet)),
        Err(reason) => {
            println!(
                "{repo}: refusing to cut {}: the approved packet {} is unreadable: {reason}; \
                 nothing was written",
                inline_human_text(name),
                inline_human_text(&file.display().to_string())
            );
            Err(Exit::Incomplete)
        }
    }
}

/// Compare what `cut`, whose event is `event` and whose commit's facts are
/// `written`, found with the approved packet `--expect` names, where it
/// names one ([`AllowDrop::expect`]); `builds` says whether the cut builds
/// its commit, `building` whether this is the first pass.
///
/// `Ok(None)` without a packet: the cut is as it always was. In the first
/// pass a difference is refused here, before the write's root ref is made,
/// so nothing at all is written: exit 3, naming the first difference
/// ([`ApprovedPacket::difference`]). A match prints the lines that state
/// what the cut goes ahead without, which [`AllowDrop::settle`] held for
/// it, and says that it matched. `Ok(Some(outcome))` is the comparison's
/// outcome for the pass's verdict ([`with_expected`]). In the second pass
/// a difference is said, in the output held for its refusal, and is the
/// outcome, so the verdict differs from the first pass's and
/// [`Recording::confirm`] refuses as it refuses any change of the fork,
/// after the push the first pass made, which its note reports.
///
/// Where a refusal waits for the findings report ([`AllowDrop::refused`]),
/// this prints the report and the refusal is the exit, before any packet
/// is asked ([`reported_findings`]).
fn expected_packet(
    (fork, opened, building): (&Fork<'_>, &knives::jj::Repo, bool),
    allow_drop: &AllowDrop,
    (cut, written, event): (&CompletedCut<'_>, &knives::jj::WriteFacts, &EventDraft),
    builds: bool,
) -> anyhow::Result<Result<Option<String>, Exit>> {
    if let Some(exit) = allow_drop.refused() {
        reported_findings((fork, opened), cut, (written, event), builds)?;
        return Ok(Err(exit));
    }
    let Some(packet) = allow_drop.expect() else {
        return Ok(Ok(None));
    };
    let found = found_cut((fork, opened, building), cut, (written, event), builds)?;
    let repo = &fork.name;
    Ok(match packet.difference(&found) {
        None => {
            allow_drop.emit_stated();
            if building {
                println!(
                    "{repo}: --expect: what the cut found is exactly the approved packet {}, \
                     approved by {}",
                    packet.shown(),
                    packet.approved_by()
                );
            }
            Ok(Some("what the cut found is exactly the packet".to_owned()))
        }
        Some(difference) if building => {
            println!(
                "{repo}: refusing to cut {}: what it found is not the approved packet {}: \
                 {difference}; nothing was written",
                inline_human_text(cut.name),
                packet.shown()
            );
            Err(Exit::Incomplete)
        }
        Some(difference) => {
            println!(
                "{repo}: --expect: what the cut finds now is not the approved packet {}: \
                 {difference}",
                packet.shown()
            );
            Ok(Some(difference))
        }
    })
}

/// Print the findings report of `cut`, a first-pass cut refused over lost
/// lines that `--allow-loss` alone would let through, with the global
/// `--json` and no `--allow-loss` ([`AllowDrop::report`]): what it found,
/// read as the comparison with an approved packet reads it ([`found_cut`]),
/// as one JSON object in the packet's form with `approved_by` null
/// ([`findings_report`]). It is the one object on standard output: every
/// line the cut says goes to standard error while the report can come
/// ([`knives::output::human_to_stderr`]). The refusal itself was told where
/// it was found, which wrote nothing; nor does this.
fn reported_findings(
    (fork, opened): (&Fork<'_>, &knives::jj::Repo),
    cut: &CompletedCut<'_>,
    (written, event): (&knives::jj::WriteFacts, &EventDraft),
    builds: bool,
) -> anyhow::Result<()> {
    let found = found_cut((fork, opened, true), cut, (written, event), builds)?;
    std::println!("{}", findings_report(&found)?);
    Ok(())
}

/// `verdict` with `expected`, the outcome of the comparison with the
/// approved packet ([`expected_packet`]), where `--expect` names one; the
/// same verdict without it, so a cut without `--expect` compares between
/// its passes what it always compared.
fn with_expected(verdict: Verdict, expected: Option<&str>) -> Verdict {
    match expected {
        Some(outcome) => verdict.fact("the comparison with the approved packet", &outcome),
        None => verdict,
    }
}

/// What `cut`, whose event is `event`, found, as the event records it, for
/// the comparison with the approved packet ([`Found`]): its release and
/// commit; every member the event records ([`EventDraft::evidence`] after
/// the commit), each once and by its full id, as an earlier record may
/// hold one by a short id or twice, and each named as the event's text
/// names its members ([`event_members`]), and each it keeps beyond them, a
/// kept or an unverified member, by [`release::parent_sources`]; its
/// carriers; the record it is read against, the first it was held
/// against; and each line it records as lost, from every check that found
/// one, in the event's order ([`lost_event_text`]), its member under the
/// name the composition gives it, the member's recorded name, not the
/// label a refusal prints. A member named by its short id, one this
/// repository cannot read or one no branch or trunk holds, is said on
/// stderr in the first pass (`building`), one line for each, so a reader
/// knows that name is no recorded one.
fn found_cut<'c>(
    (fork, opened, building): (&Fork<'_>, &knives::jj::Repo, bool),
    cut: &'c CompletedCut<'_>,
    (written, event): (&knives::jj::WriteFacts, &EventDraft),
    builds: bool,
) -> anyhow::Result<Found<'c>> {
    let entry = fork.entry;
    let named = event_members(entry, opened, cut, written)?;
    let mut members: Vec<(String, CommitId)> =
        Vec::with_capacity(event.evidence.len().saturating_sub(1));
    for sha in event.evidence.iter().skip(1) {
        let (name, commit) = if let Ok(commit) = opened.resolve_commit(sha) {
            let name = if let Some((name, _)) = named.iter().find(|(_, member)| *member == commit) {
                name.clone()
            } else {
                member_name(fork, opened, cut.scheme, &commit)?
            };
            (name, commit)
        } else {
            let commit = CommitId::new(sha.as_str());
            (commit.short().to_owned(), commit)
        };
        if members.iter().any(|(_, known)| *known == commit) {
            continue;
        }
        if building && name == commit.short() {
            short_member_line(fork, opened, &commit);
        }
        members.push((name, commit));
    }
    // A ledger event may give a write by a short id; a packet cannot.
    let full = |commit: &CommitId| {
        opened
            .resolve_commit(commit.as_str())
            .unwrap_or_else(|_| commit.clone())
    };
    let mut losses = Vec::new();
    for member in cut.lost.iter().chain(&cut.check.lost) {
        let commit = full(&member.member.commit);
        let name = if let Some((name, _)) = members.iter().find(|(_, known)| *known == commit) {
            name.clone()
        } else {
            member_name(fork, opened, cut.scheme, &commit)?
        };
        losses.extend(member.lines.iter().map(|line| {
            Loss::found(member, (name.clone(), commit.clone()), line).with_full_ids(full)
        }));
    }
    Ok(Found {
        release: cut.name,
        commit: cut.created,
        builds,
        members,
        carriers: cut.carriers,
        read_against: cut.held.map(|held| {
            let mut write = release::ListingReference::of(held.first.recorded());
            write.write.commit = full(&write.write.commit);
            write
        }),
        losses,
    })
}

/// The recorded name of `commit`, a member of a cut, as the event's text
/// names a member ([`release::parent_sources`]): the branch or the trunk
/// that holds it, else its short id.
fn member_name(
    fork: &Fork<'_>,
    opened: &knives::jj::Repo,
    scheme: &ReleaseScheme,
    commit: &CommitId,
) -> anyhow::Result<String> {
    Ok(
        release::parent_sources(opened, fork.entry, scheme, std::slice::from_ref(commit))?
            .pop()
            .map_or_else(|| commit.short().to_owned(), |(name, _)| name),
    )
}

/// Say on stderr that `commit`, a member of a cut's findings ([`found_cut`]),
/// is named by its short id, and why: this repository cannot read it, or no
/// branch and no trunk holds it, so it has no recorded name.
fn short_member_line(fork: &Fork<'_>, opened: &knives::jj::Repo, commit: &CommitId) {
    let why = if opened.resolve_commit(commit.as_str()).is_ok() {
        "which no branch and no trunk holds"
    } else {
        "which this repository cannot read"
    };
    eprintln!(
        "{}: the cut event records the member {}, {why}, so its name here is its short id {}",
        fork.name,
        commit.as_str(),
        commit.short()
    );
}

/// The recorded members a fixed branch's cut or record keeps in its event
/// though it does not merge them as parents ([`CompletedCut::kept_members`]):
/// each one the gate found the subject carries
/// ([`release::CompositionCheck::held`]), each one whose lines it lost that
/// `--allow-loss` recorded ([`release::CompositionCheck::lost`]), and each
/// one `--allow-drop` waived that the subject's history holds, `history`
/// being the commits that make it up ([`subject_history`]): the published
/// commit, or a candidate's own parents. So the next record is held to the
/// lines it still has. A waived member the subject never merged is not
/// kept: it lacks every line of it, and keeping it would carry each of them
/// forward. Nor is a drop for the release being checked
/// ([`release::CompositionCheck::removed`]), which the event names dropped,
/// though a carrier's history holds it. A member this repository does not
/// hold is left out: nothing here can read it.
fn kept_members(
    opened: &knives::jj::Repo,
    check: &release::CompositionCheck,
    history: &[CommitId],
) -> anyhow::Result<Vec<CommitId>> {
    let mut kept = check.held.clone();
    kept.extend(check.lost.iter().map(|lost| lost.member.commit.clone()));
    for dropped in &check.dropped {
        if !check.removed.contains(&dropped.commit)
            && opened.resolve_commit(dropped.commit.as_str()).is_ok()
            && history_holds(opened, &dropped.commit, history)?
        {
            kept.push(dropped.commit.clone());
        }
    }
    Ok(kept)
}

/// Add to `evidence` each of `held`'s members it does not hold yet, and the
/// event text that names them ([`CompletedCut::kept_members`]). A recorded
/// member the commit does not merge as a parent, carried through a carrier
/// or a rewrite, with lines it lost, or with a lost line `--allow-drop`
/// waived, stays a recorded member, as an edit event keeps every member: a
/// record that listed only the commit's parents would drop it from every
/// later gate.
pub(crate) fn keep_recorded_members(held: &[CommitId], evidence: &mut Vec<String>) -> String {
    let kept: Vec<&CommitId> = held
        .iter()
        .filter(|member| !evidence.iter().any(|sha| sha == member.as_str()))
        .collect();
    if kept.is_empty() {
        return String::new();
    }
    evidence.extend(kept.iter().map(|member| member.as_str().to_owned()));
    let shorts: Vec<&str> = kept.iter().map(|member| member.short()).collect();
    format!(
        "; keeps {} recorded member(s) it does not merge: {}",
        shorts.len(),
        shorts.join(", ")
    )
}

/// The event text naming each line of the members of `lost` that
/// `--allow-loss` let the cut go ahead without, then the reason it gave:
/// the grammar an `include --allow-loss` writes, with each line and the
/// release that lost it. For each path and release, `; lost:
/// <path>:<line>, <path>:<line> (<member>, <member>: <n> line(s), lost in
/// <release>)`, a path read whole or a mode named by its path alone, then
/// `; why lost: <reason>`. Lines of a fix by hand charged to a member
/// ([`release::LostLine::fix`]) form their own group, `(<member>: <n>
/// line(s) of the fix by hand of <release>'s adopt <commit>, lost in
/// <release>)` ([`fix_title`]). One group names every member that lost
/// exactly those lines of that path in that release, as stacked members do,
/// which lose the same lines at the same line numbers: the event names each
/// line once there, and never drops a member or a release. The groups are
/// in the order each first appears. The release is `created`, the cut's
/// commit, where it is the cut itself. Empty where no line is lost, or no
/// reason let a loss through. The event keeps each name and path raw.
fn lost_event_text<'l>(
    lost: impl IntoIterator<Item = &'l release::LostMember>,
    (reason, created): (Option<&str>, &CommitId),
) -> String {
    use std::fmt::Write as _;
    let Some(reason) = reason else {
        return String::new();
    };
    // Each path, release and fix, with the lines lost there and the members
    // that lost exactly those lines.
    let mut groups: Vec<LostGroup<'_>> = Vec::new();
    for member in lost {
        // The member's lines, by path, release and fix.
        let mut parts: Vec<LostGroup<'_>> = Vec::new();
        for line in &member.lines {
            let path = line.lost.path.as_str();
            let by = line.release.as_ref().unwrap_or(created);
            let fix = line.fix.as_ref();
            let at = line
                .lost
                .line
                .map_or_else(|| path.to_owned(), |number| format!("{path}:{number}"));
            match parts
                .iter_mut()
                .find(|part| part.path == path && part.by == by && part.fix == fix)
            {
                Some(part) => part.lines.push(at),
                None => parts.push(LostGroup {
                    path,
                    by,
                    fix,
                    lines: vec![at],
                    members: Vec::new(),
                }),
            }
        }
        let name = member.member.name.as_str();
        for part in parts {
            match groups.iter_mut().find(|group| group.same_lines(&part)) {
                Some(group) => group.members.push(name),
                None => groups.push(LostGroup {
                    members: vec![name],
                    ..part
                }),
            }
        }
    }
    let mut text = String::new();
    for group in groups {
        let of = group.fix.map_or_else(String::new, |fix| {
            format!(" of {}", fix_title((&fix.name, &fix.commit), str::to_owned))
        });
        // Writing to a String does not fail.
        let _ = write!(
            text,
            "; lost: {} ({}: {} line(s){of}, lost in {})",
            group.lines.join(", "),
            group.members.join(", "),
            group.lines.len(),
            group.by.short()
        );
    }
    if !text.is_empty() {
        let _ = write!(text, "; why lost: {reason}");
    }
    text
}

/// The lines of one path that one release lost, and the members that lost
/// exactly those lines there ([`lost_event_text`]).
struct LostGroup<'l> {
    path: &'l str,
    /// The release that lost them.
    by: &'l CommitId,
    /// The fix by hand whose lines they are, where they are no member's own
    /// ([`release::LostLine::fix`]).
    fix: Option<&'l release::LostFix>,
    /// Each line, `<path>:<line>`, or the path alone where it was read whole.
    lines: Vec<String>,
    members: Vec<&'l str>,
}

impl LostGroup<'_> {
    /// Whether `other` names the same lines of the same path, lost in the
    /// same release, of the same fix or of no fix.
    fn same_lines(&self, other: &Self) -> bool {
        self.path == other.path
            && self.by == other.by
            && self.fix == other.fix
            && self.lines == other.lines
    }
}

/// What a cut event says after its members about the records the cut was
/// held against ([`CompositionGate::held`]): the first record as what it is
/// and how many members it holds ([`HeldRecord::restated`]), `; previous cut
/// NAME recorded N member(s)` or `; NAME's newest recorded write (an edit)
/// holds N member(s)`, then `all carried`, `all kept` where the subject
/// lost lines of a member that it merges ([`lost_event_text`] names them),
/// or the members the subject dropped, each member that only the other
/// record holds named with that record, then each earlier-write obligation,
/// then `; not held against <the newest write> <commit>, which this
/// repository does not hold` for a subject that `--allow-drop` let go ahead
/// without that write, then `; without the fix by hand of <release>'s adopt
/// <commit>, in <n> file(s): <files>` for each fix by hand that
/// `--allow-drop` let the subject go ahead without, with the files where it
/// lacks it ([`fix_title`]), then `; not held against N adopt(s) this
/// repository does not hold: <commits>`, then the unverified members and
/// each fix by hand left inconclusive. Empty when the ledger records
/// neither. The event keeps each name and path raw.
fn restated_delta(held: Option<HeldRecords<'_>>, check: &release::CompositionCheck) -> String {
    let Some(held) = held else {
        return String::new();
    };
    let MemberPartition {
        first,
        other,
        earlier,
    } = held.split(&check.dropped);
    let mut dropped = Vec::new();
    if !first.is_empty() {
        dropped.push(format!("dropped: {}", first.join(", ")));
    }
    if let Some((other, names)) = other
        && !names.is_empty()
    {
        dropped.push(format!(
            "dropped from {}: {}",
            other.title(&other.recorded().name),
            names.join(", ")
        ));
    }
    if !earlier.is_empty() {
        dropped.push(format!(
            "dropped from earlier recorded write(s): {}",
            earlier.join(", ")
        ));
    }
    let carried = match (dropped.is_empty(), check.lost.is_empty()) {
        (true, true) => "all carried".to_owned(),
        (true, false) => "all kept".to_owned(),
        (false, _) => dropped.join("; "),
    };
    let absent = held
        .newest_write()
        .filter(|_| check.absent_write)
        .map(|write| not_held_against_write(&write.with_commit(str::to_owned)))
        .unwrap_or_default();
    let fixes: Vec<String> = check
        .dropped_fixes
        .iter()
        .map(|fix| {
            format!(
                "; without {}{}",
                fix_title((&fix.name, &fix.commit), str::to_owned),
                fix_files(&fix.files, str::to_owned)
            )
        })
        .collect();
    let fixes = fixes.concat();
    let absent_adopts = if check.absent_adopts.is_empty() {
        String::new()
    } else {
        let shorts: Vec<&str> = check
            .absent_adopts
            .iter()
            .map(|adopt| adopt.commit.short())
            .collect();
        not_held_against_adopts(&shorts)
    };
    let unverified: Vec<String> = check
        .inconclusive
        .iter()
        .map(|member| member.name.clone())
        .chain(check.inconclusive_fixes.iter().map(|fix| {
            format!(
                "{}{}",
                fix_title((&fix.name, &fix.commit), str::to_owned),
                fix_files(&fix.files, str::to_owned)
            )
        }))
        .collect();
    let unverified = if unverified.is_empty() {
        String::new()
    } else {
        format!("; unverified: {}", unverified.join(", "))
    };
    format!(
        "; {}; {carried}{absent}{fixes}{absent_adopts}{unverified}",
        held.first.restated()
    )
}

/// A commit knives did not write, held as every cut is held before it is
/// recorded: the fixed branch's published composition ([`run_release`]) and
/// a release cut outside knives ([`record_hand_cut`]).
struct CommittedCut<'a> {
    commit: &'a CommitId,
    /// Every parent of `commit`, carriers and parents the trunk holds
    /// included: what its parent block is read against.
    parents: &'a [CommitId],
    /// Each member with where it came from, as the audit reads them.
    members: &'a [(String, CommitId)],
    /// What the audit measures each member and the drift from
    /// ([`release::audit_cut`]).
    context: release::AuditContext<'a>,
    carried_from: release::CarriedFrom,
}

/// What [`checked_committed_cut`] found, for the cut event to restate.
struct CheckedCut {
    audit: release::CutAudit,
    check: release::CompositionCheck,
    /// Each parent the audit read missing whose lines `--allow-loss` let the
    /// record go ahead without ([`lost_parents`]): the event records each of
    /// those lines as lost.
    lost: Vec<release::LostMember>,
}

/// Audit `cut`'s commit ([`report_cut_audit`]), then hold it against the
/// gate's baseline ([`recorded_composition_check`]), then settle
/// `--allow-drop` ([`AllowDrop::settle`]). `Err` is the exit of a refusal,
/// already reported: nothing is recorded. A file of a fix by hand that the
/// gate holds is the gate's to judge, not the drift check's
/// ([`release::CutAudit::leave_fixes_to_gate`]). Where the commit is a fixed
/// release branch's published commit ([`CompositionGate::in_hand`]), which
/// is published already and has no other name to be made again under, a
/// parent the audit reads missing is a member whose lines it lost, which
/// `--allow-loss` records ([`lost_parents`]), and a refusal over such
/// members names each line with the release that lost it. Where those are
/// the audit's only findings and the gate holds a record, they are taken out
/// of the audit and prepended to the shared check's losses, with or without
/// a reason. That check owns their refusal and buffered success reporting,
/// so one refusal names every lost line and asks for `--allow-loss` only
/// where no reason was given. On success, the parent losses move back to
/// [`CheckedCut::lost`] before settlement, preserving [`restated_delta`]'s
/// recorded-member losses and [`cut_event`]'s loss order. Only where the gate
/// holds no record does the audit refuse them itself and [`lost_parents`]
/// buffer their success statements. A release cut outside knives
/// ([`CompositionGate::record`]) is refused over such a parent instead, to
/// be made again; the gate sorts out the losses of its recorded members all
/// the same ([`sort_out_losses`]).
///
/// The cut writes no commit, so a commit every gate let through is recorded
/// as it is: each false line of its parent block, read against all of its
/// parents ([`release::read_parent_block`]), is named on stderr, and it
/// changes neither the record nor the exit. A refused commit's block is
/// never read.
fn checked_committed_cut(
    repo: &RepoName,
    cut: &CommittedCut<'_>,
    (gate, allow_drop): (&CompositionGate<'_>, &AllowDrop),
    historical: Option<&HistoricalRecord<'_>>,
) -> anyhow::Result<Result<CheckedCut, Exit>> {
    let mut audit = release::audit_cut(
        gate.path,
        cut.members,
        release::CutSubject::Committed(cut.commit),
        cut.context,
    )?;
    if let Some(historical) = historical {
        historical.require_predecessor_bases(cut.commit, &audit)?;
    }
    audit.leave_fixes_to_gate(&gate.fixes);
    // A separate decision may explain only a new regular file made in this
    // merge's resolution. It never settles member losses or existing paths.
    if cut.parents.len() >= 2
        && let (Some(release), Some((previous, _))) =
            (gate.decided_release(), cut.context.drift_from)
    {
        let records = gate.ledger.iter().filter(|entry| {
            entry.kind.is_event() && entry.subject.as_deref() == Some(release.as_str())
        });
        let mut remaining = Vec::new();
        for path in std::mem::take(&mut audit.unexplained) {
            let bytes = gate.opened.file_bytes(cut.commit, &path)?;
            let mut absent = gate.opened.path_absent(previous, &path)?
                && gate.opened.path_absent(cut.context.upstream_trunk, &path)?;
            for parent in cut.parents {
                absent &= gate.opened.path_absent(parent, &path)?;
            }
            let decided = bytes.as_ref().is_some_and(|bytes| {
                let hash = release::sha256_hex(bytes);
                records.clone().any(|entry| {
                    entry.resolution_files.iter().any(|file| {
                        file.cut == cut.commit.as_str() && file.path == path && file.sha256 == hash
                    })
                })
            });
            if absent && decided {
                println!(
                    "{repo}: {}: reviewed new resolution file decided at {}",
                    inline_human_text(&path),
                    cut.commit.short()
                );
            } else {
                remaining.push(path);
            }
        }
        audit.unexplained = remaining;
    }
    let mut lost = match gate.in_hand {
        Some((name, _)) if gate.record.is_none() => {
            lost_parents(repo, &mut audit, (gate, name, cut.commit), allow_drop)?
        }
        _ => Vec::new(),
    };
    // `lost_parents` finds lines only where every member the audit read
    // missing is such a parent, and the audit found nothing else.
    let merged = if lost.is_empty() || gate.held().is_none() {
        Vec::new()
    } else {
        audit.missing.clear();
        std::mem::take(&mut lost)
    };
    if let Some(exit) = report_cut_audit(
        repo,
        &audit,
        (cut.carried_from, cut.context.drift_from),
        &lost,
    ) {
        // `lost` holds lines only where the gate holds no record and the
        // audit's every finding is such a parent ([`lost_parents`]), so
        // `--allow-loss` alone would lift this refusal: it waits for the
        // findings report, where the pass prints one, and the audit goes on
        // as `--allow-loss` would leave it ([`reported_findings`]).
        if lost.is_empty() || !allow_drop.defer_refusal(exit) {
            return Ok(Err(exit));
        }
        audit.missing.clear();
    }
    let merged_count = merged.len();
    let mut subject = release::CutSubject::Committed(cut.commit);
    let mut check =
        match recorded_composition_check(repo, &mut subject, (gate, allow_drop), merged)? {
            Ok(check) => check,
            Err(exit) => return Ok(Err(exit)),
        };
    if merged_count != 0 {
        // Reporting is shared; the event keeps parent losses separate from
        // recorded-member losses for its restated delta and loss order.
        let recorded = check.lost.split_off(merged_count);
        lost = std::mem::replace(&mut check.lost, recorded);
    }
    if let Some(exit) = allow_drop.settle(repo) {
        return Ok(Err(exit));
    }
    if let Some(historical) = historical {
        // Equality proves carriage, not readability of the required objects.
        historical.require_readable_objects(gate, cut, (&audit, &check))?;
    }
    let message = gate.opened.description_of(cut.commit.as_str())?;
    for line in release::read_parent_block(&message, cut.parents).false_lines {
        eprintln!(
            "{repo}: {}; the cut records the commit as it is and writes none",
            release::false_parent_line_text(cut.commit, &line)
        );
    }
    Ok(Ok(CheckedCut { audit, check, lost }))
}

/// The parents of `commit`, a fixed release branch `name`'s published
/// commit, that `audit` read missing, as members whose lines it lost
/// ([`LossPass::lost_member`]): it merges each. Each line is named with the release
/// that lost it, read in the history of `commit` after the newest recorded
/// write that lists the member, where one does. Each value of `--allow-drop`
/// that names one is marked, as it names no drop ([`AllowDrop::mark_merged`]).
/// Only where the gate holds no record and `--allow-loss` gives the reason
/// is each taken out of the audit's missing members, with its success lines
/// held for [`AllowDrop::settle`]. Otherwise, with a record, the caller moves
/// these losses to the shared check, which owns their refusal and buffered
/// success reporting ([`checked_committed_cut`]). None, so that the audit
/// refuses with no flag, where a member read missing has no reading, or where
/// a file no member explains or a member read against a write that this
/// repository does not hold ([`release::CutAudit::unread`]) refuses the commit
/// whatever `--allow-loss` gives.
fn lost_parents(
    repo: &RepoName,
    audit: &mut release::CutAudit,
    (gate, name, commit): (&CompositionGate<'_>, &str, &CommitId),
    allow_drop: &AllowDrop,
) -> anyhow::Result<Vec<release::LostMember>> {
    if !audit.unexplained.is_empty() || !audit.unread.is_empty() {
        return Ok(Vec::new());
    }
    let mut pass = LossPass::new(gate, (name, commit, Some(commit)));
    let mut lost = Vec::new();
    for label in &audit.missing {
        let Some(lines) = audit.members.iter().find(|lines| &lines.label == label) else {
            return Ok(Vec::new());
        };
        let member = release::RecordedMember {
            commit: lines.commit.clone(),
            name: format!("{label}@{}", lines.commit.short()),
        };
        let reference = audit
            .references
            .iter()
            .find(|(commit, _)| *commit == member.commit)
            .map(|(_, reference)| reference);
        let supersession = audit.supersessions.used_for(&member.commit);
        lost.push(pass.lost_member((member, lines), (reference, supersession))?);
    }
    for member in &lost {
        allow_drop.mark_merged(&member.member.commit);
    }
    if !lost.is_empty() && allow_drop.loss().is_some() && gate.held().is_none() {
        let mut lines = Vec::new();
        for member in &lost {
            lines.push(format!(
                "{repo}: --allow-loss: recording without the lines of {} that the published \
                 commit lacks, each recorded as lost:",
                inline_human_text(&member.member.name)
            ));
            lines.extend(lost_release_lines(member, commit.short()));
        }
        allow_drop.state(lines);
        audit.missing.clear();
    }
    Ok(lost)
}

/// `knives release cut NAME --at REV`: record the commit `at` names, a
/// release cut outside knives, as `name`'s cut. No commit is made, and no
/// orphan gate, reap, signing or push of the release runs.
///
/// The name and the pulled plan are gated before this ([`requested_cut`],
/// [`release_plan_exit`]), and the commit and its name here
/// ([`hand_cut_gates`]). Its members are its parents, its carriers and
/// every parent the trunk holds left out ([`hand_cut_composition`]),
/// audited as every cut is ([`checked_committed_cut`]). The audit reads
/// each member from its own fork point with the upstream trunk, and each
/// parent the trunk holds from the fork point of all the members and the
/// trunk ([`HandCut::base`]), and measures the drift
/// from the release the record follows: `follows`, the newest other release
/// of the series, as a cut's audit measures it
/// ([`previous_release_for_record`]). A first record follows no release,
/// and its drift is measured from its members' fork point with the
/// trunk: it is the release every later record's drift is measured from, so
/// a change no member explains is refused in it too. Then the commit is held
/// against the gate's baseline ([`CompositionBaseline`], NAME aside): the
/// members of the series' previous cut and of the newest write of the newest
/// release the ledger records in the series. So a member `include` added
/// after that release's cut is held too, and so is each fix by hand that an
/// `adopt` of any release of the series recorded, file by file, at each
/// file where its hold has not ended ([`release::adopted_fixes`]): the
/// commit's own tree must carry the fix there, by a replay of the adopt's
/// change. An adopt this repository does not hold holds nothing, and is
/// named. The drift check leaves those files to the gate. This repository
/// must hold the newest write, or the record is refused and told to fetch
/// it ([`release::CompositionCheck::absent_write`]). A drop goes ahead only
/// where `--allow-drop` names it ([`AllowDrop`]). A recorded member that the
/// commit's history holds and whose lines it lacks is lost, not dropped
/// ([`sort_out_losses`]): it goes ahead only where `--allow-loss` gives the
/// reason, and the event records its lines and keeps it as a loss reference
/// ([`hand_cut_loss_references`]). Each refusal writes
/// nothing. Only then is the local bookmark staged, where no ref of the name
/// exists, and the commit's ref rooted, under the fork's lock; the root is
/// pushed with no lock held, and the second pass of the record
/// ([`record_in_two_passes`]) runs every gate again under the lock before it
/// makes the bookmark and records the event, which the process sends to a
/// shared ledger before it exits; the commit's repeated headings print once
/// after them, even where the record fails after the bookmark was made
/// ([`write_hand_cut`]). `Ok` holds the exit of a record that was written,
/// or of a first pass that staged it, `Err` the exit of a refusal, which
/// wrote nothing.
/// If another writer recorded the same name and commit during the push,
/// explicitly finish the second pass with the normal already-recorded exit.
/// No bookmark is moved and no duplicate event is appended.
#[allow(
    clippy::too_many_lines,
    reason = "a record's gates, its audit, its staged bookmark and its confirmed event are one ordered pass"
)]
fn record_hand_cut(
    (fork, opened, lock): (&Fork<'_>, &knives::jj::Repo, &ForkHold),
    (name, at, allow_drop): (&str, &str, &AllowDrop),
    (bound, recording): (Bound<'_>, &mut Recording<'_, Option<StagedCut>>),
) -> anyhow::Result<Result<Exit, Exit>> {
    let (repo, entry) = (&fork.name, fork.entry);
    // The pulled plan refused on any problem this read finds.
    let ledger = Ledger::for_fork(fork).read()?.entries;
    let tips = opened.bookmark_tips()?;
    let trunk = opened.resolve_commit(&entry.trunk_ref())?;
    let follows = previous_release_for_record(entry, &tips, name);
    let held = match hand_cut_gates(
        (fork, opened),
        (name, at),
        (&ledger, &tips, follows.as_ref()),
        &trunk,
    )? {
        Ok(held) => held,
        Err(exit) => {
            // With `--expect`, a name recorded already is no match: nothing
            // compared that record's losses with the packet. The first pass
            // refuses; in the second, another writer recorded it during the
            // push, which is the change of the fork every record refuses.
            if exit == Exit::Ok
                && let Some(packet) = allow_drop.expect()
            {
                if matches!(recording.pass(), Pass::Build) {
                    println!(
                        "{repo}: refusing to cut {}: it is recorded already, so nothing compared \
                         it with the approved packet {}; nothing was written",
                        inline_human_text(name),
                        packet.shown()
                    );
                    return Ok(Err(Exit::Incomplete));
                }
                let change = format!(
                    "another writer recorded {}, and nothing compared that record with the \
                     approved packet {}",
                    inline_human_text(name),
                    packet.shown()
                );
                return Ok(Err(recording.changed_path(change)));
            }
            if exit == Exit::Ok
                && let Ok(commit) = opened.resolve_commit(at)
                && recording.complete_if_recorded(name, &commit, &ledger)
            {
                return Ok(Ok(exit));
            }
            return Ok(Err(exit));
        }
    };
    let commit = &held.commit;
    let writes = EarlierWrites::read(opened, name, &ledger, held.published.as_ref())?;
    let composed = match hand_cut_composition(
        (fork, opened),
        (name, commit),
        &writes,
        (&tips, &trunk, follows.as_ref()),
    )? {
        Ok(composed) => composed,
        Err(exit) => return Ok(Err(exit)),
    };
    let parents = opened.parent_commits(commit.as_str())?;
    let record = Some((name, commit));
    let (baseline, fixes) =
        CompositionGate::read_baseline((opened, entry), (&ledger, &tips), record)?;
    let gate = CompositionGate {
        pins: knives::release_pins::Pins::of_baseline(&baseline),
        baseline,
        record,
        // A release cut outside knives is a dated or series release's: a
        // recorded member that the commit's history holds and whose lines it
        // lacks is lost, as on every cut ([`sort_out_losses`]); a member
        // parent that lacks its own lines is refused, to be made again
        // ([`checked_committed_cut`]).
        in_hand: Some((name, commit)),
        opened,
        concealed: None,
        entry,
        lock,
        ledger: &ledger,
        path: &fork.checkout.path,
        parents: &parents,
        members: &parents,
        base: &composed.base,
        trunk: &trunk,
        tips: &tips,
        fixes,
    };
    let committed = CommittedCut {
        commit,
        parents: &parents,
        members: &composed.members,
        // Nothing is carried from an earlier release: a member this commit
        // lacks is missing, however the commit came to drop it. A parent the
        // trunk holds is no member, but the release holds its content: it is
        // read from the members' fork point, and its files explain drift, as
        // a member's.
        context: release::AuditContext {
            previous: None,
            forward_members: None,
            pins: &gate.pins,
            upstream_trunk: &trunk,
            trunk_parents: &composed.bases,
            trunk_parent_base: Some(&composed.base),
            drift_trunk: &composed.base,
            drift_from: Some(composed.drift_from(follows.as_ref().map(|(_, previous)| previous))),
            releases: &[],
            concealed: None,
        },
        carried_from: release::CarriedFrom::Unledgered,
    };
    let checked = match checked_committed_cut(repo, &committed, (&gate, allow_drop), None)? {
        Ok(checked) => checked,
        Err(exit) => return Ok(Err(exit)),
    };
    let loss_references = hand_cut_loss_references(opened, &checked.check, &composed.members)?;
    // The event records the members, never a parent the trunk holds.
    let cut = CompletedCut {
        name,
        request: &release::Cut::from_carried(name.to_owned(), &composed.members),
        created: commit,
        carriers: &[],
        audit: &checked.audit,
        scheme: &entry.release_scheme(),
        held: gate.held(),
        check: &checked.check,
        stated_drop: None,
        // A recorded member whose lines the commit lost is recorded with
        // `--allow-loss`, and kept as a loss reference, never as a member.
        lost: &[],
        loss: allow_drop.loss(),
        kept_members: &[],
        loss_references: &loss_references,
        // Recorded, not written: knives unioned nothing.
        unions: &[],
        unchecked: "",
        composition: Some(&composed.members),
        plain: None,
        historical: None,
        unread_drops: &[],
        inherited_predecessor: None,
        new_base: None,
    };
    let unpushed = held.published.is_none();
    let written = opened.write_facts(commit)?;
    let event = cut_event(entry, opened, &cut, &written)?;
    // With `--expect`, what the record found is compared with the approved
    // packet before anything is written, and again in the second pass
    // ([`expected_packet`]).
    let expected = match expected_packet(
        (fork, opened, matches!(recording.pass(), Pass::Build)),
        allow_drop,
        (&cut, &written, &event),
        false,
    )? {
        Ok(expected) => expected,
        Err(exit) => return Ok(Err(exit)),
    };
    let verdict = Verdict::default()
        .fact("the recorded commit", commit)
        .fact("whether it makes the name", &!held.named)
        .fact("the publish remote's commit of the name", &held.published)
        .fact("the record's audit", &checked.audit)
        .fact("the composition gate", &checked.check)
        .fact(
            "the same-name supersessions",
            &(&checked.audit.supersessions, &checked.check.supersessions),
        )
        .fact("the cut event", &event)
        .fact("the exit", &cut.exit());
    let verdict = with_expected(verdict, expected.as_deref());
    if matches!(recording.pass(), Pass::Build) {
        // The commit is visible already: the one operation is the name's
        // local bookmark, where no ref of it exists.
        let staged = if held.named {
            None
        } else {
            let mut stage = knives::jj::Stage::new(&fork.checkout.path);
            knives::jj::set_bookmark(
                knives::jj::Writing::Staged(&mut stage),
                name,
                commit.as_str(),
            )?;
            stage.finish()
        };
        recording.prepare(Prepared {
            writes: vec![(Namespace::Cuts, commit.clone())],
            staged,
            verdict,
            report: Vec::new(),
            carried: None,
        });
        return Ok(Ok(Exit::Ok));
    }
    let landing = format!("knives: point {name} at {}", commit.short());
    if recording.confirm(&verdict, &landing)?.is_none() {
        return Ok(Err(Exit::Incomplete));
    }
    release::with_last_write_headings(|last| {
        write_hand_cut(fork, (&cut, &event), (held.named, unpushed), (bound, last))
    })
    .map(Ok)
}

/// The superseded tips of the record of a release cut outside knives: each
/// recorded member whose lines the gate found the commit lost
/// ([`release::CompositionCheck::lost`]), which no member of the record, of
/// `members`, is and one of them holds in its history
/// ([`knives::release_model::superseded_tips`]): its event keeps each as a
/// loss reference.
fn hand_cut_loss_references(
    opened: &knives::jj::Repo,
    check: &release::CompositionCheck,
    members: &[(String, CommitId)],
) -> anyhow::Result<Vec<CommitId>> {
    let parents: Vec<CommitId> = members.iter().map(|(_, member)| member.clone()).collect();
    let mut references = knives::release_model::superseded_tips(
        opened,
        check.lost.iter().map(|lost| &lost.member.commit),
        &parents,
    )?;
    release::append_supersession_losses(&mut references, &check.lost);
    Ok(references)
}

/// The writes of `cut NAME --at REV` once its second pass agreed and its
/// local bookmark, where no ref of the name exists (`named` false), landed:
/// the event; then the line that says so, with the push where the publish
/// remote does not hold the name (`unpushed`). The commit's ref was pushed
/// before the second pass; a refused push makes no bookmark and records
/// nothing. The bookmark, or else the event, is read into `last` as soon as
/// it is done ([`release::ReportedWrite`]), so the commit's repeated headings
/// print once after the steps, even where the record after the bookmark
/// fails.
fn write_hand_cut(
    fork: &Fork<'_>,
    (cut, event): (&CompletedCut<'_>, &EventDraft),
    (named, unpushed): (bool, bool),
    (bound, last): (Bound<'_>, &mut Option<release::ReportedWrite>),
) -> anyhow::Result<Exit> {
    let path = &fork.checkout.path;
    let reported = || release::ReportedWrite::read(path, cut.created.clone());
    if !named {
        *last = Some(reported());
    }
    scribe_for(fork, bound)?.record(&event.draft())?;
    // Where a ref of the name was there already, the record is the write.
    if last.is_none() {
        *last = Some(reported());
    }
    println!(
        "{}",
        recorded_hand_cut_line(
            &fork.name,
            (cut.name, cut.created),
            unpushed.then_some(fork.entry.publish_remote())
        )
    );
    // The commit holds no conflict, but a member whose tip is conflicted in
    // one of its own paths cannot be read there, as for any cut.
    Ok(cut.exit())
}

/// The commit a release cut outside knives is recorded at, as its gates
/// read it and its name ([`hand_cut_gates`]).
struct HandCutAt {
    commit: CommitId,
    /// Whether a ref of the name exists here or on the publish remote: each
    /// names the commit. With none, the record makes the local bookmark.
    named: bool,
    /// The publish remote's commit of the name: the commit, or none.
    published: Option<CommitId>,
}

/// The gates of `cut NAME --at REV` after the name's and the plan's, in this
/// order, each refusal writing nothing and exiting 3: REV is one commit that
/// shares history with `trunk` ([`knives::jj::Repo::shares_history`]: the
/// root commit, or a commit made on it apart from the trunk, holds none of
/// the series' base), finished
/// ([`super::release_adopt::refuse_unfinished_commit`]); a recorded write of
/// the name is REV, which is already the record (exit 0), or `adopt`'s to
/// replace ([`refuse_recorded_name`]); the name sorts after every other
/// release of the series ([`newer_release`], with `follows`, the newest
/// other release here or on the publish remote); each ref of the name names
/// REV ([`name_refs`]); a published name is one the publish remote holds,
/// else the record waits for its push ([`unpushed_record_remedy`]). `Err`
/// is the exit, after saying why.
fn hand_cut_gates(
    (fork, opened): (&Fork<'_>, &knives::jj::Repo),
    (name, at): (&str, &str),
    (ledger, tips, follows): (
        &[knives::ledger::Entry],
        &knives::detect::BookmarkTips,
        Option<&(BookmarkRef, CommitId)>,
    ),
    trunk: &CommitId,
) -> anyhow::Result<Result<HandCutAt, Exit>> {
    let (repo, entry) = (&fork.name, fork.entry);
    let shown = inline_human_text(name);
    let commit = match opened.resolve_commit(at) {
        Ok(commit) => commit,
        Err(error) => {
            println!(
                "{repo}: refusing to record {shown}: {} does not resolve to one commit ({})",
                inline_human_text(at),
                problem_human_text(&error.to_string())
            );
            return Ok(Err(Exit::Incomplete));
        }
    };
    if !opened.shares_history(&commit, trunk)? {
        // The trunk is a registry value, like every other, and not escaped.
        println!(
            "{repo}: refusing to record {shown} at {}: it shares no history with the trunk {}: \
             no commit but the root is an ancestor of both, so it is no release of the series",
            commit.short(),
            entry.trunk_ref()
        );
        return Ok(Err(Exit::Incomplete));
    }
    if super::release_adopt::refuse_unfinished_commit(
        repo,
        opened,
        (name, &commit),
        ("record it", "recorded"),
    )? {
        return Ok(Err(Exit::Incomplete));
    }
    if let Some(exit) = refuse_recorded_name(repo, (name, &commit), ledger) {
        return Ok(Err(exit));
    }
    let (scheme, publish_remote) = (entry.release_scheme(), entry.publish_remote());
    if let Some((newer, held)) = newer_release(&scheme, follows, ledger, name) {
        println!(
            "{repo}: refusing to record {shown}: {} sorts after it, and {held}; a record takes a \
             name that sorts after every other release of the series, so record each release in \
             order, the older name first",
            inline_human_text(&newer)
        );
        return Ok(Err(Exit::Incomplete));
    }
    let refs = name_refs(opened, (tips, &scheme, publish_remote), name)?;
    if refs
        .iter()
        .any(|(_, targets)| targets.as_slice() != std::slice::from_ref(&commit))
    {
        let listed: Vec<String> = refs
            .iter()
            .map(|(reference, targets)| {
                let targets: Vec<&str> = targets.iter().map(CommitId::short).collect();
                format!("{reference} at {}", targets.join(" and "))
            })
            .collect();
        println!(
            "{repo}: refusing to record {shown} at {}: each ref of it must name that commit, and \
             its refs are {}; record the commit they name, or move them first",
            commit.short(),
            listed.join(", ")
        );
        return Ok(Err(Exit::Incomplete));
    }
    let published = tips.get(&BookmarkRef::Remote {
        branch: BranchName::new(name),
        remote: RemoteName::new(publish_remote),
    });
    // Each ref of the name names REV now, so the publish remote holds REV
    // exactly when it holds the name.
    if published.is_none()
        && let Some(evidence) = release::published_release(
            opened,
            ledger,
            release::ReleaseAt {
                scheme: &scheme,
                name,
                commits: &[Some(&commit)],
            },
        )?
    {
        println!(
            "{repo}: {}",
            unpushed_record_remedy(fork, (name, &commit), (&evidence, !refs.is_empty()))
        );
        return Ok(Err(Exit::Incomplete));
    }
    Ok(Ok(HandCutAt {
        published: published.cloned(),
        named: !refs.is_empty(),
        commit,
    }))
}

/// Why `name` at `commit`, which `evidence` marks published (a tag or a
/// `record: published` note names the commit), is not recorded while the
/// publish remote does not hold the name, and the commands that record it.
///
/// Consumers are given what the publish remote holds, so the record waits
/// for the push of the name at the commit. The commands make the local
/// bookmark first where no ref of the name exists (`named` is false), push
/// it, then run the same record again.
fn unpushed_record_remedy(
    fork: &Fork<'_>,
    (name, commit): (&str, &CommitId),
    (evidence, named): (&str, bool),
) -> String {
    let (repo, entry) = (&fork.name, fork.entry);
    let remote = entry.publish_remote();
    // The name is the caller's, kept to the series' grammar, whose label
    // takes any character but `/`: shown escaped, and quoted for the shell
    // inside each command. The evidence names a tag or quotes a ledger note.
    let (shown, word, at) = (inline_human_text(name), shell_word(name), commit.short());
    let series = entry
        .selected_series
        .as_ref()
        .map_or_else(String::new, |series| format!(" --series {series}"));
    let mut steps = Vec::new();
    if !named {
        steps.push(format!("`jj bookmark create {word} -r {at}`"));
    }
    steps.push(format!("`jj git push --remote {remote} --bookmark {word}`"));
    steps.push(format!(
        "`knives release --repo {repo}{series} cut {word} --at {at}`"
    ));
    format!(
        "refusing to record {shown} at {at}: it is published ({}), and {remote} does not hold \
         {shown}; a published release is recorded once the publish remote holds it: {}",
        inline_human_text(evidence),
        steps.join(", then ")
    )
}

/// What `cut NAME --at` says once it recorded `name` at `commit`, with the
/// push to make when `push_to`, the publish remote, does not hold the name.
fn recorded_hand_cut_line(
    repo: &RepoName,
    (name, commit): (&str, &CommitId),
    push_to: Option<&str>,
) -> String {
    // The name is the caller's, kept to the series' grammar, whose label
    // takes any character but `/`: shown escaped, and quoted for the shell
    // inside the command.
    let shown = inline_human_text(name);
    let push = push_to.map_or_else(String::new, |remote| {
        format!(
            "; push {shown} with jj git push --remote {remote} --bookmark {}",
            shell_word(name)
        )
    });
    format!(
        "{repo}: recorded {shown} at {} as its cut; nothing was committed{push}",
        commit.short()
    )
}

/// The refusal of a name the ledger already records a write of, unless the
/// newest such write is `commit`, which is already the record: `Some(Ok)`
/// after saying so. A commit made over a recorded write is `adopt`'s to
/// record, never a cut's.
fn refuse_recorded_name(
    repo: &RepoName,
    (name, commit): (&str, &CommitId),
    ledger: &[knives::ledger::Entry],
) -> Option<Exit> {
    let newest = knives::release_model::recorded_writes(ledger, name).next()?;
    let (shown, described) = (inline_human_text(name), release::described_write(&newest));
    if newest.commit == *commit {
        println!(
            "{repo}: {shown} at {} is already recorded, {described}; nothing to record",
            commit.short()
        );
        return Some(Exit::Ok);
    }
    println!(
        "{repo}: refusing to record {shown} at {}: the ledger already records {shown}, newest as \
         {described}; a commit made over a recorded write is recorded with `knives release adopt \
         {}`",
        commit.short(),
        shell_word(name)
    );
    Some(Exit::Incomplete)
}

/// The newest release of `scheme` other than `name` that sorts after it or
/// with it, and where it is held: `follows`, the newest other release here
/// or on the publish remote ([`previous_release_for_record`]), or a cut or
/// edit the ledger records
/// ([`knives::release_model::recorded_release_names`]).
///
/// A record takes a name that sorts after every other release of its series,
/// as a cut does: the reap after the next cut keeps only the newest name.
fn newer_release(
    scheme: &ReleaseScheme,
    follows: Option<&(BookmarkRef, CommitId)>,
    ledger: &[knives::ledger::Entry],
    name: &str,
) -> Option<(String, &'static str)> {
    let key = scheme.cut_key(name)?;
    let held = follows.map(|(reference, _)| {
        (
            reference.branch().as_str(),
            "a ref here or on the publish remote names it",
        )
    });
    let recorded = knives::release_model::recorded_release_names(ledger, scheme)
        .into_iter()
        .filter(|subject| *subject != name)
        .map(|subject| (subject, "the ledger records a cut or edit of it"));
    held.into_iter()
        .chain(recorded)
        .filter(|(newer, _)| scheme.cut_key(newer) >= Some(key))
        .max_by(|(left, _), (right, _)| scheme.cut_key(left).cmp(&scheme.cut_key(right)))
        .map(|(newer, held)| (newer.to_owned(), held))
}

/// Every ref of `name` here and on `publish_remote`, each with what it
/// names: its commit, or each target of a divergent ref. `name` is one of
/// `scheme`'s cuts ([`release::cut_name`]).
fn name_refs(
    opened: &knives::jj::Repo,
    (tips, scheme, publish_remote): (&knives::detect::BookmarkTips, &ReleaseScheme, &str),
    name: &str,
) -> anyhow::Result<Vec<(String, Vec<CommitId>)>> {
    let ours = |reference: &BookmarkRef| {
        reference.branch().as_str() == name
            && knives::ids::is_our_release(reference, scheme, publish_remote)
    };
    // Each is a ref read from the repository.
    let mut refs: Vec<(String, Vec<CommitId>)> = tips
        .iter()
        .filter(|(reference, _)| ours(reference))
        .map(|(reference, commit)| {
            (
                inline_human_text(&reference.to_string()),
                vec![commit.clone()],
            )
        })
        .collect();
    refs.extend(
        opened
            .conflicted_bookmarks()?
            .into_iter()
            .filter(|(reference, _)| ours(reference))
            .map(|(reference, targets)| (inline_human_text(&reference.to_string()), targets)),
    );
    Ok(refs)
}

/// What a release cut outside knives composes.
struct HandCut {
    /// Each member with where it came from ([`release::parent_sources`]).
    /// Never a parent the trunk holds.
    members: Vec<(String, CommitId)>,
    /// Each parent of the reading that the trunk holds, with where it came
    /// from: never a member ([`trunk_reaches`]), but content the release
    /// holds all the same.
    bases: Vec<(String, CommitId)>,
    /// The trunk's fork point with the members, as for a first cut: what
    /// the audit reads each of `bases` from, and the composition gate's
    /// base. With no release to follow, the series' first record measures
    /// its drift from it too ([`Self::drift_from`]).
    base: CommitId,
}

impl HandCut {
    /// What the record's drift is measured from: `follows`, the series'
    /// previous release. The series' first record follows no release, so its
    /// drift is measured from `base`, its members' fork point with the
    /// trunk, and a change no member explains is refused as in a later
    /// record.
    fn drift_from<'a>(
        &'a self,
        follows: Option<&'a CommitId>,
    ) -> (&'a CommitId, release::DriftBase) {
        follows.map_or((&self.base, release::DriftBase::ForkPoint), |previous| {
            (previous, release::DriftBase::PreviousRelease)
        })
    }
}

/// The members of `commit`, a release cut outside knives, or the exit after
/// refusing it.
///
/// A parent the trunk holds, which a trunk position reaches, is never a
/// member: it is one of the bases. Its members are its parents, its
/// carriers left out, and it is refused when it merges no member, when a
/// member is `follows`, the series' previous release, which is never a
/// member either ([`previous_parent_remedy`]), or when a member carries a
/// merge past the trunk ([`chain_record_remedy`]): a release is one flat
/// octopus merge ([`FLAT_RELEASE`]).
fn hand_cut_composition(
    (fork, opened): (&Fork<'_>, &knives::jj::Repo),
    (name, commit): (&str, &CommitId),
    writes: &EarlierWrites,
    (tips, trunk, follows): (
        &knives::detect::BookmarkTips,
        &CommitId,
        Option<&(BookmarkRef, CommitId)>,
    ),
) -> anyhow::Result<Result<HandCut, Exit>> {
    let (repo, entry) = (&fork.name, fork.entry);
    let (shown, at) = (inline_human_text(name), commit.short());
    let reading = read_release(opened, (writes, commit))?;
    let trunks = trunk_positions_in(tips, entry);
    let (mut members, mut bases) = (Vec::new(), Vec::new());
    for sourced in
        release::parent_sources(opened, entry, &entry.release_scheme(), &reading.members)?
    {
        if trunk_reaches(opened, &trunks, &sourced.1)? {
            bases.push(sourced);
        } else {
            members.push(sourced);
        }
    }
    if members.is_empty() {
        println!(
            "{repo}: refusing to record {shown} at {at}: it merges no member: a parent the trunk \
             holds is never a member, and it has no other parent; a release merges the series' \
             branches"
        );
        return Ok(Err(Exit::Incomplete));
    }
    if let Some((previous, previous_commit)) =
        follows.filter(|(_, previous)| members.iter().any(|(_, member)| member == previous))
    {
        // The previous release is a ref read from the repository.
        println!(
            "{repo}: refusing to record {shown} at {at}: its parent {} is {}, the series' \
             previous release, which is never a member; {}",
            previous_commit.short(),
            inline_human_text(previous.branch().as_str()),
            previous_parent_remedy()
        );
        return Ok(Err(Exit::Incomplete));
    }
    let stacked = stacked_branches(opened, entry, &members)?;
    if !stacked.is_empty() {
        for detail in &stacked {
            println!("{repo}: {detail}");
        }
        println!(
            "{repo}: refusing to record {shown} at {at}: {}",
            chain_record_remedy()
        );
        return Ok(Err(Exit::Incomplete));
    }
    let member_tips: Vec<CommitId> = members.iter().map(|(_, tip)| tip.clone()).collect();
    let base = opened.fork_point_of(&member_tips, trunk)?;
    Ok(Ok(HandCut {
        members,
        bases,
        base,
    }))
}

/// What every release is: a record of a commit built on an earlier release
/// is refused with it ([`previous_parent_remedy`], [`chain_record_remedy`]).
const FLAT_RELEASE: &str =
    "a release must be a flat octopus merge of the trunk and its member branches";

/// Why a release cut outside knives whose member carries a merge past the
/// trunk is refused, and how to make the release one flat octopus merge.
fn chain_record_remedy() -> String {
    format!(
        "a member above stacks on an earlier merge; {FLAT_RELEASE}: rebase each member above off \
         the trunk"
    )
}

/// Why a release cut outside knives that merges its series' previous
/// release as a member is refused, and how to make the release one flat
/// octopus merge.
fn previous_parent_remedy() -> String {
    format!("{FLAT_RELEASE}: merge the members, not the previous release")
}

/// What a published and recorded cut prints, and the exit of its checks
/// and its reap. `last` holds the cut's write, read as soon as the publish
/// was done ([`release::with_last_write_headings`]): the report takes it out
/// where it prints the write's conflicts and repeated headings, so those
/// headings print there once, whatever fails after.
fn report_completed_cut(
    fork: &Fork<'_>,
    opened: &knives::jj::Repo,
    cut: &CompletedCut<'_>,
    (bound, last): (Bound<'_>, &mut Option<release::ReportedWrite>),
) -> anyhow::Result<Exit> {
    let entry = fork.entry;
    let mut post_cut_exit = cut.exit();
    print_previous_release_position(opened, entry);
    println!(
        "  cut {} as {} with {} parent(s), not pushed",
        cut.name,
        cut.created.short(),
        cut.request.parents.len()
    );
    if let Some(written) = last.take() {
        println!(
            "{}",
            release::written_report(&written, cut.name, cut.unions)
        );
    }
    if let Some(first) = cut.request.parents.first() {
        let test_count = release::check_test_count(fork, cut.created, first);
        println!("{}", test_count.render());
        if matches!(test_count, release::TestCountCheck::Dropped { .. }) {
            post_cut_exit = post_cut_exit.worst(Exit::Findings);
        }
    }
    let present: Vec<String> = opened
        .workspaces()?
        .into_iter()
        .map(|(workspace, _)| workspace.to_string())
        .collect();
    // Only a workspace knives made for a branch that is gone everywhere and
    // that no live claim holds is left-behind cruft: any other is someone's.
    let recorded: Vec<String> = Ledger::for_fork(fork)
        .read()?
        .entries
        .into_iter()
        .filter_map(|entry| entry.subject)
        .collect();
    let mut live: Vec<String> = opened
        .bookmark_tips()?
        .into_keys()
        .map(|reference| reference.branch().to_string())
        .collect();
    live.extend(
        opened
            .conflicted_bookmarks()?
            .into_iter()
            .map(|(reference, _)| reference.branch().to_string()),
    );
    // The cut is already published and recorded: a state file that cannot be
    // read names no workspace rather than stopping the reap, and the reap
    // keeps every superseded name then.
    let claims = read_claims(bound);
    match &claims {
        Err(error) => {
            // A `StoreError` printed here, not through main's `error_line`:
            // it quotes the state file's path and serde's reading of it.
            println!(
                "  could not read claims, so no workspace is named for removal: {}",
                problem_human_text(&error.to_string())
            );
        }
        Ok(store) => {
            live.extend(
                store
                    .claims(Some(&fork.upstream))
                    .into_iter()
                    .map(|claim| claim.branch.clone()),
            );
            let orphans = release::workspaces_to_clean(&present, &recorded, &live);
            for line in orphan_workspace_lines(&orphans) {
                println!("{line}");
            }
        }
    }
    let exit = post_cut_exit.worst(reap_after_cut(fork, bound)?);
    if let Some(orphaned) = cut.stated_drop {
        report_stated_drop(fork, orphaned)?;
    }
    Ok(exit)
}

/// What a cut says about the jj workspaces whose branch is gone.
///
/// A workspace name is whatever its creator passed to `jj workspace add
/// --name`, and jj accepts a control character there, so each is escaped.
fn orphan_workspace_lines(orphans: &[String]) -> Vec<String> {
    if orphans.is_empty() {
        return vec!["  no workspace belongs to a branch that no longer exists".to_owned()];
    }
    let names: Vec<String> = orphans.iter().map(|name| inline_human_text(name)).collect();
    vec![
        format!(
            "  {} workspace(s) belong to branches that no longer exist: {}",
            names.len(),
            names.join(", ")
        ),
        "  no bookmark or live claim holds them; remove with `jj workspace forget \
         <name>` once you have checked them"
            .to_owned(),
    ]
}

/// Say what an `--allow-drop` cut dropped, judged after the reap: a commit the
/// cut does not carry is dropped only when it is no longer visible. The keep
/// rule usually keeps the superseded cut they rest on, and with it them.
fn report_stated_drop(fork: &Fork<'_>, orphaned: &OrphanedLineage) -> anyhow::Result<()> {
    let repo = knives::jj::Repo::open(&fork.checkout.path)?;
    let mut dropped = Vec::new();
    let mut still = Vec::new();
    for commit in &orphaned.commits {
        if repo.is_visible(commit)? {
            still.push(commit.short());
        } else {
            dropped.push(commit.short());
        }
    }
    let name = &fork.name;
    if dropped.is_empty() {
        println!(
            "{name}: --allow-drop: nothing dropped: the {} commit(s) the cut does not carry are still visible: {}",
            still.len(),
            still.join(", ")
        );
    } else {
        println!(
            "{name}: --allow-drop: dropped {} commit(s) the cut does not carry: {}",
            dropped.len(),
            dropped.join(", ")
        );
    }
    Ok(())
}

struct OrphanedLineage {
    previous: String,
    commits: Vec<knives::ids::CommitId>,
}

/// Refuse a cut that would strand `orphaned`'s commits unless `allow_drop`
/// names each of them; every commit is asked, so each value that names one
/// counts as used. Where it names each, the line that says so is stated
/// once every gate has asked ([`AllowDrop::settle`]).
fn report_orphaned_cut(
    repo: &RepoName,
    orphaned: &OrphanedLineage,
    allow_drop: &AllowDrop,
) -> Option<Exit> {
    // The previous release is a ref read from the repository.
    let previous = inline_human_text(&orphaned.previous);
    let mut every = true;
    for commit in &orphaned.commits {
        every &= allow_drop.commit(commit);
    }
    if every {
        allow_drop.state([format!(
            "{repo}: --allow-drop: cutting without {} commit(s) reachable only from {previous} \
             or its descendants; what is dropped is said once the cut is done",
            orphaned.commits.len()
        )]);
        return None;
    }
    println!(
        "{repo}: refusing to cut: {} commit(s) are reachable only from \
         {previous} or its descendants and would be dropped:",
        orphaned.commits.len()
    );
    for commit in &orphaned.commits {
        println!("    {}", commit.short());
    }
    println!("  re-run with --allow-drop to state this is intended");
    let names: Vec<String> = orphaned
        .commits
        .iter()
        .map(|commit| commit.short().to_owned())
        .collect();
    println!("{}", drop_flags_line(&names));
    Some(Exit::Incomplete)
}

/// The commits the cut would strand, reachable only from the previous
/// release or its descendants, or `None`.
fn check_orphan_commits_before_cut(
    opened: &knives::jj::Repo,
    fork: &Fork<'_>,
) -> anyhow::Result<Option<OrphanedLineage>> {
    let entry = fork.entry;
    let tips = opened.bookmark_tips()?;
    let Some(previous) = previous_release_for_cut(entry, &tips) else {
        return Ok(None);
    };
    let keep = release::cut_keepers(opened, entry, &tips, &previous.1)?;
    let orphans = release::orphaned_commits(release::OrphanedCommitInput {
        repo_path: &fork.checkout.path,
        previous: &previous.1,
        keep: &keep,
        tips: &tips,
        entry,
    })?;
    if orphans.is_empty() {
        return Ok(None);
    }
    Ok(Some(OrphanedLineage {
        previous: previous.0.to_string(),
        commits: orphans,
    }))
}

/// Refuse a first cut while any branch it would compose carries a merge past
/// the trunk, naming each; `false` when every branch is linear.
fn refuse_stacked_first_cut(
    repo: &RepoName,
    opened: &knives::jj::Repo,
    entry: &knives::config::RepoEntry,
    carried: &[(String, knives::ids::CommitId)],
) -> anyhow::Result<bool> {
    let stacked = stacked_branches(opened, entry, carried)?;
    for detail in &stacked {
        println!("{repo}: {detail}; rebase it off the trunk before cutting");
    }
    Ok(!stacked.is_empty())
}

/// What each branch of `carried` whose history carries a merge past the
/// trunk is told ([`knives::release_model::stacked_history`]), escaped for a
/// terminal: the detail names the branch and the release refs it stacks on.
/// A flat release composes none.
fn stacked_branches(
    opened: &knives::jj::Repo,
    entry: &knives::config::RepoEntry,
    carried: &[(String, knives::ids::CommitId)],
) -> anyhow::Result<Vec<String>> {
    let trunks = trunk_positions(opened, entry)?;
    let releases = knives::release_model::release_refs_by_commit(
        &opened.bookmark_tips()?,
        &entry.release_scheme(),
        entry.publish_remote(),
    );
    let context = StackedHistoryContext {
        repo: opened,
        trunks: &trunks,
        releases: &releases,
        carried: &[],
        written: &std::collections::BTreeSet::new(),
        replaced: None,
    };
    let mut stacked = Vec::new();
    for (branch, tip) in carried {
        if let Some(finding) = knives::release_model::stacked_history(context, branch, tip)? {
            stacked.push(inline_human_text(&finding.detail));
        }
    }
    Ok(stacked)
}

/// Reap superseded dated cuts now that a newer one exists, keeping each name
/// a release claim holds ([`reap`]).
///
/// Under `Fixed` the enumeration is empty by construction (no dated names), so
/// this is a no-op there. Opens the repository again deliberately: the caller's
/// handle predates the cut and reads stale tips, under which the superseded cut
/// is still the newest dated name and nothing is reaped at all.
fn reap_after_cut(fork: &Fork<'_>, bound: Bound<'_>) -> anyhow::Result<Exit> {
    let reaped = reap(fork, bound)?;
    print_reap(&fork.name, &reaped);
    Ok(reap_exit(&reaped.report))
}

/// This machine's state file, read for its claims as the cut and the reap
/// read it: with the registry's former names, and no fork's ledger.
fn read_claims(bound: Bound<'_>) -> Result<knives::store::Store, knives::store::StoreError> {
    knives::store::Store::open(
        knives::store::default_state_path(),
        &bound.registry.former_names(),
        &[],
    )
}

/// The release claims of `fork` in the state file `read` holds: each claim
/// of a name that is a release under the fork's scheme, with its owner, and
/// each name of `busy`, a `start` or `finish` of which holds its lock now;
/// or why the file could not be read ([`release::reap_superseded_held`]).
fn release_claims(
    fork: &Fork<'_>,
    read: &Result<knives::store::Store, knives::store::StoreError>,
    busy: Vec<String>,
) -> release::ReleaseClaims {
    let store = match read {
        Ok(store) => store,
        Err(error) => return release::ReleaseClaims::Unreadable(error.to_string()),
    };
    let scheme = fork.entry.release_scheme();
    release::ReleaseClaims::Read(
        store
            .claims(Some(&fork.upstream))
            .into_iter()
            .filter(|claim| {
                knives::ids::is_release_name(&BranchName::new(claim.branch.as_str()), &scheme)
            })
            .map(|claim| release::HeldRelease {
                name: claim.branch.clone(),
                holder: Some(claim.owner.clone()),
            })
            .chain(
                busy.into_iter()
                    .map(|name| release::HeldRelease { name, holder: None }),
            )
            .collect(),
    )
}

/// The lock of each release name `opened` holds a ref of, tried under the
/// fork's lock the reap holds, which waits for none of them: the locks it
/// took, held until the reap is done, and the names a `start` or `finish`
/// holds now, which the reap keeps.
///
/// A release claim is taken and released by a `start` or `finish` of its
/// name under that name's lock, not the fork's ([`BranchLock`]), so this is
/// what keeps a claim from being taken between the reap's read of the
/// claims and its forget of the name.
fn lock_release_names(
    fork: &Fork<'_>,
    opened: &knives::jj::Repo,
) -> anyhow::Result<(Vec<BranchLock>, Vec<String>)> {
    let scheme = fork.entry.dated_scheme();
    let names: std::collections::BTreeSet<String> = opened
        .bookmark_tips()?
        .into_keys()
        .map(|reference| reference.branch().as_str().to_owned())
        .filter(|name| knives::ids::is_release_name(&BranchName::new(name.as_str()), &scheme))
        .collect();
    let (mut held, mut busy) = (Vec::new(), Vec::new());
    for name in names {
        match BranchLock::try_acquire(&fork.upstream, &BranchName::new(name.as_str()))? {
            Some(lock) => held.push(lock),
            None => busy.push(name),
        }
    }
    Ok((held, busy))
}

/// Abandon the earlier writes of each name the reap just forgot — commits the
/// ledger records knives writing under it, and their visible rewrites — that
/// are visible heads nothing rests on: a replaced commit once kept for a
/// working copy that has since moved on would otherwise stay an anonymous head
/// for good. Returns each abandoned commit with its name, each head those
/// abandons exposed and hid with its name, and a note for each name whose
/// cleanup failed: the reap itself is already committed, so its report must
/// still reach the operator.
fn abandon_reaped_writes(
    fork: &Fork<'_>,
    report: &knives::commands::release::ReapReport,
    ledger: &[knives::ledger::Entry],
) -> ReapedWrites {
    let names: Vec<&str> = report
        .reaped
        .iter()
        .chain(report.forgotten_only.iter().map(|(name, _)| name))
        .map(String::as_str)
        .collect();
    let mut done = ReapedWrites::default();
    if names.is_empty() {
        return done;
    }
    let reopened = match knives::jj::Repo::open(&fork.checkout.path) {
        Ok(reopened) => reopened,
        Err(error) => {
            done.notes
                .push(format!("earlier writes not cleaned up: {error}"));
            return done;
        }
    };
    // The live cut's conflicts stop the hiding: its superseded cuts are then
    // the record of their last resolution.
    let live = reopened.bookmark_tips().ok().and_then(|tips| {
        release::live_dated_release(
            &tips,
            &fork.entry.dated_scheme(),
            fork.entry.publish_remote(),
        )
    });
    for name in names {
        let abandoned = release::earlier_writes(&reopened, ledger, name).and_then(|earlier| {
            knives::jj::abandon_unheld_writes(
                &fork.checkout.path,
                &earlier,
                live.as_ref().map(|(_, commit)| commit),
                &format!("knives: {name}: abandon earlier writes nothing rests on"),
            )
        });
        match abandoned {
            Ok(abandoned) => {
                done.abandoned.extend(
                    abandoned
                        .abandoned
                        .into_iter()
                        .map(|commit| (name.to_owned(), commit)),
                );
                done.hidden.extend(
                    abandoned
                        .hidden
                        .into_iter()
                        .map(|head| (name.to_owned(), head)),
                );
            }
            Err(error) => done
                .notes
                .push(format!("{name}: earlier writes not cleaned up: {error}")),
        }
    }
    done
}

/// What [`abandon_reaped_writes`] did, each commit with the name it was a
/// write of, and the notes of each name whose cleanup failed.
#[derive(Default)]
struct ReapedWrites {
    abandoned: Vec<(String, knives::ids::CommitId)>,
    hidden: Vec<(String, knives::jj::HiddenHead)>,
    notes: Vec<String>,
}

/// Reap superseded dated cuts on demand, in the chosen output, keeping each
/// name a release claim in this machine's state file holds.
pub(crate) fn run_reap(
    fork: &Fork<'_>,
    output: knives::cli::Output,
    bound: Bound<'_>,
) -> anyhow::Result<Exit> {
    let reaped = reap(fork, bound)?;
    if let Some(payload) = knives::cli::machine_payload(output, &ReapPayload::of(fork, &reaped))? {
        println!("{payload}");
    } else {
        print_reap(&fork.name, &reaped);
    }
    Ok(reap_exit(&reaped.report))
}

/// What one reap did: the report, the earlier writes it abandoned after, and
/// every head its abandons exposed and hid, each with its name.
struct Reaped {
    report: knives::commands::release::ReapReport,
    abandoned_earlier: Vec<(String, knives::ids::CommitId)>,
    hidden: Vec<(String, knives::jj::HiddenHead)>,
}

/// The reap both callers run, on the repository as it is now. The ledger's
/// earlier writes of each name count for the keep rule and are cleaned up
/// after it, and a name a release claim holds is kept: the claims are read
/// once the lock of each release name is taken, or kept as busy
/// ([`lock_release_names`]).
fn reap(fork: &Fork<'_>, bound: Bound<'_>) -> anyhow::Result<Reaped> {
    let path = &fork.checkout.path;
    let (scheme, publish_remote) = (fork.entry.dated_scheme(), fork.entry.publish_remote());
    let opened = knives::jj::Repo::open(path)?;
    let (_names, busy) = lock_release_names(fork, &opened)?;
    let claims = release_claims(fork, &read_claims(bound), busy);
    let ledger = Ledger::for_fork(fork).read()?.entries;
    let mut report =
        release::reap_superseded_held(&opened, &scheme, publish_remote, &ledger, &claims)?;
    let cleaned = abandon_reaped_writes(fork, &report, &ledger);
    report.notes.extend(cleaned.notes);
    // The reap's own abandons hid what they exposed in one operation over
    // every reaped name, so those heads are named with all of them.
    let reaped_names = report.reaped.join(", ");
    let mut hidden: Vec<(String, knives::jj::HiddenHead)> = std::mem::take(&mut report.hidden)
        .into_iter()
        .map(|head| (reaped_names.clone(), head))
        .collect();
    hidden.extend(cleaned.hidden);
    Ok(Reaped {
        report,
        abandoned_earlier: cleaned.abandoned,
        hidden,
    })
}

/// A reap in its machine encoding: the same facts as the prose, by field.
#[derive(serde::Serialize)]
struct ReapPayload {
    repo: String,
    /// Names whose refs were forgotten and commits abandoned.
    reaped: Vec<String>,
    /// Names whose refs were forgotten while a pin kept the commit.
    forgotten_only: Vec<NamedReason>,
    /// Names left untouched, with why.
    kept: Vec<NamedReason>,
    /// Abandons that failed for a reason other than a pin, and failed cleanups
    /// of a reaped name's earlier writes.
    notes: Vec<String>,
    /// Earlier writes of a reaped name abandoned because nothing rests on them.
    abandoned_earlier: Vec<AbandonedWrite>,
    /// Heads the reap's abandons exposed and hid in the same operation: an
    /// earlier write of a reaped name, or a commit a visible rewrite
    /// supersedes.
    hidden: Vec<HiddenWrite>,
}

#[derive(serde::Serialize)]
struct NamedReason {
    name: String,
    reason: String,
}

#[derive(serde::Serialize)]
struct AbandonedWrite {
    name: String,
    commit: String,
}

#[derive(serde::Serialize)]
struct HiddenWrite {
    name: String,
    commit: String,
    /// The visible commit that rewrote it; absent for an earlier write.
    #[serde(skip_serializing_if = "Option::is_none")]
    superseded_by: Option<String>,
}

impl ReapPayload {
    fn of(fork: &Fork<'_>, reaped: &Reaped) -> Self {
        let named = |pairs: &[(String, String)]| -> Vec<NamedReason> {
            pairs
                .iter()
                .map(|(name, reason)| NamedReason {
                    name: name.clone(),
                    reason: reason.clone(),
                })
                .collect()
        };
        Self {
            repo: fork.name.to_string(),
            reaped: reaped.report.reaped.clone(),
            forgotten_only: named(&reaped.report.forgotten_only),
            kept: named(&reaped.report.kept),
            notes: reaped.report.notes.clone(),
            abandoned_earlier: reaped
                .abandoned_earlier
                .iter()
                .map(|(name, commit)| AbandonedWrite {
                    name: name.clone(),
                    commit: commit.as_str().to_owned(),
                })
                .collect(),
            hidden: reaped
                .hidden
                .iter()
                .map(|(name, head)| HiddenWrite {
                    name: name.clone(),
                    commit: head.commit.as_str().to_owned(),
                    superseded_by: head.superseded_by.as_ref().map(|by| by.as_str().to_owned()),
                })
                .collect(),
        }
    }
}

/// Return a finding when reaping leaves a cut behind because something rests
/// on it — someone's stacked work, or a workspace's working copy — or a live
/// release claim holds its name, or the claims could not be read, or the
/// reap could not finish. A commit kept because a tag or another bookmark
/// still pins it is none of these: every ref knives owns is gone and the
/// commit stays on purpose, so there is nothing to act on, and a cut whose
/// reap met one must not exit non-zero for as long as the pin exists.
/// Neither is a cut kept only for what its own name published on it:
/// consumers were given that, and the newer cut redoes it.
fn reap_exit(report: &knives::commands::release::ReapReport) -> Exit {
    let acted_on = report
        .kept
        .iter()
        .any(|(name, _)| !report.kept_published.contains(name));
    if !acted_on && report.notes.is_empty() {
        Exit::Ok
    } else {
        Exit::Findings
    }
}

fn print_reap(repo: &RepoName, reaped: &Reaped) {
    for line in reap_lines(repo, &reaped.report) {
        println!("{line}");
    }
    for (name, commit) in &reaped.abandoned_earlier {
        super::release_edit::report_abandoned_earlier(repo, name, std::slice::from_ref(commit));
    }
    for (name, head) in &reaped.hidden {
        report_hidden(repo, name, std::slice::from_ref(head));
    }
}

/// The lines a reap reports. Each name is a release ref read from the
/// repository; a reason names the bookmarks, tags and jj workspaces that keep
/// a cut (`what_rests_on`), and a note quotes jj's error. The machine payload
/// keeps all of it raw.
fn reap_lines(repo: &RepoName, report: &knives::commands::release::ReapReport) -> Vec<String> {
    let mut lines = Vec::new();
    if report.reaped.is_empty() && report.forgotten_only.is_empty() && report.kept.is_empty() {
        lines.push(format!("{repo}: nothing to reap"));
    }
    for name in &report.reaped {
        lines.push(format!(
            "{repo}: reaped {} (refs forgotten everywhere, commit abandoned; remote untouched)",
            inline_human_text(name)
        ));
    }
    for (name, why) in &report.forgotten_only {
        lines.push(format!(
            "{repo}: reaped {} (refs forgotten everywhere; commit kept, {})",
            inline_human_text(name),
            inline_human_text(why)
        ));
    }
    for (name, reason) in &report.kept {
        lines.push(format!(
            "{repo}: kept {}: {}",
            inline_human_text(name),
            inline_human_text(reason)
        ));
    }
    for note in &report.notes {
        lines.push(format!("{repo}: ! {}", problem_human_text(note)));
    }
    lines
}

fn print_previous_release_position(opened: &knives::jj::Repo, entry: &knives::config::RepoEntry) {
    if let Some((reference, commit)) = release::previous_position(opened, entry) {
        println!(
            "  previous release position: {reference} at {}",
            commit.short()
        );
    } else if matches!(entry.release_scheme(), ReleaseScheme::Fixed(_)) {
        println!("  no previous release position: this is the first cut of the fixed branch");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use knives::commands::release::{
        AbsentAdopt, CompositionCheck, FixReference, HeldFile, LackedFix, ReapReport,
        RecordedMember,
    };
    use knives::ids::CommitId;

    /// ESC opens a C0 sequence, U+009B is the C1 CSI; neither may reach a
    /// terminal.
    const HOSTILE: &str = "x\u{1b}]0;pwned\u{7}\u{9b}2J";
    const ESCAPED: &str = "x\u{fffd}]0;pwned\u{fffd}\u{fffd}2J";

    /// The closing line of a refusal's `lines`: the line before the last,
    /// which gives the `--allow-drop` of each drop ([`drop_flags_line`]).
    fn closing(lines: &[String]) -> Option<&String> {
        let (flags, rest) = lines.split_last()?;
        assert!(flags.starts_with("  name each drop: "), "{lines:?}");
        rest.last()
    }

    fn assert_escaped(lines: &[String]) {
        for line in lines {
            assert!(!line.chars().any(char::is_control), "{line:?}");
        }
    }

    /// Remotes read already: origin, which has no branch or tag at any
    /// commit.
    fn no_remote() -> Remotes<'static> {
        Remotes::read_as(Advertised {
            refs: vec![("origin", BTreeMap::new())],
            unread: Vec::new(),
        })
    }

    /// Remotes read already, where origin has `reference` at `commit`.
    fn origin_has(reference: &str, commit: &str) -> Remotes<'static> {
        Remotes::read_as(Advertised {
            refs: vec![(
                "origin",
                BTreeMap::from([(reference.to_owned(), CommitId::new(commit))]),
            )],
            unread: Vec::new(),
        })
    }

    /// Each record's name is a ledger entry's subject and its commit the
    /// entry's first evidence string: a pulled peer ledger writes both.
    fn hostile_recorded_writes() -> (RecordedCut, RecordedCut) {
        let cut = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: format!("release/{HOSTILE}"),
            commit: CommitId::new(HOSTILE),
            members: vec![CommitId::new(HOSTILE), CommitId::new("aaaa")],
            parents: Vec::new(),
            predecessor: None,
        };
        let write = RecordedCut {
            kind: RecordedWriteKind::Edit,
            name: format!("release/{HOSTILE}.2"),
            members: vec![CommitId::new(HOSTILE), CommitId::new("abab")],
            ..cut.clone()
        };
        (cut, write)
    }

    fn attribution_writes() -> (RecordedCut, RecordedCut) {
        let previous = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: "release/previous".to_owned(),
            commit: CommitId::new("1111"),
            members: vec![CommitId::new("aaaa"), CommitId::new("bbbb")],
            parents: Vec::new(),
            predecessor: None,
        };
        let newest = RecordedCut {
            kind: RecordedWriteKind::Edit,
            name: "release/newest".to_owned(),
            commit: CommitId::new("2222"),
            members: vec![CommitId::new("bbbb"), CommitId::new("cccc")],
            parents: Vec::new(),
            predecessor: None,
        };
        (previous, newest)
    }

    fn attribution_held<'a>(
        (previous, newest): (&'a RecordedCut, &'a RecordedCut),
        record: Option<(&'a str, &'a CommitId)>,
        with_other: bool,
    ) -> HeldRecords<'a> {
        let (first, other) = if record.is_some() {
            (
                HeldRecord::NewestWrite(newest),
                HeldRecord::PreviousCut(previous),
            )
        } else {
            (
                HeldRecord::PreviousCut(previous),
                HeldRecord::NewestWrite(newest),
            )
        };
        HeldRecords {
            first,
            other: with_other.then_some(other),
            record,
            past: None,
            committed: None,
            imported: false,
        }
    }

    fn attribution_member(commit: &str) -> RecordedMember {
        RecordedMember {
            commit: CommitId::new(commit),
            name: if commit == "dddd" {
                format!("feat/{HOSTILE}@{commit}")
            } else {
                format!("feat/member@{commit}")
            },
        }
    }

    #[derive(Clone, Copy)]
    struct AttributionExpectation {
        recorded_by: &'static str,
        holds: &'static str,
        clause: &'static str,
    }

    fn attribution_expectations(record: bool, with_other: bool) -> [AttributionExpectation; 4] {
        let previous = AttributionExpectation {
            recorded_by: "the previous cut release/previous",
            holds: "the previous cut release/previous recorded",
            clause: if record {
                "dropped from previous cut release/previous"
            } else {
                "dropped"
            },
        };
        let newest = AttributionExpectation {
            recorded_by: "the release/newest's newest recorded write (an edit)",
            holds: if record {
                "of release/newest, the newest release that the ledger records in the series"
            } else {
                "which release/newest's newest recorded write (an edit) holds"
            },
            clause: if record {
                "dropped"
            } else {
                "dropped from release/newest's newest recorded write (an edit)"
            },
        };
        let earlier = AttributionExpectation {
            recorded_by: "an earlier recorded write",
            holds: "from earlier recorded write(s)",
            clause: "dropped from earlier recorded write(s)",
        };
        if record {
            [
                if with_other { previous } else { earlier },
                newest,
                newest,
                earlier,
            ]
        } else {
            [
                previous,
                previous,
                if with_other { newest } else { earlier },
                earlier,
            ]
        }
    }

    fn attribution_refusal(held: HeldRecords<'_>, check: &CompositionCheck) -> Vec<String> {
        let on_drop = if held.record.is_some() {
            DropDisposition::RefuseRecordingNothing
        } else {
            DropDisposition::RefuseDiscardingCandidate
        };
        let lines =
            uncarried_cut_lines(&RepoName::new("demo"), held, check, (on_drop, &no_remote()));
        assert_escaped(&lines);
        lines
    }

    fn assert_attributed_drop(
        held: HeldRecords<'_>,
        member: RecordedMember,
        expected: AttributionExpectation,
    ) {
        let shown = inline_human_text(&member.name);
        let flags = vec![member.commit.as_str().to_owned()];
        let check = CompositionCheck {
            dropped: vec![member],
            ..CompositionCheck::default()
        };
        let refused = attribution_refusal(held, &check);
        let (refusing, doing, restated) = if held.record.is_some() {
            (
                "demo: refusing to record release/next at ffff: it",
                "recording release/next at ffff",
                "release/newest's newest recorded write (an edit) holds 2 member(s)",
            )
        } else {
            (
                "demo: refusing to cut: this cut",
                "cutting",
                "previous cut release/previous recorded 2 member(s)",
            )
        };
        let heading = if held.record.is_none() && expected.clause == "dropped" {
            "demo: refusing to cut: the previous cut release/previous recorded 1 member(s) \
             this cut does not carry:"
                .to_owned()
        } else {
            format!("{refusing} does not carry 1 member(s) {}:", expected.holds)
        };
        assert_eq!(refused.first(), Some(&heading));
        assert!(refused.contains(&format!("    {shown}")), "{refused:?}");
        assert_eq!(
            refused.last(),
            Some(&format!(
                "  name each drop: --allow-drop {}",
                flags.join(" ")
            ))
        );
        let allowed = uncarried_cut_lines(
            &RepoName::new("demo"),
            held,
            &check,
            (DropDisposition::Allowed, &no_remote()),
        );
        assert_escaped(&allowed);
        assert_eq!(
            allowed,
            [format!(
                "demo: --allow-drop: {doing} without 1 member(s) {}: {shown}",
                expected.holds
            )]
        );
        assert_eq!(
            restated_delta(Some(held), &check),
            format!(
                "; {restated}; {}: {}",
                expected.clause,
                check.dropped.first().map_or("", |member| &member.name)
            )
        );
        assert!(!AllowDrop::new(Vec::new(), Some("reviewed".to_owned())).names_every(held, &check));
        assert!(AllowDrop::new(flags, None).names_every(held, &check));
    }

    fn assert_mixed_attribution(held: HeldRecords<'_>) {
        let check = CompositionCheck {
            dropped: ["aaaa", "bbbb", "cccc", "dddd"]
                .into_iter()
                .map(attribution_member)
                .collect(),
            ..CompositionCheck::default()
        };
        let (first, other) = if held.record.is_some() {
            (
                "feat/member@bbbb, feat/member@cccc",
                "previous cut release/previous: feat/member@aaaa",
            )
        } else {
            (
                "feat/member@aaaa, feat/member@bbbb",
                "release/newest's newest recorded write (an edit): feat/member@cccc",
            )
        };
        let delta = restated_delta(Some(held), &check);
        assert!(
            delta.ends_with(&format!(
                "; dropped: {first}; dropped from {other}; \
                 dropped from earlier recorded write(s): feat/{HOSTILE}@dddd"
            )),
            "{delta:?}"
        );
        let lines = attribution_refusal(held, &check);
        assert_eq!(
            lines.last().map(String::as_str),
            Some(
                "  name each drop: --allow-drop aaaa --allow-drop bbbb --allow-drop cccc \
                 --allow-drop dddd"
            )
        );
        for omitted in ["aaaa", "bbbb", "cccc", "dddd"] {
            let flags = ["aaaa", "bbbb", "cccc", "dddd"]
                .into_iter()
                .filter(|commit| *commit != omitted)
                .map(str::to_owned)
                .collect();
            assert!(!AllowDrop::new(flags, None).names_every(held, &check));
        }
    }

    #[test]
    fn intermediate_obligations_keep_their_source_in_drop_reports_and_records() {
        let (previous, newest) = attribution_writes();
        let at = CommitId::new("ffff");
        for record in [false, true] {
            for with_other in [false, true] {
                let held = attribution_held(
                    (&previous, &newest),
                    record.then_some(("release/next", &at)),
                    with_other,
                );
                for (commit, expected) in ["aaaa", "bbbb", "cccc", "dddd"]
                    .into_iter()
                    .zip(attribution_expectations(record, with_other))
                {
                    assert_attributed_drop(held, attribution_member(commit), expected);
                }
                if with_other {
                    assert_mixed_attribution(held);
                }
            }
        }
    }

    #[test]
    fn intermediate_obligations_keep_their_source_when_carry_is_inconclusive() {
        let (previous, newest) = attribution_writes();
        let at = CommitId::new("ffff");
        let check = CompositionCheck {
            inconclusive: ["aaaa", "bbbb", "cccc", "dddd"]
                .into_iter()
                .map(attribution_member)
                .collect(),
            ..CompositionCheck::default()
        };
        for record in [false, true] {
            for with_other in [false, true] {
                let held = attribution_held(
                    (&previous, &newest),
                    record.then_some(("release/next", &at)),
                    with_other,
                );
                let lines = attribution_refusal(held, &check);
                let expected: Vec<String> = check
                    .inconclusive
                    .iter()
                    .zip(attribution_expectations(record, with_other))
                    .map(|(member, source)| {
                        format!(
                            "  {}: recorded by {}; carry check inconclusive ({})",
                            inline_human_text(&member.name),
                            source.recorded_by,
                            release::INCONCLUSIVE_WHY
                        )
                    })
                    .collect();
                assert_eq!(lines, expected);
                assert!(restated_delta(Some(held), &check).ends_with(&format!(
                    "; all carried; unverified: feat/member@aaaa, feat/member@bbbb, \
                     feat/member@cccc, feat/{HOSTILE}@dddd"
                )));
                assert!(AllowDrop::new(Vec::new(), None).names_every(held, &check));
            }
        }
    }

    fn earlier_drop_check() -> CompositionCheck {
        CompositionCheck {
            dropped: vec![attribution_member("dddd")],
            ..CompositionCheck::default()
        }
    }

    fn assert_earlier_only_remedies(held: HeldRecords<'_>, published: &CommitId) {
        for past in [None, Some(false), Some(true)] {
            for imported in [false, true] {
                let held = HeldRecords {
                    past: past.map(|held| PublishedPast {
                        remote: "origin",
                        commit: published,
                        held,
                    }),
                    imported,
                    ..held
                };
                let lines = attribution_refusal(held, &earlier_drop_check());
                let remedy = closing(&lines).cloned().unwrap_or_default();
                assert_eq!(
                    remedy,
                    "  the candidate was discarded; `knives release include <branch>` restores \
                     a member from an earlier recorded write, or re-run with --allow-drop to \
                     state the drop is intended"
                );
                assert_eq!(
                    lines.last().map(String::as_str),
                    Some("  name each drop: --allow-drop dddd")
                );
            }
        }
    }

    fn assert_mixed_drop_remedies(held: HeldRecords<'_>, published: &CommitId) {
        let previous = CompositionCheck {
            dropped: vec![attribution_member("dddd"), attribution_member("aaaa")],
            ..CompositionCheck::default()
        };
        let newest = CompositionCheck {
            dropped: vec![attribution_member("dddd"), attribution_member("cccc")],
            ..CompositionCheck::default()
        };
        let absent = CompositionCheck {
            absent_write: true,
            ..earlier_drop_check()
        };
        let fixes = CompositionCheck {
            dropped_fixes: vec![held_fix()],
            ..earlier_drop_check()
        };
        for (check, needs_newer, restores_previous) in [
            (previous, false, true),
            (newest, true, false),
            (absent, true, false),
            (fixes, true, false),
        ] {
            for past in [None, Some(false), Some(true)] {
                let held = HeldRecords {
                    past: past.map(|held| PublishedPast {
                        remote: "origin",
                        commit: published,
                        held,
                    }),
                    ..held
                };
                let lines = attribution_refusal(held, &check);
                let remedy = closing(&lines).cloned().unwrap_or_default();
                assert_eq!(remedy.matches("--allow-drop").count(), 1, "{remedy}");
                assert_eq!(
                    remedy.matches("`knives release include <branch>`").count(),
                    1,
                    "{remedy}"
                );
                assert_eq!(
                    remedy.contains("restores a member the previous cut recorded"),
                    restores_previous,
                    "{remedy}"
                );
                assert_eq!(
                    remedy.contains("newest recorded write"),
                    needs_newer,
                    "{remedy}"
                );
                if needs_newer {
                    assert_eq!(
                        remedy.contains("--allow-backwards"),
                        past.is_none(),
                        "{remedy}"
                    );
                }
                if needs_newer && past == Some(true) {
                    let imported = attribution_refusal(
                        HeldRecords {
                            imported: true,
                            ..held
                        },
                        &check,
                    );
                    let remedy = closing(&imported).cloned().unwrap_or_default();
                    assert_eq!(remedy.matches("--allow-drop").count(), 1, "{remedy}");
                }
            }
        }
    }

    fn assert_recorded_earlier_remedies(held: HeldRecords<'_>) {
        let fixes = CompositionCheck {
            dropped_fixes: vec![held_fix()],
            ..earlier_drop_check()
        };
        let absent = CompositionCheck {
            absent_write: true,
            ..earlier_drop_check()
        };
        for (check, carries, flags) in [
            (
                earlier_drop_check(),
                "record a commit that carries each of them",
                "--allow-drop dddd",
            ),
            (
                fixes,
                "record a commit that carries each of them and each fix",
                "--allow-drop dddd --allow-drop fix.txt",
            ),
            (
                absent,
                "record a commit that carries what 2222 carries",
                "--allow-drop dddd --allow-drop 2222",
            ),
        ] {
            let lines = attribution_refusal(held, &check);
            let remedy = closing(&lines).cloned().unwrap_or_default();
            assert!(remedy.contains(carries), "{remedy}");
            assert_eq!(remedy.matches("--allow-drop").count(), 1, "{remedy}");
            assert!(!remedy.contains("jj bookmark set"), "{remedy}");
            assert!(!remedy.contains("knives release include"), "{remedy}");
            assert_eq!(lines.last(), Some(&format!("  name each drop: {flags}")));
            let flags = drop_names(held, &check);
            assert!(AllowDrop::new(flags, None).names_every(held, &check));
        }
    }

    fn assert_held_past_remedy_controls(held: HeldRecords<'_>, published: &CommitId) {
        let newest = CompositionCheck {
            dropped: vec![attribution_member("cccc")],
            ..CompositionCheck::default()
        };
        let fixes = CompositionCheck {
            dropped_fixes: vec![held_fix()],
            ..CompositionCheck::default()
        };
        for check in [newest, fixes] {
            for imported in [false, true] {
                let held = HeldRecords {
                    past: Some(PublishedPast {
                        remote: "origin",
                        commit: published,
                        held: true,
                    }),
                    imported,
                    ..held
                };
                let lines = attribution_refusal(held, &check);
                let remedy = closing(&lines).cloned().unwrap_or_default();
                assert_eq!(remedy.matches("--allow-drop").count(), 1, "{remedy}");
                assert!(!remedy.contains("knives release include"), "{remedy}");
                assert!(!remedy.contains("--allow-backwards"), "{remedy}");
            }
        }
    }

    #[test]
    fn intermediate_obligations_keep_drop_remedies_without_claiming_newest_membership() {
        let (previous, newest) = attribution_writes();
        let at = CommitId::new("ffff");
        let published = CommitId::new("9999");
        for with_other in [false, true] {
            let held = attribution_held((&previous, &newest), None, with_other);
            assert_earlier_only_remedies(held, &published);
            let record = attribution_held(
                (&previous, &newest),
                Some(("release/next", &at)),
                with_other,
            );
            assert_recorded_earlier_remedies(record);
        }
        let held = attribution_held((&previous, &newest), None, true);
        assert_mixed_drop_remedies(held, &published);
        assert_held_past_remedy_controls(held, &published);
        assert_earlier_only_remedies(
            HeldRecords {
                first: HeldRecord::NewestWrite(&newest),
                other: None,
                ..held
            },
            &published,
        );
    }

    #[test]
    fn a_record_with_a_loss_reason_names_the_record_not_a_cut() {
        let (previous, _) = hostile_recorded_writes();
        let commit = CommitId::new("abcdef0123456789");
        let held = HeldRecords {
            first: HeldRecord::PreviousCut(&previous),
            other: None,
            record: Some(("release/2026-08-04", &commit)),
            past: None,
            committed: Some(&commit),
            imported: false,
        };
        let check = CompositionCheck {
            lost: vec![release::LostMember {
                member: RecordedMember {
                    commit: CommitId::new("aaaa"),
                    name: "feat/a".to_owned(),
                },
                reference: None,
                supersession: false,
                lines: Vec::new(),
                word_step_skipped: Vec::new(),
            }],
            undecided_fixes: vec![release::UndecidedFix {
                name: "release/2026-08-03".to_owned(),
                commit: CommitId::new("bbbb"),
                files: vec![release::UndecidedFile {
                    path: "file.txt".to_owned(),
                    why: knives::jj::Undecided::NoCleanOrder(vec!["feat/a".to_owned()]),
                    at_cut: None,
                }],
            }],
            ..CompositionCheck::default()
        };
        let lines = uncarried_cut_lines(
            &RepoName::new("demo"),
            held,
            &check,
            (
                DropDisposition::RefuseRecordingNothingWithLoss,
                &no_remote(),
            ),
        );
        assert!(
            lines
                .first()
                .is_some_and(|line| line.contains("refuses this record")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("refusing to record release/2026-08-04 at abcdef012345")),
            "{lines:?}"
        );
        assert!(
            !lines
                .iter()
                .any(|line| line.contains("re-run with --allow-loss")),
            "{lines:?}"
        );
    }

    /// That the refusal line of `why`, for two members `feat/a` and
    /// `feat/b`, gives `reason` as the cause the reading hit.
    fn assert_undecided_reason(why: &knives::jj::Undecided, reason: &str) {
        let line = undecided_line(
            &RepoName::new("demo"),
            ("notes.txt", "the fix by hand of sami's adopt 089da85e4315"),
            why,
        );
        assert_eq!(
            line,
            format!(
                "demo: notes.txt: {reason}, so knives cannot read whether this release carries \
                 the fix by hand of sami's adopt 089da85e4315: feat/a, feat/b; --allow-drop \
                 does not settle this, since the release may hold that fix"
            )
        );
    }

    fn two_members() -> Vec<String> {
        vec!["feat/a".to_owned(), "feat/b".to_owned()]
    }

    #[test]
    fn an_undecided_fix_names_the_member_base_whose_origins_are_not_proved() {
        use knives::jj::{OriginGap, Undecided, UnprovenOrigin};
        let origin = |base: Option<&str>, gap| {
            Undecided::UnprovenOrigin(
                two_members(),
                UnprovenOrigin {
                    member: "feat/a".to_owned(),
                    base: base.map(CommitId::new),
                    gap,
                },
            )
        };
        let base = Some("34ab001f5330aaaaaaaa");
        let baseline = || CommitId::new("b5b2d8d96885bbbbbbbb");
        let at = || CommitId::new("919c8ff85574cccccccc");
        let lead = "its members' changes conflict in every order, and the cut does not read their \
                    placements, since the origins of their lines are not proved";
        for (why, reason) in [
            (
                origin(base, OriginGap::Automerge),
                "feat/a's base 34ab001f5330 cannot be traced to the adopt's baseline, an \
                 automerge of its parents that no commit holds",
            ),
            (
                origin(base, OriginGap::Rebuilt { write: at() }),
                "feat/a's base 34ab001f5330 cannot be traced to the adopt's baseline, the write \
                 919c8ff85574 rebuilt on its members, which no commit holds",
            ),
            (
                origin(None, OriginGap::NoBaseCommit),
                "feat/a's base is not one commit",
            ),
            (
                origin(
                    base,
                    OriginGap::FileDiffers {
                        baseline: baseline(),
                    },
                ),
                "feat/a's base 34ab001f5330 holds a different file from the adopt's baseline \
                 b5b2d8d96885",
            ),
            (
                origin(
                    base,
                    OriginGap::PathChanges {
                        baseline: baseline(),
                        at: at(),
                    },
                ),
                "feat/a's base 34ab001f5330 comes from the adopt's baseline b5b2d8d96885 \
                 through 919c8ff85574, which holds a different file",
            ),
            (
                origin(
                    base,
                    OriginGap::NotFromBaseline {
                        baseline: baseline(),
                        at: at(),
                    },
                ),
                "feat/a's base 34ab001f5330 comes from 919c8ff85574, which does not descend \
                 from the adopt's baseline b5b2d8d96885",
            ),
            (
                origin(
                    base,
                    OriginGap::NotFromBaseline {
                        baseline: baseline(),
                        at: CommitId::new("0".repeat(40)),
                    },
                ),
                "feat/a's base 34ab001f5330 does not descend from the adopt's baseline \
                 b5b2d8d96885",
            ),
            (
                origin(
                    base,
                    OriginGap::Bound {
                        baseline: baseline(),
                    },
                ),
                "feat/a's base 34ab001f5330 is more than 4096 commits from the adopt's \
                 baseline b5b2d8d96885",
            ),
        ] {
            assert_undecided_reason(&why, &format!("{lead}: {reason}"));
        }
    }

    #[test]
    fn an_undecided_fix_names_differing_placements_the_bound_or_a_conflict() {
        use knives::jj::{Placements, Undecided};
        let lead = "its members' changes conflict in every order, and";
        let placements = |order: &[&str], matched: Option<&[&str]>, exhaustive| {
            let named = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
            Undecided::Placements(
                two_members(),
                Placements {
                    order: named(order),
                    line: 2,
                    placed: Some("y\n".to_owned()),
                    held: Some("x".to_owned()),
                    matched: matched.map(named),
                    exhaustive,
                },
            )
        };
        let differs = "has ‹y› at line 2 where this release has ‹x› with no line ending";
        for (why, reason) in [
            (
                placements(&["feat/a", "feat/b"], Some(&["feat/b", "feat/a"]), true),
                format!(
                    "their placements give different files: one, applying feat/b then feat/a, \
                     gives this release's file, and one, applying feat/a then feat/b, {differs}"
                ),
            ),
            (
                placements(&["feat/a", "feat/b"], Some(&["feat/a", "feat/b"]), true),
                format!(
                    "one order of them, applying feat/a then feat/b, gives two files: one is \
                     this release's, and the other {differs}"
                ),
            ),
            (
                placements(&["feat/a"], None, true),
                format!(
                    "no placement of the fix and their changes gives this release's file: one, \
                     applying feat/a, {differs}"
                ),
            ),
            (
                placements(&["feat/a"], None, false),
                format!(
                    "their placements do not all give this release's file: one, applying feat/a, \
                     {differs}"
                ),
            ),
            (
                Undecided::PlacementBound(two_members(), knives::jj::PlacementLimit::Steps),
                "the cut's proof takes more than the 4096 steps knives reads".to_owned(),
            ),
            (
                Undecided::PlacementBound(two_members(), knives::jj::PlacementLimit::Lines),
                "the cut does not read their placements, since a version of the file it reads has \
                 more than 2048 lines"
                    .to_owned(),
            ),
        ] {
            assert_undecided_reason(&why, &format!("{lead} {reason}"));
        }
        assert_undecided_reason(
            &Undecided::Placements(
                two_members(),
                Placements {
                    order: vec!["feat/a".to_owned()],
                    line: 5,
                    placed: None,
                    held: Some("foreign\n".to_owned()),
                    matched: None,
                    exhaustive: true,
                },
            ),
            &format!(
                "{lead} no placement of the fix and their changes gives this release's file: one, \
                 applying feat/a, has no line 5 where this release has ‹foreign›"
            ),
        );
        assert_undecided_reason(
            &Undecided::NoCleanOrder(two_members()),
            "its members' changes conflict in every order",
        );
    }

    #[test]
    fn an_undecided_files_refusal_names_the_decision_record_that_settles_it() {
        use knives::jj::Undecided;
        let (previous, _) = hostile_recorded_writes();
        let commit = CommitId::new("abcdef0123456789abcdef0123456789abcdef01");
        let held = HeldRecords {
            first: HeldRecord::PreviousCut(&previous),
            other: None,
            record: None,
            past: None,
            committed: Some(&commit),
            imported: false,
        };
        let fixes = |at_cut| {
            vec![release::UndecidedFix {
                name: "integration".to_owned(),
                commit: CommitId::new("bbbb"),
                files: vec![release::UndecidedFile {
                    path: "notes and/file.txt".to_owned(),
                    why: Undecided::NoCleanOrder(vec!["feat/a".to_owned()]),
                    at_cut,
                }],
            }]
        };
        let at_cut = |held: Option<String>, recorded: Vec<String>| {
            Some(release::FileAtCut { held, recorded })
        };
        let decidable = release::DecidableCut {
            release: "integration".to_owned(),
            commit: commit.clone(),
        };
        let repo = RepoName::new("demo");
        let cause = "demo: notes and/file.txt: its members' changes conflict in every order, so \
                     knives cannot read whether this release carries the fix by hand of \
                     integration's adopt bbbb: feat/a; --allow-drop does not settle this, since \
                     the release may hold that fix";
        let remedy = "; once a review rules this file correct, the release owner records that \
                      with `knives release decide integration --at \
                      abcdef0123456789abcdef0123456789abcdef01 --path 'notes and/file.txt' \
                      --evidence <link>`, which decides this file at this commit while it holds \
                      these bytes";

        // A cut that records a commit, which holds the file as one regular
        // file: the cause, then the command, with the cut's full commit and
        // the file filled in.
        let regular = at_cut(Some("bb".repeat(32)), Vec::new());
        let lines = undecided_lines(&repo, held, (&fixes(regular), Some(&decidable)));
        assert_eq!(lines.get(1), Some(&format!("{cause}{remedy}")), "{lines:?}");

        // A record whose SHA-256 is not the file's there: the cause, that the
        // record decides nothing, then the command.
        let unmatched = at_cut(Some("bb".repeat(32)), vec!["aa".repeat(32)]);
        let lines = undecided_lines(&repo, held, (&fixes(unmatched), Some(&decidable)));
        assert_eq!(
            lines.get(1),
            Some(&format!(
                "{cause}; a decision record of integration names notes and/file.txt at \
                 abcdef012345 with sha256 {}, but the file there has sha256 {}, so it decides \
                 nothing{remedy}",
                "aa".repeat(32),
                "bb".repeat(32)
            )),
            "{lines:?}"
        );

        // A file that is not one regular file at the cut's commit, named by a
        // record or not: no record can decide it, so no command that `decide`
        // would refuse.
        let not_regular = format!(
            "{cause}; no decision record can decide it, since the file is not one regular file \
             at abcdef012345"
        );
        for recorded in [Vec::new(), vec!["aa".repeat(32)]] {
            let absent = at_cut(None, recorded);
            let lines = undecided_lines(&repo, held, (&fixes(absent), Some(&decidable)));
            assert_eq!(lines.get(1), Some(&not_regular), "{lines:?}");
        }

        // A candidate, which is no commit yet: no command to fill in.
        let lines = undecided_lines(&repo, held, (&fixes(None), None));
        assert_eq!(
            lines.get(1),
            Some(&format!(
                "{cause}; a decision record (`knives release decide`) decides a file only at a \
                 commit that a cut records, and this cut is no commit yet"
            )),
            "{lines:?}"
        );
    }

    fn assert_loss_hint_names_blocker(check: &CompositionCheck, blocker: &str, summary: &str) {
        let (previous, _) = hostile_recorded_writes();
        let commit = CommitId::new("abcdef0123456789");
        let held = HeldRecords {
            first: HeldRecord::PreviousCut(&previous),
            other: None,
            record: Some(("release/2026-08-04", &commit)),
            past: None,
            committed: Some(&commit),
            imported: false,
        };
        let without = uncarried_cut_lines(
            &RepoName::new("demo"),
            held,
            check,
            (DropDisposition::RefuseRecordingNothing, &no_remote()),
        )
        .join("\n");
        assert!(without.contains(blocker), "{without}");
        assert!(without.contains("re-run with --allow-loss"), "{without}");
        let with = uncarried_cut_lines(
            &RepoName::new("demo"),
            held,
            check,
            (
                DropDisposition::RefuseRecordingNothingWithLoss,
                &no_remote(),
            ),
        )
        .join("\n");
        assert!(with.contains(blocker), "{with}");
        assert!(with.contains(summary), "{with}");
        assert!(!with.contains("re-run with --allow-loss"), "{with}");
        assert!(!with.contains("the undecided fix still refuses"), "{with}");
    }

    fn lost_member() -> release::LostMember {
        release::LostMember {
            member: RecordedMember {
                commit: CommitId::new("aaaa"),
                name: "feat/lost".to_owned(),
            },
            reference: None,
            supersession: false,
            lines: Vec::new(),
            word_step_skipped: Vec::new(),
        }
    }

    /// One member's two losses, merged in each order the gate meets
    /// ([`release::CompositionCheck::add_lost`]). Inside the gate a fix-line
    /// charge, which reads no supersession, comes before the member's own
    /// line read past a write that same-name supersession reached
    /// ([`sort_out_losses`]); a record's audit lost parent, read that way,
    /// comes before the gate's charge ([`recorded_composition_check`]). The
    /// member is named once and keeps its supersession provenance, so its
    /// accepted loss still adds its loss reference.
    #[test]
    fn a_member_lost_by_a_fix_line_and_a_superseded_reading_keeps_its_provenance() {
        let line = |text: &str, fix: Option<release::LostFix>| release::LostLine {
            lost: Lost {
                path: "notes.txt".to_owned(),
                kind: knives::own_lines::LostKind::Added,
                line: Some(1),
                text: Some(text.to_owned()),
                carried_forward: false,
                conflict: None,
            },
            release: None,
            fix,
        };
        let fix_charge = || release::LostMember {
            lines: vec![line(
                "new",
                Some(release::LostFix {
                    name: "release/old".to_owned(),
                    commit: CommitId::new("bbbb"),
                }),
            )],
            ..lost_member()
        };
        let superseded = || release::LostMember {
            supersession: true,
            lines: vec![line("gamma two", None)],
            ..lost_member()
        };
        for (order, first, second) in [
            ("fix charge first", fix_charge(), superseded()),
            ("superseded reading first", superseded(), fix_charge()),
        ] {
            let mut check = CompositionCheck::default();
            check.add_lost(first);
            check.add_lost(second);
            assert_eq!(check.lost.len(), 1, "{order}: {:?}", check.lost);
            for merged in &check.lost {
                assert!(merged.supersession, "{order}: {merged:?}");
                assert_eq!(merged.lines.len(), 2, "{order}: {merged:?}");
            }
        }
    }

    #[test]
    fn unread_evidence_remains_the_blocker_after_a_loss_reason() {
        let (_, write) = hostile_recorded_writes();
        let check = CompositionCheck {
            lost: vec![lost_member()],
            unread: vec![release::UnreadMember {
                member: RecordedMember {
                    commit: CommitId::new("bbbb"),
                    name: "feat/unread".to_owned(),
                },
                release: "release/old".to_owned(),
                write: write.as_write(),
            }],
            ..CompositionCheck::default()
        };
        assert_loss_hint_names_blocker(&check, "feat/unread", "unread member evidence");
    }

    #[test]
    fn unproven_drop_remains_the_blocker_after_a_loss_reason() {
        let (_, write) = hostile_recorded_writes();
        let check = CompositionCheck {
            lost: vec![lost_member()],
            unproven: vec![release::UnprovenDrop {
                member: RecordedMember {
                    commit: CommitId::new("cccc"),
                    name: "feat/unproven".to_owned(),
                },
                release: "release/old".to_owned(),
                write: write.as_write(),
                parent: CommitId::new("dddd"),
            }],
            ..CompositionCheck::default()
        };
        assert_loss_hint_names_blocker(&check, "nothing proves the drop", "unproven member drop");
    }

    #[test]
    fn both_unread_and_unproven_evidence_are_named_after_a_loss_reason() {
        let (_, write) = hostile_recorded_writes();
        let check = CompositionCheck {
            lost: vec![lost_member()],
            unread: vec![release::UnreadMember {
                member: RecordedMember {
                    commit: CommitId::new("bbbb"),
                    name: "feat/unread".to_owned(),
                },
                release: "release/old".to_owned(),
                write: write.as_write(),
            }],
            unproven: vec![release::UnprovenDrop {
                member: RecordedMember {
                    commit: CommitId::new("cccc"),
                    name: "feat/unproven".to_owned(),
                },
                release: "release/old".to_owned(),
                write: write.as_write(),
                parent: CommitId::new("dddd"),
            }],
            ..CompositionCheck::default()
        };
        assert_eq!(
            loss_blocker(&check),
            Some("unread and unproven member evidence")
        );
        assert_loss_hint_names_blocker(
            &check,
            "feat/unread",
            "unread and unproven member evidence",
        );
        assert_eq!(
            loss_blocker(&CompositionCheck {
                lost: vec![lost_member()],
                ..CompositionCheck::default()
            }),
            None
        );
    }

    #[test]
    fn a_recorded_cut_from_the_ledger_reaches_the_terminal_escaped() {
        let (cut, write) = hostile_recorded_writes();
        let repo = RepoName::new("demo");
        let check = CompositionCheck {
            dropped: vec![
                RecordedMember {
                    commit: CommitId::new(HOSTILE),
                    name: format!("{HOSTILE} (not known to this repository)"),
                },
                RecordedMember {
                    commit: CommitId::new("abab"),
                    name: format!("feat/{HOSTILE}@abab"),
                },
            ],
            inconclusive: vec![RecordedMember {
                commit: CommitId::new("aaaa"),
                name: format!("feat/{HOSTILE}@aaaa"),
            }],
            twins: vec![(format!("feat/{HOSTILE}@bbbb"), CommitId::new("cccc"))],
            absent_write: true,
            absent_adopts: vec![AbsentAdopt {
                name: format!("release/{HOSTILE}"),
                commit: CommitId::new(HOSTILE),
            }],
            ..CompositionCheck::default()
        };

        let published = recorded_published_line(
            &repo,
            ("release/2026-11-13", "origin"),
            &CommitId::new("dddd"),
            Some(&cut),
        );
        let mut lines = vec![published.clone()];
        let at = CommitId::new("eeee");
        let cut_first = HeldRecords {
            first: HeldRecord::PreviousCut(&cut),
            other: Some(HeldRecord::NewestWrite(&write)),
            record: None,
            past: None,
            committed: None,
            imported: false,
        };
        let record_first = HeldRecords {
            first: HeldRecord::NewestWrite(&write),
            other: Some(HeldRecord::PreviousCut(&cut)),
            record: Some(("release/2026-11-14", &at)),
            ..cut_first
        };
        let none = no_remote();
        for held in [cut_first, record_first] {
            for on_drop in [
                DropDisposition::Allowed,
                DropDisposition::RefuseDiscardingCandidate,
            ] {
                lines.extend(uncarried_cut_lines(&repo, held, &check, (on_drop, &none)));
            }
        }

        assert_escaped(&lines);
        assert!(
            published.ends_with(&format!(
                "previous recorded cut release/{ESCAPED} was {}",
                ids_prefix(ESCAPED)
            )),
            "{published:?}"
        );
        let text = lines.join("\n");
        let short = ids_prefix(ESCAPED);
        for expected in [
            format!("the previous cut release/{ESCAPED} recorded"),
            format!("which release/{ESCAPED}.2's newest recorded write (an edit) holds"),
            format!("of release/{ESCAPED}.2, the newest release that the ledger records"),
            format!("    {ESCAPED} (not known to this repository)"),
            format!("    feat/{ESCAPED}@abab"),
            format!("feat/{ESCAPED}@aaaa: recorded by the previous cut release/{ESCAPED}"),
            format!("feat/{ESCAPED}@bbbb is carried by cccc"),
            format!(
                "cannot be held against release/{ESCAPED}.2's newest recorded write (an edit) \
                 {short}: this repository does not hold that commit"
            ),
            format!("`jj bookmark set 'release/{ESCAPED}.2' -r '"),
            format!("`knives release adopt 'release/{ESCAPED}.2'` records the commit"),
            format!(
                "the fix by hand of release/{ESCAPED}'s adopt {short} holds nothing here: this \
                 repository does not hold {short}"
            ),
            "name each drop: --allow-drop ".to_owned(),
        ] {
            assert!(text.contains(&expected), "{expected:?} not in {text:?}");
        }
    }

    #[test]
    fn a_lacked_fix_from_the_ledger_reaches_the_terminal_escaped() {
        // Given: a record that lacks a file of the fix by hand of an adopt,
        // whose release and commit, and the newest write's, are a ledger
        // entry's subject and first evidence string, which a pulled peer
        // ledger writes, held against that newest write.
        let write = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: format!("release/{HOSTILE}.2"),
            commit: CommitId::new(HOSTILE),
            members: Vec::new(),
            parents: Vec::new(),
            predecessor: None,
        };
        let check = CompositionCheck {
            dropped_fixes: vec![LackedFix {
                name: format!("release/{HOSTILE}"),
                commit: CommitId::new(HOSTILE),
                files: vec![held_file(
                    &format!("fix{HOSTILE}.txt"),
                    FixReference::Conflicted,
                )],
            }],
            ..CompositionCheck::default()
        };
        let at = CommitId::new("eeee");
        let held = HeldRecords {
            first: HeldRecord::NewestWrite(&write),
            other: None,
            record: Some(("release/2026-11-14", &at)),
            past: None,
            committed: None,
            imported: false,
        };

        // When: the gate says what it found, refused and allowed.
        let repo = RepoName::new("demo");
        let mut lines = uncarried_cut_lines(
            &repo,
            held,
            &check,
            (DropDisposition::RefuseRecordingNothing, &no_remote()),
        );
        lines.extend(uncarried_cut_lines(
            &repo,
            held,
            &check,
            (DropDisposition::Allowed, &no_remote()),
        ));

        // Then: every line is escaped, and names the adopt, the file it
        // lacks and the adopt that keeps the new content.
        assert_escaped(&lines);
        let text = lines.join("\n");
        let short = ids_prefix(ESCAPED);
        for expected in [
            format!(
                "it does not carry the fix by hand of release/{ESCAPED}'s adopt {short}, in 1 \
                 file(s): fix{ESCAPED}.txt"
            ),
            format!(
                "to keep the new content of those files, edit release/{ESCAPED}.2 by hand to hold \
                 it and run `knives release adopt 'release/{ESCAPED}.2'`"
            ),
            "--allow-drop: recording release/2026-11-14 at eeee without the fix by hand".to_owned(),
        ] {
            assert!(text.contains(&expected), "{expected:?} not in {text:?}");
        }
    }

    #[test]
    fn a_lacked_file_with_no_reference_here_names_the_remote_ref_to_fetch_escaped() {
        // Given: a record that lacks a file of the fix by hand of an adopt
        // that has no reference here, as the walk for it stopped at a write
        // that this repository does not hold, whose release and commit are a
        // ledger entry's subject and first evidence string, which a pulled
        // peer ledger writes.
        let write = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: "release/2026-11-13".to_owned(),
            commit: CommitId::new("bbbb"),
            members: Vec::new(),
            parents: Vec::new(),
            predecessor: None,
        };
        let unread = FixReference::Unread {
            name: format!("release/{HOSTILE}.2"),
            commit: CommitId::new(HOSTILE),
        };
        let check = CompositionCheck {
            dropped_fixes: vec![LackedFix {
                name: "release/2026-11-12".to_owned(),
                commit: CommitId::new("aaaa"),
                files: vec![
                    held_file("fix.txt", unread.clone()),
                    held_file("other.txt", unread),
                ],
            }],
            ..CompositionCheck::default()
        };
        let at = CommitId::new("eeee");
        let held = HeldRecords {
            first: HeldRecord::NewestWrite(&write),
            other: None,
            record: Some(("release/2026-11-14", &at)),
            past: None,
            committed: None,
            imported: false,
        };
        let refuse = DropDisposition::RefuseRecordingNothing;

        // When: the gate refuses the record where origin has a branch at
        // that write, a ref that a remote names, and where neither origin
        // nor the publish remote has one.
        let advertised = origin_has(&format!("refs/heads/release/{HOSTILE}.2"), HOSTILE);
        let fetched =
            uncarried_cut_lines(&RepoName::new("demo"), held, &check, (refuse, &advertised));
        let unfetched =
            uncarried_cut_lines(&RepoName::new("demo"), held, &check, (refuse, &no_remote()));

        // Then: where origin has it, the remedy names that remote and ref
        // once, escaped, with the commit and its fetch, then the commit that
        // carries the fix and the adopt that keeps the new content; where no
        // remote has it, no fetch and no commit can meet those files, so the
        // adopt of the new content and `--allow-drop` are the way on.
        assert_escaped(&fetched);
        assert_escaped(&unfetched);
        let keep = "to keep the new content of those files, edit release/2026-11-13 by hand to \
                    hold it and run `knives release adopt release/2026-11-13`";
        assert_eq!(
            closing(&fetched).map(String::as_str),
            Some(
                format!(
                    "  nothing was recorded; fetch origin's refs/heads/release/{ESCAPED}.2, which \
                     holds {}, then record a commit that carries that fix; {keep}, or re-run with \
                     --allow-drop to state the drop is intended",
                    ids_prefix(ESCAPED)
                )
                .as_str()
            )
        );
        assert_eq!(
            closing(&unfetched).map(String::as_str),
            Some(
                format!(
                    "  nothing was recorded; {keep}, or re-run with --allow-drop to state the drop \
                     is intended"
                )
                .as_str()
            )
        );
        assert_eq!(
            fetched.last().map(String::as_str),
            Some("  name each drop: --allow-drop fix.txt --allow-drop other.txt")
        );
    }

    #[test]
    fn a_remote_tag_names_the_commit_it_peels_to_from_a_short_commit() {
        // Given: origin with a tag object `kept` whose peeled commit the
        // ledger gives short, and an empty commit.
        let advertised = Advertised {
            refs: vec![(
                "origin",
                BTreeMap::from([
                    ("refs/tags/kept".to_owned(), CommitId::new("ffff")),
                    (
                        "refs/tags/kept^{}".to_owned(),
                        CommitId::new("0123456789abcdef0123456789abcdef01234567"),
                    ),
                ]),
            )],
            unread: Vec::new(),
        };

        // Then: the short commit is found at the tag, peeled; an empty one
        // names nothing.
        assert_eq!(
            advertised.at(&CommitId::new("0123456789ab")),
            Some(("origin", "refs/tags/kept"))
        );
        assert_eq!(advertised.at(&CommitId::new("")), None);
    }

    /// The fix by hand of `release/2026-11-12`'s adopt `aaaa` at `fix.txt`,
    /// whose reference is the newest write, `bbbb`.
    fn held_fix() -> LackedFix {
        LackedFix {
            name: "release/2026-11-12".to_owned(),
            commit: CommitId::new("aaaa"),
            files: vec![held_file(
                "fix.txt",
                FixReference::Write(CommitId::new("bbbb")),
            )],
        }
    }

    #[test]
    fn a_refusal_over_a_member_and_a_fix_moves_before_it_includes_and_names_each_drop() {
        // Given: the newest write, `release/2026-11-13`'s cut `bbbb`, which
        // records the member `feat/alpha@abab`; the previous cut,
        // `release/2026-11-10`'s `cccc`, which records `feat/alpha@cdcd`;
        // and the fix by hand of an adopt at a file whose reference is the
        // newest write.
        let write = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: "release/2026-11-13".to_owned(),
            commit: CommitId::new("bbbb"),
            members: vec![CommitId::new("abab")],
            parents: Vec::new(),
            predecessor: None,
        };
        let previous = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: "release/2026-11-10".to_owned(),
            commit: CommitId::new("cccc"),
            members: vec![CommitId::new("cdcd")],
            parents: Vec::new(),
            predecessor: None,
        };
        let at = CommitId::new("eeee");
        let record = HeldRecords {
            first: HeldRecord::NewestWrite(&write),
            other: None,
            record: Some(("release/2026-11-14", &at)),
            past: None,
            committed: None,
            imported: false,
        };
        let cut = HeldRecords {
            record: None,
            ..record
        };
        let after_cut = HeldRecords {
            first: HeldRecord::PreviousCut(&previous),
            other: Some(HeldRecord::NewestWrite(&write)),
            ..cut
        };
        let lacking = |member: &str| CompositionCheck {
            dropped: vec![RecordedMember {
                commit: CommitId::new(member),
                name: format!("feat/alpha@{member}"),
            }],
            dropped_fixes: vec![held_fix()],
            ..CompositionCheck::default()
        };
        let repo = RepoName::new("demo");
        let none = no_remote();
        let refuse = |held: HeldRecords<'_>, check: &CompositionCheck| {
            let on_drop = if held.record.is_some() {
                DropDisposition::RefuseRecordingNothing
            } else {
                DropDisposition::RefuseDiscardingCandidate
            };
            let lines = uncarried_cut_lines(&repo, held, check, (on_drop, &none));
            assert_escaped(&lines);
            (closing(&lines).cloned(), lines.last().cloned())
        };

        // When: the gate refuses a record and a cut that lack the member of
        // the newest write and the fix, and a cut that lacks the member of
        // the previous cut and the fix.
        let got = [
            refuse(record, &lacking("abab")),
            refuse(cut, &lacking("abab")),
            refuse(after_cut, &lacking("cdcd")),
        ];

        // Then: `include` follows the move, and the line after the remedy
        // gives the `--allow-drop` of the member and of the fix's file.
        let allow = "or re-run with --allow-drop to state the drop is intended";
        let moved = "move release/2026-11-13 to bbbb, its newest recorded write: `jj bookmark set \
                     release/2026-11-13 -r bbbb --allow-backwards`";
        let include = "`knives release include <branch>` restores a member the previous cut \
                       recorded";
        let keep = "to keep the new content of those files, edit release/2026-11-13 by hand to \
                    hold it and run `knives release adopt release/2026-11-13`";
        let (recorded, discarded) = ("  nothing was recorded", "  the candidate was discarded");
        let flags = |member: &str| {
            Some(format!(
                "  name each drop: --allow-drop {member} --allow-drop fix.txt"
            ))
        };
        let wanted = [
            (
                Some(format!(
                    "{recorded}; record a commit that carries each of them and each fix; {keep}, \
                     {allow}"
                )),
                flags("abab"),
            ),
            (
                Some(format!(
                    "{discarded}; run `knives sync`, then {moved}; {keep}, {allow}"
                )),
                flags("abab"),
            ),
            (
                Some(format!(
                    "{discarded}; run `knives sync`, then {moved}; {include}; {keep}, {allow}"
                )),
                flags("cdcd"),
            ),
        ];
        assert_eq!(got, wanted);
    }

    #[test]
    fn a_refused_cut_moves_to_the_newest_write_before_it_includes_a_member_of_the_previous_cut() {
        // Given: the previous cut of `release/2026-08-04`, `dddd`, which
        // records `feat/gamma`; that release's newest recorded write, the
        // edit `eeee`, which holds `feat/beta` too; and a cut that lacks
        // both members. The release here is older than the edit, as on a
        // machine that has not fetched it.
        let (gamma, beta) = (CommitId::new("cccc"), CommitId::new("bbbb"));
        let cut = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: "release/2026-08-04".to_owned(),
            commit: CommitId::new("dddd"),
            members: vec![gamma.clone()],
            parents: Vec::new(),
            predecessor: None,
        };
        let write = RecordedCut {
            kind: RecordedWriteKind::Edit,
            name: "release/2026-08-04".to_owned(),
            commit: CommitId::new("eeee"),
            members: vec![gamma.clone(), beta.clone()],
            parents: Vec::new(),
            predecessor: None,
        };
        let check = CompositionCheck {
            dropped: vec![
                RecordedMember {
                    commit: gamma,
                    name: "feat/gamma@cccc".to_owned(),
                },
                RecordedMember {
                    commit: beta,
                    name: "feat/beta@bbbb".to_owned(),
                },
            ],
            ..CompositionCheck::default()
        };
        let held = HeldRecords {
            first: HeldRecord::PreviousCut(&cut),
            other: Some(HeldRecord::NewestWrite(&write)),
            record: None,
            past: None,
            committed: None,
            imported: false,
        };

        // When: the gate refuses the cut.
        let lines = uncarried_cut_lines(
            &RepoName::new("demo"),
            held,
            &check,
            (DropDisposition::RefuseDiscardingCandidate, &no_remote()),
        );

        // Then: its remedy moves the release to the newest write first, and
        // `include` restores the previous cut's member after that. An
        // `include` on the older release here is not refused: it matches an
        // older recorded write, so it would write a second write beside the
        // edit, divergent from it, which the move would then leave behind.
        assert_eq!(
            closing(&lines).map(String::as_str),
            Some(
                "  the candidate was discarded; run `knives sync`, then move release/2026-08-04 \
                 to eeee, its newest recorded write: `jj bookmark set release/2026-08-04 -r eeee \
                 --allow-backwards`; `knives release include <branch>` restores a member the \
                 previous cut recorded, or re-run with --allow-drop to state the drop is intended"
            )
        );
    }

    #[test]
    fn a_refused_cut_names_the_adopt_that_takes_the_moves_place_before_it_includes_a_member() {
        // Given: the previous cut of `release/2026-08-04`, `dddd`, which
        // records `feat/gamma`; that release's newest recorded write, the
        // edit `eeee`, which this repository does not hold; and a cut that
        // lacks `feat/gamma`.
        let gamma = CommitId::new("cccc");
        let cut = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: "release/2026-08-04".to_owned(),
            commit: CommitId::new("dddd"),
            members: vec![gamma.clone()],
            parents: Vec::new(),
            predecessor: None,
        };
        let write = RecordedCut {
            kind: RecordedWriteKind::Edit,
            name: "release/2026-08-04".to_owned(),
            commit: CommitId::new("eeee"),
            members: vec![gamma.clone()],
            parents: Vec::new(),
            predecessor: None,
        };
        let check = CompositionCheck {
            dropped: vec![RecordedMember {
                commit: gamma,
                name: "feat/gamma@cccc".to_owned(),
            }],
            absent_write: true,
            ..CompositionCheck::default()
        };
        let held = HeldRecords {
            first: HeldRecord::PreviousCut(&cut),
            other: Some(HeldRecord::NewestWrite(&write)),
            record: None,
            past: None,
            committed: None,
            imported: false,
        };

        // When: the gate refuses the cut.
        let lines = uncarried_cut_lines(
            &RepoName::new("demo"),
            held,
            &check,
            (DropDisposition::RefuseDiscardingCandidate, &no_remote()),
        );

        // Then: its remedy moves the release to the newest write after
        // `knives sync`, names the `adopt` that takes the move's place where
        // `knives sync` does not bring that write, and only then the
        // `include` that restores the previous cut's member. Where the move
        // fails, an `include` on the older release here would write a second
        // write, divergent from the one this repository does not hold.
        assert_eq!(
            closing(&lines).map(String::as_str),
            Some(
                "  the candidate was discarded; run `knives sync`, then move release/2026-08-04 \
                 to eeee, its newest recorded write: `jj bookmark set release/2026-08-04 -r eeee \
                 --allow-backwards`; if `knives sync` does not bring eeee, `knives release adopt \
                 release/2026-08-04` records the commit this repository holds as \
                 release/2026-08-04's newest write; `knives release include <branch>` restores a \
                 member the previous cut recorded, or re-run with --allow-drop to state the drop \
                 is intended"
            )
        );
    }

    #[test]
    fn a_refusal_never_moves_a_release_behind_what_its_publish_remote_holds() {
        // Given: the fixed branch `integration`, whose newest write, the edit
        // `bbbb`, is the reference of a fix by hand that the cut lacks; and
        // the publish remote's commit of the branch, `9999`, which holds
        // commits that write lacks.
        let write = RecordedCut {
            kind: RecordedWriteKind::Edit,
            name: "integration".to_owned(),
            commit: CommitId::new("bbbb"),
            members: Vec::new(),
            parents: Vec::new(),
            predecessor: None,
        };
        let published = CommitId::new("9999");
        let refuse = |past: Option<PublishedPast<'_>>| {
            let held = HeldRecords {
                first: HeldRecord::NewestWrite(&write),
                other: None,
                record: None,
                past,
                committed: None,
                imported: false,
            };
            let check = CompositionCheck {
                dropped_fixes: vec![held_fix()],
                absent_write: past.is_some_and(|past| !past.held),
                ..CompositionCheck::default()
            };
            let lines = uncarried_cut_lines(
                &RepoName::new("demo"),
                held,
                &check,
                (DropDisposition::RefuseRecordingNothing, &no_remote()),
            );
            assert_escaped(&lines);
            closing(&lines).cloned().unwrap_or_default()
        };
        let past = |held| PublishedPast {
            remote: "origin",
            commit: &published,
            held,
        };

        // When: the gate refuses the cut where this repository holds the
        // write, where it does not, and (control) where the publish remote
        // holds nothing past the write.
        let (holds, lacks, control) = (
            refuse(Some(past(true))),
            refuse(Some(past(false))),
            refuse(None),
        );

        // Then: neither refusal past the published commit names the move
        // back to the write or an edit of the branch by hand, which would
        // rewrite that commit. Where the write is held, it names the record
        // of the published commit as it is, each drop named, then the
        // fix-forward: a merge of the published commit and a branch that
        // carries the fix, pushed, then the cut again; it gives no second
        // `--allow-drop` clause. Where it is not, `knives sync` and the cut
        // again. The control names both.
        let allow = "or re-run with --allow-drop to state the drop is intended";
        assert_eq!(
            holds,
            "  nothing was recorded; integration@origin (9999) holds commits that bbbb, its newest \
             recorded write, lacks, and knives never moves integration behind its publish \
             remote: re-run with --allow-drop naming each drop below, which records 9999 as it \
             is and names each drop; then, to carry what this cut lacks, make integration a \
             merge of 9999 and a branch that carries it (`jj new 9999 <branch> -m 'integration, \
             fixed forward on 9999'`, `jj bookmark set integration -r @`, then `jj new \
             'trunk()'`), push integration, then cut again, which records that merge with 9999 as \
             its carrier"
        );
        assert_eq!(
            lacks,
            format!(
                "  nothing was recorded; run `knives sync`, then cut again: this repository does \
                 not hold bbbb, integration's newest recorded write, so it cannot tell whether \
                 that write holds integration@origin (9999), and knives never moves integration \
                 behind its publish remote; if `knives sync` does not bring bbbb, `knives release \
                 adopt integration` records the commit this repository holds as integration's \
                 newest write, {allow}"
            )
        );
        for moved in ["--allow-backwards", "edit integration by hand"] {
            assert!(control.contains(moved), "{control}");
            assert!(
                !holds.contains(moved) && !lacks.contains(moved),
                "{holds}\n{lacks}"
            );
        }
    }

    #[test]
    fn a_record_lacking_a_fix_at_files_with_no_reference_is_not_asked_for_a_commit_that_carries_it()
    {
        // Given: the fix by hand of an adopt that a record lacks at a file
        // that no recorded write holds with no conflict, so the file has no
        // reference at all; the same fix lacked also at a file whose
        // reference is the newest write; the same fix at a file with no
        // reference that the adopt's change changes; and the first beside
        // the fix of another adopt that a commit can carry.
        let fix = |files: Vec<HeldFile>| LackedFix {
            files,
            ..held_fix()
        };
        let unreferenced = || held_file("fix.txt", FixReference::Conflicted);
        let referenced = held_file("other.txt", FixReference::Write(CommitId::new("bbbb")));
        let replayed = HeldFile {
            replayed: true,
            ..unreferenced()
        };
        let another = LackedFix {
            name: "release/2026-11-11".to_owned(),
            commit: CommitId::new("cccc"),
            ..held_fix()
        };

        // When: the gate refuses each record.
        let none = no_remote();
        let alone = fix_refusal(vec![fix(vec![unreferenced()])], &none);
        let mixed = fix_refusal(vec![fix(vec![unreferenced(), referenced])], &none);
        let changed = fix_refusal(vec![fix(vec![replayed])], &none);
        let beside = fix_refusal(vec![fix(vec![unreferenced()]), another], &none);

        // Then: the record that lacks the fix at the file with no reference
        // alone is not asked for a commit that carries it; it keeps the adopt
        // of the new content, which gives that file a reference, and
        // `--allow-drop`. Where a commit can carry the fix at a file, by its
        // reference or by a replay of the adopt's change, the commit step
        // stays, and only the fixes that a commit can carry are counted.
        let keep = "to keep the new content of those files, edit release/2026-11-13 by hand to \
                    hold it and run `knives release adopt release/2026-11-13`";
        let allow = "or re-run with --allow-drop to state the drop is intended";
        assert_eq!(
            alone,
            [
                "demo: refusing to record release/2026-11-14 at eeee: it does not carry the fix by \
                 hand of release/2026-11-12's adopt aaaa, in 1 file(s): fix.txt"
                    .to_owned(),
                format!("  nothing was recorded; {keep}, {allow}"),
                "  name each drop: --allow-drop fix.txt".to_owned(),
            ]
        );
        let commit = format!(
            "  nothing was recorded; record a commit that carries that fix; {keep}, {allow}"
        );
        for (lines, case) in [
            (&mixed, "mixed"),
            (&changed, "changed"),
            (&beside, "beside"),
        ] {
            assert_eq!(closing(lines), Some(&commit), "{case}");
        }
    }

    /// The gate's lines for a record of `release/2026-11-14` at `eeee` that
    /// lacks `fixes`, held against the newest write, `release/2026-11-13`'s
    /// cut `bbbb`, where the fork's remotes have what `remotes` has. Each
    /// line is escaped.
    fn fix_refusal(fixes: Vec<LackedFix>, remotes: &Remotes<'_>) -> Vec<String> {
        let write = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: "release/2026-11-13".to_owned(),
            commit: CommitId::new("bbbb"),
            members: Vec::new(),
            parents: Vec::new(),
            predecessor: None,
        };
        let at = CommitId::new("eeee");
        let held = HeldRecords {
            first: HeldRecord::NewestWrite(&write),
            other: None,
            record: Some(("release/2026-11-14", &at)),
            past: None,
            committed: None,
            imported: false,
        };
        let check = CompositionCheck {
            dropped_fixes: fixes,
            ..CompositionCheck::default()
        };
        let lines = uncarried_cut_lines(
            &RepoName::new("demo"),
            held,
            &check,
            (DropDisposition::RefuseRecordingNothing, remotes),
        );
        assert_escaped(&lines);
        lines
    }

    #[test]
    fn a_cut_event_names_a_dropped_member_that_only_the_newest_write_held_with_it() {
        // Given: a cut of alpha and gamma, then an edit that added beta; the
        // cut that follows carries alpha alone.
        let (alpha, beta, gamma) = (
            CommitId::new("aaaa"),
            CommitId::new("bbbb"),
            CommitId::new("cccc"),
        );
        let cut = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: "release/2026-08-04".to_owned(),
            commit: CommitId::new("dddd"),
            members: vec![alpha.clone(), gamma.clone()],
            parents: Vec::new(),
            predecessor: None,
        };
        let write = RecordedCut {
            kind: RecordedWriteKind::Edit,
            name: "release/2026-08-04".to_owned(),
            commit: CommitId::new("eeee"),
            members: vec![alpha, gamma.clone(), beta.clone()],
            parents: Vec::new(),
            predecessor: None,
        };
        let check = CompositionCheck {
            dropped: vec![
                RecordedMember {
                    commit: gamma,
                    name: "feat/gamma@cccc".to_owned(),
                },
                RecordedMember {
                    commit: beta,
                    name: "feat/beta@bbbb".to_owned(),
                },
            ],
            ..CompositionCheck::default()
        };
        let held = HeldRecords {
            first: HeldRecord::PreviousCut(&cut),
            other: Some(HeldRecord::NewestWrite(&write)),
            record: None,
            past: None,
            committed: None,
            imported: false,
        };

        // When: its event restates the records it was held against.
        let delta = restated_delta(Some(held), &check);

        // Then: the previous cut's member is dropped as a cut has always said,
        // and the member only the edit held is named with that write.
        assert_eq!(
            delta,
            "; previous cut release/2026-08-04 recorded 2 member(s); dropped: feat/gamma@cccc; \
             dropped from release/2026-08-04's newest recorded write (an edit): feat/beta@bbbb"
        );
        assert_eq!(restated_delta(None, &check), "");
    }

    #[test]
    fn a_cut_event_names_each_file_of_a_fix_it_went_without() {
        // Given: a cut that `--allow-drop` let go ahead without the fix by
        // hand of an adopt at two of its files, one a path that holds `, `.
        let cut = RecordedCut {
            kind: RecordedWriteKind::Cut,
            name: "release/2026-08-04".to_owned(),
            commit: CommitId::new("dddd"),
            members: Vec::new(),
            parents: Vec::new(),
            predecessor: None,
        };
        let check = CompositionCheck {
            dropped_fixes: vec![LackedFix {
                name: "release/2026-08-04".to_owned(),
                commit: CommitId::new("aaaa"),
                files: vec![
                    held_file("x, y.txt", FixReference::Conflicted),
                    held_file("z.txt", FixReference::Conflicted),
                ],
            }],
            absent_adopts: vec![
                AbsentAdopt {
                    name: "release/2026-08-03".to_owned(),
                    commit: CommitId::new("9b960c645167"),
                },
                AbsentAdopt {
                    name: "release/2026-08-04".to_owned(),
                    commit: CommitId::new("e1af5dbd524a"),
                },
            ],
            ..CompositionCheck::default()
        };
        let held = HeldRecords {
            first: HeldRecord::PreviousCut(&cut),
            other: None,
            record: None,
            past: None,
            committed: None,
            imported: false,
        };

        // When: its event restates the records it was held against.
        let delta = restated_delta(Some(held), &check);

        // Then: it names the adopt and each file it went without, raw, then
        // each adopt this repository does not hold.
        assert_eq!(
            delta,
            "; previous cut release/2026-08-04 recorded 0 member(s); all carried; without the fix \
             by hand of release/2026-08-04's adopt aaaa, in 2 file(s): x, y.txt, z.txt; not held \
             against 2 adopt(s) this repository does not hold: 9b960c645167, e1af5dbd524a"
        );
    }

    #[test]
    fn the_fix_of_an_adopt_from_the_ledger_reaches_the_terminal_escaped() {
        // Given: an adopt's release and commit, which are a ledger entry's
        // subject and first evidence string, and a file of its fix, a path
        // read from the repository.
        let (name, commit) = (format!("release/{HOSTILE}"), CommitId::new(HOSTILE));

        // When: a message names the fix, and the cut event names it raw.
        let shown = format!(
            "{}{}",
            fix_title((&name, &commit), inline_human_text),
            fix_files(
                &[held_file(
                    &format!("fix{HOSTILE}.txt"),
                    FixReference::Conflicted,
                )],
                inline_human_text
            )
        );
        let raw = fix_title((&name, &commit), str::to_owned);

        // Then: the message is escaped, names the adopt and counts the file;
        // the event keeps the text as the ledger has it.
        assert_escaped(std::slice::from_ref(&shown));
        assert_eq!(
            shown,
            format!(
                "the fix by hand of release/{ESCAPED}'s adopt {}, in \
                 1 file(s): fix{ESCAPED}.txt",
                ids_prefix(ESCAPED)
            )
        );
        assert_eq!(
            raw,
            format!(
                "the fix by hand of release/{HOSTILE}'s adopt {}",
                commit.short()
            )
        );
    }

    #[test]
    fn allow_drop_names_a_commit_or_a_file_and_counts_each_value_it_used() {
        // Given: a commit by its short form, a path, a path of one adopt,
        // and a value shorter than a short commit.
        let allow = AllowDrop::new(
            vec![
                "0123456789ab".to_owned(),
                "fix.txt".to_owned(),
                "aaaaaaaaaaaa:other.txt".to_owned(),
                "0123".to_owned(),
            ],
            None,
        );
        let (adopt, other_adopt) = (
            CommitId::new("aaaaaaaaaaaaaaaaaaaa"),
            CommitId::new("bbbbbbbbbbbbbbbbbbbb"),
        );

        // Then: the commit is named by its short form, the path for any
        // adopt, the adopt's path for that adopt alone, and the short value
        // names nothing, so it is unused and the write is refused.
        assert!(allow.commit(&CommitId::new("0123456789abcdef0123456789abcdef01234567")));
        assert!(allow.file(&other_adopt, "fix.txt"));
        assert!(allow.file(&adopt, "other.txt"));
        assert!(!allow.file(&other_adopt, "other.txt"));
        assert!(!allow.commit(&CommitId::new("0123ffffffffffffffff")));
        assert_eq!(allow.settle(&RepoName::new("demo")), Some(Exit::Incomplete));

        // And: values that each named a drop leave nothing unused.
        let used = AllowDrop::new(vec!["fix.txt".to_owned()], None);
        assert!(used.file(&adopt, "fix.txt"));
        assert_eq!(used.settle(&RepoName::new("demo")), None);
    }

    /// A file of a fix by hand at `path`, held against `reference`, that
    /// the adopt's change does not change.
    fn held_file(path: &str, reference: FixReference) -> HeldFile {
        HeldFile {
            path: path.to_owned(),
            reference,
            replayed: false,
        }
    }

    /// What `short` keeps of an escaped id: its first twelve characters.
    fn ids_prefix(text: &str) -> String {
        text.chars().take(12).collect()
    }

    #[test]
    fn a_workspace_name_with_a_control_character_reaches_the_terminal_escaped() {
        // `jj workspace add --name` accepts ESC and C1 in a name.
        let lines = orphan_workspace_lines(&["plain".to_owned(), format!("ws{HOSTILE}")]);

        assert_escaped(&lines);
        assert!(
            lines
                .first()
                .is_some_and(|line| line.ends_with(&format!("no longer exist: plain, ws{ESCAPED}"))),
            "{lines:?}"
        );
    }

    #[test]
    fn a_reap_names_its_cuts_and_their_keepers_escaped() {
        let report = ReapReport {
            reaped: vec![format!("release/{HOSTILE}")],
            forgotten_only: vec![(
                "release/2026-01-01".to_owned(),
                format!("aaaa still pinned by bookmark {HOSTILE}"),
            )],
            kept: vec![(
                "release/2026-01-02".to_owned(),
                format!("the working copy of workspace ws{HOSTILE} rests on it"),
            )],
            kept_published: Vec::new(),
            notes: vec![format!(
                "release/2026-01-03: refs forgotten: jj said\nError: {HOSTILE}"
            )],
            hidden: Vec::new(),
        };

        let lines = reap_lines(&RepoName::new("demo"), &report);

        assert_escaped(&lines);
        let text = lines.join("\n");
        assert!(
            text.contains(&format!("reaped release/{ESCAPED} (refs")),
            "{text:?}"
        );
        assert!(text.contains(&format!("bookmark {ESCAPED})")), "{text:?}");
        assert!(
            text.contains(&format!(
                "kept release/2026-01-02: the working copy of workspace ws{ESCAPED}"
            )),
            "{text:?}"
        );
        assert!(
            text.contains(&format!("jj said; Error: {ESCAPED}")),
            "{text:?}"
        );
    }

    #[test]
    fn an_unread_listing_write_is_fetched_by_the_ref_a_remote_has_at_it_else_by_its_commit() {
        // Given: three members read against two listing writes this
        // repository does not hold, the first of which origin has a branch
        // at, and the second of which no remote has.
        let unread = |member: &str, commit: &str| release::UnreadMember {
            member: release::RecordedMember {
                commit: CommitId::new(member),
                name: member.to_owned(),
            },
            release: "integration".to_owned(),
            write: knives::release_model::RecordedWrite {
                kind: RecordedWriteKind::Edit,
                commit: CommitId::new(commit),
            },
        };
        let members = [
            unread("aaaaaaaaaaaa", "bbbbbbbbbbbb"),
            unread("cccccccccccc", "dddddddddddd"),
            unread("eeeeeeeeeeee", "bbbbbbbbbbbb"),
        ];
        let origin = origin_has("refs/heads/integration", "bbbbbbbbbbbb");

        // When: the refusal asks for the fetch of each write.
        let remedy = unread_fetch_remedy((&members, &[]), &origin);

        // Then: each write is named once, in the order the check met it, each
        // in its own fetch: by the remote's ref that holds it, else by its
        // commit through `knives sync`, knives' own fetch.
        assert_eq!(
            remedy.as_deref(),
            Some(
                "fetch origin's refs/heads/integration, which holds bbbbbbbbbbbb, and fetch \
                 dddddddddddd with `knives sync`, then cut again"
            )
        );
        assert_eq!(unread_fetch_remedy((&[], &[]), &origin), None);
    }
}
