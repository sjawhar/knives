//! The release-edit verbs: `include`, `drop` and `advance`.
//!
//! Each is one jj sequence over the release's parent set rather than a report
//! with a renderer, so the decision lives beside the write. Membership is the
//! parent set; a branch joins or moves only through a verb here, and every
//! write records the parent set it left behind.
//!
//! A write is checked and staged under the fork lock, pushed without it, then
//! checked again under it before its compare-and-swap, event append and report
//! ([`super::release_recording::record_in_two_passes`]). A refused or stale
//! publication leaves no new visible commit and moves no bookmark.

use std::borrow::Cow;

use knives::bind::Fork;
use knives::cli::Exit;
use knives::commands::claim::Bound;
use knives::commands::release;
use knives::forge::github::CliForge;
use knives::ids::{BranchName, CommitId, ReleaseScheme, RepoName};
use knives::ledger::{EventDraft, Ledger, inline_human_text, shell_word};
use knives::ledger_retention::Namespace;
use knives::own_lines::{Lost, LostKind, MemberLines, Reading};
use knives::release_model::{
    CompositionBaseline, EarlierWrites, MemberEvidence, MemberHistory, MemberLookup,
    MemberSuccession, RecordedCut, RecordedPlainRelease, SeriesFit, StackedHistoryContext,
    carried_from_tips, carrier_label, carries_member_line, last_recorded_parents, member_history,
    member_parents, members_event_text, read_release_in_hand, series_fit, trunk_positions_in,
};
// Keep every check and report in the confirming pass inside its output hold.
use knives::say as println;

use super::release_recording::{Pass, Prepared, Recording, Verdict, record_in_two_passes};
use super::scribe_for;

/// The built edit and its event, kept until its publication has been confirmed.
struct PendingEdit {
    written: knives::jj::ReleaseWritten,
    plain_merged: Vec<knives::jj::PlainMergedFile>,
    facts: knives::jj::WriteFacts,
    event: EventDraft,
}

/// One deliberate change to the release in hand.
pub(crate) enum ReleaseEdit {
    Include {
        branch: String,
        why: Option<String>,
    },
    Drop {
        branch: String,
        why: String,
    },
    Advance {
        branches: Vec<BranchName>,
        from: Option<String>,
    },
}

impl ReleaseEdit {
    const fn verb(&self) -> &'static str {
        match self {
            Self::Include { .. } => "include",
            Self::Drop { .. } => "drop",
            Self::Advance { .. } => "advance",
        }
    }
}

/// What an edit decided: a new parent set to write, or an already-reported
/// end.
enum EditOutcome {
    Done(EditDone),
    Settled(Exit),
}

/// A new parent set to write, with the delta that describes it
/// ([`apply_edit`]).
struct EditDone {
    parents: Vec<knives::ids::CommitId>,
    delta: String,
    /// The target of a drop whose parent no remaining member's history
    /// carries: whether the release loses its content is read from the
    /// written tree ([`apply_edit`]).
    uncarried: Option<String>,
    /// Each parent the edit brings in ([`BroughtParent`]).
    brought: Vec<BroughtParent>,
}

/// A parent an edit brings in, with the parent it replaces for an advance:
/// what spec R11's check reads as brought in ([`knives::jj::Brought`]).
type BroughtParent = (CommitId, Option<CommitId>);

/// The release in hand: a flat merge of feature and fix branches.
///
/// Every parent is a member, except an earlier write of the release a
/// fast-forward push gave it, a carrier, which no new composition keeps. The
/// upstream base is never a direct parent — it is reachable through every
/// member, because members fork from it — so there is no role to classify
/// and nothing for a landed member to be mistaken for. A recorded release of
/// plain commits merges no member: none of its parents is one, and its
/// members are its carrier's recorded members that its record keeps, which
/// it holds through its history ([`Self::kept`], [`read_release_in_hand`]).
/// A release that merges one member onto its carrier, recorded by a plain
/// cut, holds the carrier's recorded members through it too, and its record
/// keeps them as members it does not merge: they are members as its member
/// parents are ([`Self::parents`], [`Self::through_carrier`]).
struct ReleaseInHand {
    name: String,
    commit: knives::ids::CommitId,
    /// Every member, as [`read_release_in_hand`] reads them at the release's
    /// base ([`release::members_base`]): the member parents, the release's
    /// parents with its carriers left out, then each member that the newest
    /// recorded write at the release's commit keeps through its carrier
    /// without merging it, which a carrier holds, the base does not, and no
    /// member parent rewrites; for a recorded release
    /// of plain commits, the members its record keeps by that rule; and for
    /// a release that no event records, the members its carriers' writes
    /// list, by the same rule. Every verb finds, moves and drops a member
    /// among them, the bare `advance` names one that moved, and an edit's
    /// parents and its loss check read them ([`edit_parents`],
    /// [`edit_losses`]); each verb measures a branch's history against them.
    parents: Vec<knives::ids::CommitId>,
    /// How many of [`Self::parents`], from the first, the release merges as
    /// parents; the remaining members are [`Self::unmerged`].
    merged: usize,
    /// The parents that are earlier writes of the release
    /// ([`knives::release_model::EarlierWrites::carriers`]).
    carriers: Vec<knives::ids::CommitId>,
    /// The release itself, with its carrier, where it is a recorded release
    /// of plain commits ([`knives::release_model::ReleaseReading::kept`]):
    /// the first parent, labelled as a carrier, of the parent set of an
    /// edit that changes none of its members, an `include`; an edit that
    /// drops or moves one composes the members afresh ([`apply_edit`]).
    /// `None` for every other release.
    kept: Option<RecordedPlainRelease>,
    /// Whether [`Self::parents`] holds a member that the release keeps
    /// through its carrier without merging it
    /// ([`knives::release_model::ReleaseReading::unmerged`]), as a release
    /// that merges a member onto its carrier does: every edit over it
    /// composes its members afresh and keeps the release's own change over
    /// them ([`edit_parents`]). `false` for a recorded release of plain
    /// commits, which [`Self::kept`] reads.
    through_carrier: bool,
    inherited_predecessor: Option<CommitId>,
    /// Every earlier write of the name, which the write hides once it leaves
    /// one a head nothing holds.
    writes: EarlierWrites,
    /// Where the trunk sits, upstream and locally. The trunk is not a feature
    /// branch, so neither position is ever a member.
    trunk_tips: Vec<knives::ids::CommitId>,
    /// The upstream trunk commit ([`knives::config::RepoEntry::trunk_ref`])
    /// the members are read against ([`release::members_base`]): history no
    /// member wrote, which spec R11's rule reads too
    /// ([`knives::jj::EditRecord::trunk`]).
    trunk: knives::ids::CommitId,
}

impl ReleaseInHand {
    /// Read the release's members and carriers, the carriers from the
    /// ledger's writes of the name, with `published`, the publish remote's
    /// commit of it in jj's view, only where it is one ([`EarlierWrites`]),
    /// and its members as [`read_release_in_hand`] reads them at its base,
    /// its shared base with the trunk tip ([`release::members_base`]), the
    /// ones its record keeps through its carrier among them, and a recorded
    /// release of plain commits as the members its record keeps; its trunk
    /// positions from `tips`, every bookmark the caller read.
    fn read(
        opened: &knives::jj::Repo,
        entry: &knives::config::RepoEntry,
        name: String,
        (ledger, tips, published): (
            &[knives::ledger::Entry],
            &knives::detect::BookmarkTips,
            Option<&knives::ids::CommitId>,
        ),
    ) -> anyhow::Result<Self> {
        let commit = opened.resolve_commit(&name)?;
        let writes = EarlierWrites::read(opened, &name, ledger, published)?;
        let trunk_tips = trunk_positions_in(tips, entry);
        let trunk = opened.resolve_commit(&entry.trunk_ref())?;
        let base = release::members_base(opened, &commit, &trunk)?;
        let reading =
            read_release_in_hand(opened, (ledger, &name), (&writes, &commit), Some(&base))?;
        let through_carrier = reading.kept.is_none() && !reading.unmerged().is_empty();
        Ok(Self {
            name,
            commit,
            merged: reading.merged,
            parents: reading.members,
            carriers: reading.carriers,
            kept: reading.kept,
            through_carrier,
            inherited_predecessor: reading.inherited_predecessor,
            writes,
            trunk_tips,
            trunk,
        })
    }

    /// The members of [`Self::parents`] that the release keeps without
    /// merging them as parents
    /// ([`knives::release_model::ReleaseReading::unmerged`]): the kept
    /// members an edit reads against their listing references
    /// ([`inherited_edit_losses`]).
    fn unmerged(&self) -> &[CommitId] {
        self.parents.get(self.merged..).unwrap_or_default()
    }

    /// The release's name for a terminal line: a name read from the
    /// repository, which a remote can give a C1 character.
    fn shown_name(&self) -> String {
        inline_human_text(&self.name)
    }

    /// Whether `tip` is built on the plain commits of a recorded release of
    /// plain commits: it descends from the write they are on, the record's
    /// carrier, as each of them on the carrier's line does. Such a branch
    /// descends from every member that write merged, so ancestry alone would
    /// call it a later state of each, though it is none of them. A branch on
    /// a side line that a merge among them brings in, which does not descend
    /// from the carrier, is not read as built on them. `false` for every
    /// other release.
    fn on_plain_commits(
        &self,
        opened: &knives::jj::Repo,
        tip: &knives::ids::CommitId,
    ) -> anyhow::Result<bool> {
        Ok(match &self.kept {
            Some(kept) => opened.is_ancestor(&kept.carrier, tip)?,
            None => false,
        })
    }

    /// Whether `tip` is stacked on the release: it descends from the
    /// release, or is built on its plain commits
    /// ([`Self::on_plain_commits`]). It carries the release rather than one
    /// branch's work, so it is no member and no member's later state.
    fn stacked_under(
        &self,
        opened: &knives::jj::Repo,
        tip: &knives::ids::CommitId,
    ) -> anyhow::Result<bool> {
        Ok(opened.is_ancestor(&self.commit, tip)? || self.on_plain_commits(opened, tip)?)
    }
}

/// Everything an edit reads: whose release, which repository, which release,
/// and where the editor stands.
struct EditContext<'a> {
    repo: &'a RepoName,
    opened: &'a knives::jj::Repo,
    release: &'a ReleaseInHand,
    /// The registry entry, bound to the series this command acts on.
    entry: &'a knives::config::RepoEntry,
    /// The fork the current directory is inside, by the name its claims are
    /// kept under; the ledger event's author is derived from it.
    bound: Bound<'a>,
    /// The mark the edit's ledger event ends with when knives could not check
    /// the release in hand against its recorded writes
    /// ([`release::unchecked_suffix`]); empty otherwise.
    unchecked: &'a str,
    /// The reason `--allow-loss` gave: with it, an edit that spec R11's
    /// check, or an advance's check of the old tips it replaces, refuses is
    /// written, and its loss recorded ([`apply_edit`]).
    allow_loss: Option<&'a str>,
    /// The release's last recorded parent set, from this repository's ledger.
    ///
    /// Ancestry and change ids cover a branch that grew or was rebased by jj. A
    /// branch rebased outside jj — `git rebase`, the forge's "update branch" —
    /// comes back with new commit ids AND new change ids, and a member that
    /// landed upstream is reached by every branch forked since; in both cases
    /// nothing in the repository ties the released parent to its branch name.
    /// The cut and edit events recorded that pairing each time the parent set
    /// was written, every bookmark at each parent, and it is what keeps
    /// `include` from carrying the branch twice and lets `advance` still move it.
    recorded: &'a [knives::ledger::RecordedParent],
    /// The ledger the plan read, from which an `advance` reads the
    /// reference of each member tip that it replaces with a tip built on it
    /// ([`replaced_tip_losses`]).
    ledger: &'a [knives::ledger::Entry],
    pins: &'a knives::release_pins::Pins,
    stacked: StackedHistoryContext<'a>,
}

impl EditContext<'_> {
    /// Refuse, saying why, a branch that belongs to another release series or
    /// to none; `false` for a member of the selected series. An entry without
    /// named series has one series, so every branch belongs to it.
    fn refuse_if_other_series(
        &self,
        branch: &str,
        tip: &knives::ids::CommitId,
        before: &str,
    ) -> anyhow::Result<bool> {
        if self.entry.series.is_empty() {
            return Ok(false);
        }
        match series_fit(self.opened, self.entry, tip)? {
            SeriesFit::Selected => Ok(false),
            SeriesFit::Other(label) => {
                println!(
                    "{}: {} forks from the base of the {label}, not {}'s; \
                     refusing {before}: `knives release --series <name>` acts on its series",
                    self.repo,
                    inline_human_text(branch),
                    self.release.shown_name()
                );
                Ok(true)
            }
            SeriesFit::None(why) => {
                // `why` names repos.toml bases and commit ids (`series_fit`).
                println!(
                    "{}: {} belongs to no release series: {why}; refusing {before}",
                    self.repo,
                    inline_human_text(branch)
                );
                Ok(true)
            }
        }
    }

    /// Refuse, saying why, a branch whose history past the trunk carries more
    /// than its own line: `None` after refusing. Otherwise whether its history
    /// carries merges whose side lines the release's other members already
    /// carry, said once when it does. `replacing` are the parents the branch
    /// would replace: they do not count as carried, exactly as the plan
    /// measures a member against the others once it is in.
    ///
    /// Membership is the parent set, and a parent that carries a release merge
    /// carries every member of that release: the cut is not flat however many
    /// parents it lists, and the plan would report the member the moment it got
    /// in. Refusing here is what keeps the plan from pointing at an `include`
    /// it would then flag. A merge of lines the release already carries brings
    /// nothing but the branch's own commits ([`member_history`]), and neither
    /// does a landing on release cuts the members carry, so both are admitted
    /// and named.
    fn admit_history(
        &self,
        branch: &str,
        tip: &knives::ids::CommitId,
        (before, replacing): (&str, &[knives::ids::CommitId]),
    ) -> anyhow::Result<Option<bool>> {
        let carried: Vec<knives::ids::CommitId> = self
            .stacked
            .carried
            .iter()
            .filter(|parent| !replacing.contains(parent))
            .cloned()
            .collect();
        let context = StackedHistoryContext {
            carried: &carried,
            replaced: replacing.first(),
            ..self.stacked
        };
        match member_history(context, branch, tip)? {
            MemberHistory::Linear => Ok(Some(false)),
            MemberHistory::CarriedMerges { merges, own } => {
                let listed: Vec<&str> = merges.iter().map(knives::ids::CommitId::short).collect();
                println!(
                    "{}: {}'s history carries merge(s) {} whose other lines {} already \
                     carries; it brings only its own {own} commit(s)",
                    self.repo,
                    inline_human_text(branch),
                    listed.join(", "),
                    self.release.shown_name()
                );
                Ok(Some(true))
            }
            MemberHistory::Landed { releases, own } => {
                println!(
                    "{}: {} lands on {releases} release cut(s) whose lines {} already carries; \
                     it brings only its own {own} commit(s)",
                    self.repo,
                    inline_human_text(branch),
                    self.release.shown_name()
                );
                Ok(Some(true))
            }
            MemberHistory::Stacked(stacked) => {
                println!(
                    "{}: {}; rebase it off the trunk before {before}",
                    self.repo,
                    inline_human_text(&stacked.detail)
                );
                Ok(None)
            }
        }
    }

    /// Which current parents `branch`, at `tip`, continues, and on what evidence.
    fn member_parents(
        &self,
        branch: &str,
        tip: &knives::ids::CommitId,
    ) -> anyhow::Result<MemberLookup> {
        let succession = MemberSuccession::of(self.opened, &self.release.trunk_tips, tip)?;
        Ok(member_parents(
            &succession,
            &self.release.parents,
            self.recorded,
            branch,
        )?)
    }

    /// Whether `branch`, at `tip`, builds on the members it descends from and
    /// so joins beside them through `include`
    /// ([`knives::release_model::integrates`]).
    fn integrates(
        &self,
        branch: &str,
        tip: &knives::ids::CommitId,
        lookup: &MemberLookup,
    ) -> anyhow::Result<bool> {
        Ok(knives::release_model::integrates(
            self.stacked,
            self.recorded,
            lookup,
            (branch, tip),
        )?)
    }

    /// Whether a bare `advance` takes `branch`, at `tip`, as a candidate. A
    /// branch carrying more than its own line is refused, and one whose merges
    /// the release already carries is left to the verb named for it: a bare
    /// advance would read a branch that merges several members as the
    /// successor of each.
    fn bare_advance_candidate(
        &self,
        branch: &str,
        tip: &knives::ids::CommitId,
    ) -> anyhow::Result<bool> {
        let (repo, release) = (self.repo, self.release);
        match member_history(self.stacked, branch, tip)? {
            MemberHistory::Linear => Ok(true),
            MemberHistory::CarriedMerges { .. } | MemberHistory::Landed { .. } => {
                if !release.parents.contains(tip) {
                    let lookup = self.member_parents(branch, tip)?;
                    let replaced = (!self.integrates(branch, tip, &lookup)?)
                        .then(|| {
                            knives::release_model::replaced_member(self.recorded, &lookup, branch)
                        })
                        .flatten();
                    if let Some(member) = replaced
                        && let MemberHistory::Stacked(stacked) =
                            carries_member_line(self.stacked, member, (branch, tip))?
                    {
                        println!(
                            "{repo}: {}; rebase it off the trunk before advancing onto it",
                            inline_human_text(&stacked.detail)
                        );
                        return Ok(false);
                    }
                    let verb = if replaced.is_some() {
                        "advance"
                    } else {
                        "include"
                    };
                    println!(
                        "{repo}: {}'s history carries merges of lines {} already \
                         carries; a bare advance leaves it alone: {verb} it by name",
                        inline_human_text(branch),
                        release.shown_name()
                    );
                }
                Ok(false)
            }
            MemberHistory::Stacked(stacked) => {
                println!(
                    "{repo}: {}; rebase it off the trunk before advancing onto it",
                    inline_human_text(&stacked.detail)
                );
                Ok(false)
            }
        }
    }

    /// The members a named `advance` of `branch`, at `tip`, would move, or
    /// `None` after refusing and saying why.
    ///
    /// A branch carrying more than its own line is refused before anything
    /// reads its parents, so no message points at a verb that would refuse it
    /// too; one that builds on the members it merges is sent to `include`.
    /// Matched by commit rather than by position, so no index invariant has to
    /// hold. Succession covers a grown branch and a rebased one alike; the last
    /// cut or edit's record covers a branch rebased outside jj or landed
    /// upstream, where nothing but the name the record wrote down ties them.
    /// Said out loud in both cases, since a bookmark name reused for unrelated
    /// work would be moved onto that member.
    fn named_advance_lookup(
        &self,
        branch: &str,
        tip: &knives::ids::CommitId,
    ) -> anyhow::Result<Option<MemberLookup>> {
        let (repo, release) = (self.repo, self.release);
        if let MemberHistory::Stacked(stacked) = member_history(self.stacked, branch, tip)? {
            println!(
                "{repo}: {}; rebase it off the trunk before advancing onto it",
                inline_human_text(&stacked.detail)
            );
            return Ok(None);
        }
        let lookup = self.member_parents(branch, tip)?;
        if self.refuse_if_trunk_has(branch, tip, lookup.parents.first())? {
            return Ok(None);
        }
        let shown_branch = inline_human_text(branch);
        match (lookup.parents.first(), lookup.evidence) {
            (Some(recorded), MemberEvidence::Record) => println!(
                "{repo}: {shown_branch} matched {} by the last cut or edit record only; nothing \
                 in the repository ties them (no ancestry, no shared change id)",
                recorded.short()
            ),
            (Some(recorded), MemberEvidence::LandedRecord) => println!(
                "{repo}: {shown_branch} matched {} by the last cut or edit record; that parent \
                 has landed upstream, so the branch's tip continues it only by name",
                recorded.short()
            ),
            (_, MemberEvidence::Succession) | (None, _) => {}
        }
        if self.integrates(branch, tip, &lookup)? {
            let listed: Vec<&str> = lookup.parents.iter().map(CommitId::short).collect();
            println!(
                "{repo}: {shown_branch} merges {} member(s) of {} ({}) and builds on them; \
                 `knives release include {}` adds it beside them",
                lookup.parents.len(),
                release.shown_name(),
                listed.join(", "),
                shell_word(branch)
            );
            return Ok(None);
        }
        Ok(Some(lookup))
    }

    /// Refuse, saying why, a tip the trunk already reaches.
    ///
    /// A commit the trunk has is a base, never a member: taken as a parent it
    /// gives the release a legacy cut's shape and moves its shared base under
    /// every other member, and the next rebase retires it as redundant.
    /// `carried` is the parent of the branch the release holds, when the record
    /// names one — then it is the landed parent a rebase retires.
    fn refuse_if_trunk_has(
        &self,
        branch: &str,
        tip: &knives::ids::CommitId,
        carried: Option<&knives::ids::CommitId>,
    ) -> anyhow::Result<bool> {
        if !knives::release_model::trunk_reaches(self.opened, &self.release.trunk_tips, tip)? {
            return Ok(false);
        }
        let shown_branch = inline_human_text(branch);
        match carried {
            None => println!(
                "{}: the trunk already has {shown_branch}, tip included, so it is not a member \
                 of {}: a parent the trunk reaches is a base, and taking it as one would move \
                 the shared base; `knives release rebase` onto a trunk that has it brings it in",
                self.repo,
                self.release.shown_name()
            ),
            Some(parent) => println!(
                "{}: the trunk already has the whole of {shown_branch}, past the {} that {} \
                 carries for it; moving the member onto a tip the trunk reaches would make it a \
                 base parent; `knives release rebase` retires the landed parent and brings the \
                 rest in",
                self.repo,
                parent.short(),
                self.release.shown_name()
            ),
        }
        Ok(true)
    }
}

/// Apply one stated change to the fork's release in hand, with the reason
/// `--allow-loss` gave, where it gave one ([`apply_edit`]).
pub(crate) fn run_release_edit(
    fork: &Fork<'_>,
    extra_consumers: &[&std::path::Path],
    change: (&ReleaseEdit, Option<&str>),
    bound: Bound<'_>,
) -> anyhow::Result<Exit> {
    let mut locals = extra_consumers
        .iter()
        .map(|path| path.to_path_buf())
        .collect::<Vec<_>>();
    locals.sort();
    locals.dedup();
    let forge = CliForge;
    let cache_root = knives::forge_cache::cache_root();
    let heads = knives::consumer_pins::ConsumerHeadMemo::default();
    edit_release(
        fork,
        &locals,
        change,
        &forge,
        cache_root.as_deref(),
        &heads,
        bound,
    )
}

/// Why a published dated release must not move ([`release::published_release`]),
/// as the line to print after the repo name, or `None`. `verb` is the gerund
/// and the imperative of the move refused.
fn published_refusal(
    opened: &knives::jj::Repo,
    ledger: &[knives::ledger::Entry],
    release: release::ReleaseAt<'_>,
    verb: (&str, &str),
) -> anyhow::Result<Option<String>> {
    Ok(release::published_release(opened, ledger, release)?
        .map(|evidence| published_refusal_text(release.name, &evidence, verb)))
}

/// [`published_refusal`]'s line for the release `name`, which `evidence` marks
/// published.
fn published_refusal_text(name: &str, evidence: &str, (doing, todo): (&str, &str)) -> String {
    // The release is a name read from the repository; the evidence quotes a
    // tag or a ledger entry.
    format!(
        "{} is published ({}); {doing} it would move a published release: cut a new dated \
         release first, then {todo} that",
        inline_human_text(name),
        inline_human_text(evidence)
    )
}

/// Refuse, saying so, a release write while the upstream trunk does not
/// resolve: `true` after refusing.
///
/// Fail closed: parents are classified against the upstream trunk, and an
/// unresolvable trunk would make every base look like a member.
pub(crate) fn refuse_unresolved_trunk(
    opened: &knives::jj::Repo,
    repo: &RepoName,
    entry: &knives::config::RepoEntry,
) -> bool {
    if opened.resolve_commit(&entry.trunk_ref()).is_ok() {
        return false;
    }
    println!(
        "{repo}: cannot resolve {}; release edits classify parents against the upstream \
         trunk, so fetch upstream first",
        entry.trunk_ref()
    );
    true
}

/// Refuse, saying what to do, a write over a release in hand that carries a
/// change knives did not write or adopt ([`release::in_hand_refusal`]):
/// `Err` after refusing, otherwise how the release stands. `verb` names the
/// write refused.
///
/// Written over such a release, the write would carry the change forward,
/// and the next write would read it as knives' own, though nothing measured
/// what it kept of each member. So it refuses before it writes, naming the
/// `adopt` that measures and records it, or the remedy `adopt` itself gives.
fn refuse_unrecorded(
    (repo, verb): (&RepoName, &str),
    entry: &knives::config::RepoEntry,
    release: &release::InHand<'_>,
) -> anyhow::Result<Result<release::InHandWrite, Exit>> {
    let standing = release::in_hand_write(release)?;
    let Some(refusal) = release::in_hand_refusal(release, &standing, entry)? else {
        return Ok(Ok(standing));
    };
    println!("{repo}: {verb} refused, nothing written: {refusal}");
    Ok(Err(Exit::Incomplete))
}

/// Say so before a write over a release in hand knives could not check
/// against its recorded writes, a name the ledger records no write of
/// included ([`release::unchecked_line`]), and give the mark the write's
/// ledger event ends with ([`release::unchecked_suffix`]): nothing for any
/// other release. `writer` is the write that says so.
pub(crate) fn announce_unchecked(
    repo: &RepoName,
    release: &release::InHand<'_>,
    standing: &release::InHandWrite,
    writer: release::UncheckedWrite,
) -> String {
    if let Some(line) = release::unchecked_line(release.name, release.commit, standing, writer) {
        println!("{repo}: {line}");
    }
    release::unchecked_suffix(standing)
}

/// Refuse, saying why, an edit or a rebase of a fixed release branch whose
/// publish remote's commit no event records
/// ([`release::unrecorded_published_refusal`]), of the release in hand that
/// carries a change knives did not write or adopt ([`refuse_unrecorded`]),
/// or of one that is published ([`published_refusal`]): `Err` after
/// refusing, otherwise the mark the write's event ends with
/// ([`announce_unchecked`]). `verb` names the write refused, and `moving` is
/// the gerund and the imperative of the move a published release refuses.
pub(crate) fn refuse_edit_in_hand(
    (repo, verb): (&RepoName, &str),
    entry: &knives::config::RepoEntry,
    in_hand: &release::InHand<'_>,
    moving: (&str, &str),
) -> anyhow::Result<Result<String, Exit>> {
    if let Some(refusal) = release::unrecorded_published_refusal(in_hand, entry)? {
        println!("{repo}: {verb} refused, nothing written: {refusal}");
        return Ok(Err(Exit::Incomplete));
    }
    let standing = match refuse_unrecorded((repo, verb), entry, in_hand)? {
        Ok(standing) => standing,
        Err(exit) => return Ok(Err(exit)),
    };
    if let Some(refusal) = published_refusal(
        in_hand.repo,
        in_hand.ledger,
        release::ReleaseAt {
            scheme: &entry.release_scheme(),
            name: in_hand.name,
            commits: &[Some(in_hand.commit), in_hand.published],
        },
        moving,
    )? {
        println!("{repo}: {refusal}");
        return Ok(Err(Exit::Incomplete));
    }
    Ok(Ok(announce_unchecked(
        repo,
        in_hand,
        &standing,
        release::UncheckedWrite::Edit,
    )))
}

/// Refuse, saying what the plan could not answer, a write from a plan with
/// problems: `true` after refusing. `verb` names the write.
pub(crate) fn refuse_plan_problems(repo: &RepoName, plan: &release::Plan, verb: &str) -> bool {
    if plan.problems.is_empty() {
        return false;
    }
    println!("{}", release::render(plan));
    // The plan's own render escaped these one line above; this summary
    // quotes the same jj, forge and consumer text, so it escapes each
    // problem too ([`knives::ledger::problem_human_text`]).
    println!(
        "{repo}: {verb} not applied; the plan could not answer: {}",
        plan.problems
            .iter()
            .map(|problem| knives::ledger::problem_human_text(problem))
            .collect::<Vec<_>>()
            .join("; ")
    );
    true
}

/// Refuse, saying so, an edit of a release every pin of which is frozen:
/// `true` after refusing. Follows from who pins it, exactly as for a rebase: a
/// consumer that follows the branch sees the edit, one frozen on a revision
/// does not. The way out differs by scheme, because a fixed branch cannot take
/// a dated name.
fn refuse_if_frozen(
    repo: &RepoName,
    scheme: &ReleaseScheme,
    plan: &release::Plan,
    release_name: &str,
) -> bool {
    if release::repair_effect(
        &plan.pins,
        knives::ids::BookmarkRef::parse(release_name).branch(),
        plan.published.as_ref(),
    ) != release::RepairEffect::NewDatedName
    {
        return false;
    }
    let shown_release = inline_human_text(release_name);
    match scheme {
        ReleaseScheme::Dated | ReleaseScheme::Series(_) => println!(
            "{repo}: every pin of {shown_release} is frozen, so editing it would reach nobody; \
             cut a new dated release first"
        ),
        ReleaseScheme::Fixed(_) => println!(
            "{repo}: every pin of {shown_release} is frozen, so editing the fixed branch would \
             reach nobody; update the frozen consumer pins, or change the release scheme before \
             editing it (fixed branches cannot reach revision pins)"
        ),
    }
    true
}

/// Edit the release in hand: one change, nothing else moves.
///
/// The whole command is the jj sequence agents fumble — duplicate the release
/// onto the changed parent set, describe it, move its name — with the same pin
/// gate a rebase has. A `CHANGELOG.md` or `RELEASE_NOTES.md` whose conflict
/// the release-log union joins keeps what the duplicate writes there,
/// whatever the plain merge of the new parents holds. So does a file whose
/// every conflict hunk the release still leaves open. Any other file whose
/// conflict the release resolved keeps that resolution where the plain
/// merge of the new parents holds the same terms there, or leaves the same
/// conflict there. Elsewhere the
/// write puts that plain merge in the file, and names the file where that
/// changed it ([`knives::jj::edit_candidate`]), whether or not an adopt
/// recorded the resolution. Every conflict the write leaves is reported. The
/// write is checked before it is made, and an edit that would lose a
/// remaining member's lines writes nothing, unless `--allow-loss` gave a
/// reason ([`apply_edit`]).
#[allow(
    clippy::too_many_arguments,
    reason = "release-edit state and the shared consumer-scan collaborators are independently owned command inputs"
)]
fn edit_release(
    fork: &Fork<'_>,
    locals: &[std::path::PathBuf],
    (change, allow_loss): (&ReleaseEdit, Option<&str>),
    forge: &dyn knives::consumer_pins::ConsumerPinSource,
    cache_root: Option<&std::path::Path>,
    heads: &knives::consumer_pins::ConsumerHeadMemo,
    bound: Bound<'_>,
) -> anyhow::Result<Exit> {
    let entry = fork.entry;
    let consumers = release::ConsumerInputs {
        slugs: &entry.consumers,
        locals,
        forge,
        cache_root,
        heads,
    };
    let fetched = release::fetch(fork, bound.registry, &consumers);
    record_in_two_passes(fork, change.verb(), |recording| {
        edit_release_pass(
            fork,
            &fetched,
            &consumers,
            (change, allow_loss),
            bound,
            recording,
        )
    })
}

/// Re-read the plan, ledger and repository under either pass's fork lock.
#[allow(
    clippy::too_many_arguments,
    reason = "both passes reuse the fork, fetched answers, consumer inputs, edit request and author binding with their recording state"
)]
fn edit_release_pass(
    fork: &Fork<'_>,
    fetched: &release::Fetched,
    consumers: &release::ConsumerInputs<'_>,
    (change, allow_loss): (&ReleaseEdit, Option<&str>),
    bound: Bound<'_>,
    recording: &mut Recording<'_, PendingEdit>,
) -> anyhow::Result<Exit> {
    let repo = &fork.name;
    let entry = fork.entry;
    let opened = knives::jj::Repo::open(&fork.checkout.path)?;
    // The ledger the plan read, a fixed branch's writes in the order of
    // their history, so the record of a release that a newer write descends
    // from is never the newest write, or the parent set a member is matched
    // by ([`release::Fetched::plan`]).
    let (plan, ledger) = fetched.plan(fork, consumers)?;
    if refuse_plan_problems(repo, &plan, change.verb()) {
        return Ok(Exit::Incomplete);
    }
    let Some(release_name) = plan.release.clone() else {
        println!("{repo}: no release to edit; cut one first");
        return Ok(Exit::Incomplete);
    };
    if refuse_if_frozen(repo, &entry.release_scheme(), &plan, &release_name) {
        return Ok(Exit::Incomplete);
    }
    // An unresolvable trunk would let include refuse for the wrong reason,
    // and drop or advance touch the base, which is `rebase`'s domain.
    if refuse_unresolved_trunk(&opened, repo, entry) {
        return Ok(Exit::Incomplete);
    }
    if !release_is_locally_movable(&opened, repo, &release_name) {
        return Ok(Exit::Incomplete);
    }
    let tips = opened.bookmark_tips()?;
    let release = ReleaseInHand::read(
        &opened,
        entry,
        release_name,
        (&ledger, &tips, plan.published.as_ref()),
    )?;
    let in_hand = release::InHand {
        repo: &opened,
        ledger: &ledger,
        name: &release.name,
        commit: &release.commit,
        writes: &release.writes,
        published: plan.published.as_ref(),
    };
    let unchecked =
        match refuse_edit_in_hand((repo, change.verb()), entry, &in_hand, ("editing", "edit"))? {
            Ok(unchecked) => unchecked,
            Err(exit) => return Ok(exit),
        };
    let releases = knives::release_model::release_refs_by_commit(
        &tips,
        &entry.release_scheme(),
        entry.publish_remote(),
    );
    let written =
        knives::release_model::recorded_release_changes(&opened, &ledger, &entry.release_scheme());
    let pins = knives::release_pins::Pins::for_release(&ledger, &release.name);
    let context = EditContext {
        repo,
        opened: &opened,
        release: &release,
        entry,
        recorded: last_recorded_parents(&ledger, &release.name),
        ledger: &ledger,
        pins: &pins,
        bound,
        unchecked: &unchecked,
        allow_loss,
        // Every verb measures a branch against every member of the release
        // in hand, the members its record keeps through its carrier among
        // them ([`ReleaseInHand::parents`]).
        stacked: StackedHistoryContext {
            repo: &opened,
            trunks: &release.trunk_tips,
            releases: &releases,
            carried: &release.parents,
            written: &written,
            replaced: None,
        },
    };
    let outcome = match change {
        ReleaseEdit::Include { branch, why } => include_edit(&context, branch, why.as_deref())?,
        ReleaseEdit::Drop { branch, why } => drop_edit(&context, branch, why)?,
        ReleaseEdit::Advance { branches, from } => {
            advance_edit(&context, entry, branches, from.as_deref())?
        }
    };
    let done = match outcome {
        EditOutcome::Settled(exit) => return Ok(exit),
        EditOutcome::Done(done) => done,
    };
    release::with_last_write_headings(|last| {
        apply_edit(
            &context,
            fork,
            &done,
            plan.published.as_ref(),
            recording,
            last,
        )
    })
}

/// Write the edited release — duplicated onto its new parent set by spec
/// R11's rule ([`knives::jj::edit_candidate`]), described, its name moved —
/// record the parent set in the ledger, and report. Each file the rule
/// wrote as the plain merge of the new parents is named after the lines on
/// the replaced commit ([`plain_merged_lines`]), before the conflict report.
/// The parent set and what the release is measured against are
/// [`edit_parents`]'s: an edit over a release that keeps members through its
/// carrier composes every member afresh, the kept ones among its parents,
/// keeping the release's own change over them; an edit over a recorded
/// release of plain commits that changes none of its members composes on
/// it, and one that drops or moves a member composes the members afresh,
/// keeping the plain commits' change.
///
/// The write is built first as a scratch candidate and checked
/// ([`edit_losses`]). An `advance` that replaces a member's old tip with a
/// tip built on it is checked for each line of the old tip that the
/// candidate lacks too, read against the newest recorded write that lists
/// that tip ([`replaced_tip_losses`]); where this repository does not hold
/// that write and no stand-in proves its composition, the advance names
/// its fetch, writes nothing and exits 3, whatever `--allow-loss` gives.
/// Where the checks count a line that the
/// write would lose, the edit names each path, member and line and
/// the remedy, writes nothing, and exits 3 ([`refusal_lines`]). With
/// `--allow-loss` it writes the candidate, names the same lines as lost
/// ([`allowed_loss_lines`]), and records the loss in its ledger event
/// ([`loss_event_text`]). Each old tip its pass reads is kept as a loss
/// reference ([`EditRecord::loss_references`]), whether or not it lost a
/// line. Where the checks count nothing, the flag changes nothing. After
/// the check's own lines, in both
/// cases, the edit names the base it read each member from that the trunk
/// holds on its first-parent line, or that it read no line of it
/// ([`HeldBase::line`]).
///
/// `uncarried` is the target of a drop whose parent no remaining member's
/// history carries. Whether the release lost that content is read from the
/// written tree: jj merges the remaining parents over their real merge base,
/// so the content can survive, and then the drop says so instead of a loss.
/// The release it writes is read through one opening as soon as the write
/// is done ([`release::ReportedWrite`]) and left in `last`, the command's
/// last write: its conflict report prints from that reading, and its
/// repeated headings print once after the command's steps, whether the
/// record after the write fails or not
/// ([`release::with_last_write_headings`]).
#[allow(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    reason = "an edit's candidate, its checks, its publication, its write and its report are one ordered transaction"
)]
fn apply_edit(
    context: &EditContext<'_>,
    fork: &Fork<'_>,
    done: &EditDone,
    published: Option<&CommitId>,
    recording: &mut Recording<'_, PendingEdit>,
    last: &mut Option<release::ReportedWrite>,
) -> anyhow::Result<Exit> {
    let (repo, opened, release) = (context.repo, context.opened, context.release);
    let (entry, delta) = (fork.entry, done.delta.as_str());
    let (new_parents, kept, measured) = edit_parents(release, done);
    let mut provenance =
        release::parent_sources(opened, entry, &entry.release_scheme(), &new_parents)?;
    for (source, commit) in &mut provenance {
        if kept == Some(&*commit) {
            *source = carrier_label(&release.name);
        }
    }
    let message = release::composition_message(&release.name, &provenance, delta);
    let operation = format!("knives: {}: {delta}", release.name);
    let write = knives::jj::ReleaseWrite {
        source: Some(&release.commit),
        parents: &new_parents,
        measured,
        message: Some(&message),
        bookmark: Some(&release.name),
        publish_remote: Some(entry.publish_remote()),
        earlier: release.writes.commits(),
        operation: &operation,
    };
    let record = knives::jj::EditRecord {
        brought: &done.brought,
        trunk: Some(&release.trunk),
    };
    let mut candidate = knives::jj::edit_candidate(&fork.checkout.path, &write, record)?;
    let (mut losses, mut bases) = edit_losses(context, &candidate, (&provenance, &done.brought))?;
    // An advance loses the lines of each old tip that it replaces with a tip
    // built on it that the candidate lacks, beside R11's count of the new
    // tip: they join its losses, and the tips become loss references.
    let baseline = LazyCompositionBaseline::new(context.ledger, context.entry);
    let mut supersessions = release::SupersessionEvidence::default();
    let mut references =
        match replaced_tip_losses(context, &candidate, (&provenance, done), &baseline)? {
            Ok(tips) => {
                bases.extend(tips.readings);
                losses.extend(tips.losses);
                supersessions.extend(tips.supersessions);
                tips.references
            }
            Err(refusal) => {
                for line in refusal.into_iter().chain(bases) {
                    println!("{line}");
                }
                return Ok(Exit::Incomplete);
            }
        };
    let inherited_reading =
        inherited_edit_losses(context, &candidate, (&provenance, done), &baseline)?;
    bases.extend(inherited_reading.readings);
    supersessions.extend(inherited_reading.supersessions);
    // A kept member keeps its member role; an accepted line it lost against
    // a reference that only same-name supersession reached also makes it a
    // loss reference, so the next read does not charge that line again.
    for member in inherited_reading.superseded {
        if !references.contains(&member) {
            references.push(member);
        }
    }
    for inherited in inherited_reading.losses {
        if let Some(already) = losses
            .iter_mut()
            .find(|loss| loss.path == inherited.path && loss.label == inherited.label)
        {
            for line in inherited.lost {
                if !already.lost.contains(&line) {
                    already.lost.push(line);
                }
            }
            for range in inherited.word_step_skipped {
                if !already.word_step_skipped.contains(&range) {
                    already.word_step_skipped.push(range);
                }
            }
        } else {
            losses.push(inherited);
        }
    }
    bases.extend(supersessions.lines());
    preserve_inherited_fixes(
        (fork, opened),
        (&mut candidate, &done.parents),
        (
            context.ledger,
            &baseline,
            context.pins,
            release.inherited_predecessor.as_ref(),
        ),
        ("write", &release.name, None),
    )?;
    if !losses.is_empty() && context.allow_loss.is_none() {
        for line in refusal_lines(repo, &release.name, &losses)
            .into_iter()
            .chain(bases)
        {
            println!("{line}");
        }
        return Ok(Exit::Incomplete);
    }
    let verdict = Verdict::default()
        .write(&candidate.facts())
        .fact("the edit's plain-merge files", &candidate.plain_merged());
    let checked_unions = candidate.unions().to_vec();
    let (written, plain_merged, facts, staged) = match recording.pass() {
        Pass::Build => {
            let mut stage = knives::jj::Stage::new(&fork.checkout.path);
            let (written, plain_merged, facts) = candidate.stage(&mut stage)?;
            (
                Cow::Owned(written),
                Cow::Owned(plain_merged),
                Cow::Owned(facts),
                stage.finish(),
            )
        }
        Pass::Confirm(prepared) => (
            Cow::Borrowed(&prepared.carried.written),
            Cow::Borrowed(&prepared.carried.plain_merged),
            Cow::Borrowed(&prepared.carried.facts),
            None,
        ),
    };
    let event = edit_event(
        entry,
        opened,
        &EditRecord {
            release: &release.name,
            delta: &format!("{delta}{}", loss_event_text(&losses, context.allow_loss)),
            created: &facts.commit,
            change: &facts.change,
            provenance: &provenance,
            unions: &checked_unions,
            unchecked: context.unchecked,
            loss_references: &references,
            inherited_predecessor: release.inherited_predecessor.as_ref(),
        },
    )?;
    let held = opened.write_facts(&release.commit)?;
    let verdict = verdict
        .fact(
            "the release in hand",
            &(
                &release.name,
                held.change,
                held.parents,
                held.tree,
                held.description,
            ),
        )
        .fact("its publish remote's commit", &published)
        .fact("the edit losses", &losses)
        .fact("the member baselines", &bases)
        .fact("the same-name supersessions", &supersessions)
        .fact("the edit event", &event);
    match recording.pass() {
        Pass::Build => {
            recording.prepare(Prepared {
                writes: vec![(Namespace::Edits, written.commit.clone())],
                staged,
                verdict,
                report: Vec::new(),
                carried: PendingEdit {
                    written: written.into_owned(),
                    plain_merged: plain_merged.into_owned(),
                    facts: facts.into_owned(),
                    event,
                },
            });
            return Ok(Exit::Ok);
        }
        Pass::Confirm(_) => {}
    }
    drop((written, plain_merged, facts));
    let Some(confirmed) = recording.confirm(&verdict, &operation)? else {
        return Ok(Exit::Incomplete);
    };
    let PendingEdit {
        written,
        plain_merged,
        event,
        ..
    } = confirmed.carried;
    let reported = &*last.insert(release::ReportedWrite::read(
        &fork.checkout.path,
        written.commit.clone(),
    ));
    scribe_for(fork, context.bound)?.record(&event.draft())?;
    if let Some(target) = &done.uncarried {
        let shown_target = inline_human_text(target);
        if written.same_tree_as_source {
            println!(
                "{repo}: {shown_target} left the parent set of {}, and the release's content did \
                 not change",
                release.shown_name()
            );
        } else {
            println!(
                "{repo}: no remaining member carries {shown_target}'s content; the release loses \
                 it"
            );
        }
    }
    // The delta names branches read from the repository, and the reason the
    // caller gave; the ledger keeps it raw.
    println!(
        "{repo}: {} now has {} parent(s): {}",
        release.shown_name(),
        new_parents.len(),
        inline_human_text(delta)
    );
    report_replaced(repo, &release.name, &written);
    for line in plain_merged_lines(repo, &plain_merged)
        .into_iter()
        .chain(allowed_loss_lines(repo, &release.name, &losses))
        .chain(bases)
    {
        println!("{line}");
    }
    println!(
        "{}",
        release::conflict_report(&release.name, reported.conflicts(), &written.unions)
    );
    Ok(Exit::Ok)
}

/// The parent set that `done`, an edit, writes over `release`, the kept
/// release of plain commits among it where it composes on one
/// ([`ReleaseInHand::kept`]), and what the release's own change is measured
/// against ([`knives::jj::Measured`]).
///
/// What the release composes leaves its carriers out. An edit over a
/// release that merges a member onto its carrier and whose record keeps
/// members through that carrier ([`ReleaseInHand::through_carrier`]), of
/// whatever verb, composes every member afresh with its change, the kept
/// ones listed among its parents, as `done` lists them, and measures the
/// release against every member it held, so the write keeps the release's
/// own change over them, what it resolved over its members. An edit over a
/// recorded release of plain commits that changes none of its members, an
/// `include`, composes on the release: the release is the first parent,
/// labelled as a carrier, before each parent the edit brings in, so the
/// write descends from the commit the publish remote holds, and it is
/// measured against its own parent, the change of its last plain commit,
/// which the new parents hold through it. An edit that drops or moves one
/// of its members composes the members afresh with that change, as an edit
/// over any write does, with no plain commit among them, and measures the
/// release against the members its record keeps, so the write keeps the
/// plain commits' change over the carrier, as it keeps an `adopt`'s fix by
/// hand. A write composed afresh does not descend from the release, so its
/// push takes the fast-forward recipe, which gives it the release as a
/// carrier. An edit over any other release composes as it lists its
/// parents, measured against the release's parents less its carriers.
fn edit_parents<'r>(
    release: &'r ReleaseInHand,
    done: &EditDone,
) -> (
    Vec<CommitId>,
    Option<&'r CommitId>,
    knives::jj::Measured<'r>,
) {
    let without_carriers = knives::jj::Measured::WithoutCarriers(&release.carriers);
    let Some(kept) = &release.kept else {
        let measured = if release.through_carrier {
            knives::jj::Measured::Against(&release.parents)
        } else {
            without_carriers
        };
        return (done.parents.clone(), None, measured);
    };
    if !release
        .parents
        .iter()
        .all(|member| done.parents.contains(member))
    {
        return (
            done.parents.clone(),
            None,
            knives::jj::Measured::Against(&release.parents),
        );
    }
    let parents = std::iter::once(&kept.commit)
        .chain(
            done.parents
                .iter()
                .filter(|parent| !release.parents.contains(parent)),
        )
        .cloned()
        .collect();
    (parents, Some(&kept.commit), without_carriers)
}

/// Where spec R11's check and the measure of `knives release adopt` read a
/// member X of the release in hand from (spec R6). The release holds X as a
/// parent, so X is not carried by ancestry: a revision that the trunk
/// contains is read from the base that the way the trunk took it in gives.
pub(crate) enum HeldBase {
    /// Its fork point with the trunk, or with the first parent of the merge
    /// that took it in.
    Fork(CommitId),
    /// The trunk holds X on its first-parent line: the newest trunk commit
    /// below X's tip that another parent of the release holds. The output
    /// names it, since a parent that forks inside X's own commits gives a
    /// base inside X.
    Line(CommitId),
    /// A historical predecessor, selected from this reader's active evidence.
    Pinned(CommitId),
    /// The trunk holds X on its first-parent line, and no other parent of
    /// the release gives a base: no line of X is read, and the output says
    /// so.
    Unread,
}

impl HeldBase {
    /// X's base from `base`, the [`knives::jj::ChangeBase`] of `tip`, X's
    /// tip, against `trunk`. Where the trunk contains X, how the trunk took
    /// X in gives it ([`knives::jj::Repo::taken_in`]). On the trunk's
    /// first-parent line it is the newest commit of that line that one of
    /// `others`, the release's parents other than X, holds while it does not
    /// contain X's tip ([`knives::jj::Repo::line_base`]). A parent that
    /// contains X's tip, as a member that forks at or after X once a rebase
    /// moved it there, says nothing about where X began; X's tip itself is
    /// such a parent. So the base is never X's tip or the root commit.
    ///
    /// The borrowed `pins` are this reader's active historical evidence.
    pub(crate) fn read<'p>(
        (opened, pins): (&knives::jj::Repo, &knives::release_pins::Pins),
        (tip, trunk): (&CommitId, &CommitId),
        base: knives::jj::ChangeBase,
        others: impl IntoIterator<Item = &'p CommitId>,
    ) -> anyhow::Result<Self> {
        let unpinned = match base {
            knives::jj::ChangeBase::Fork(fork) => Self::Fork(fork),
            knives::jj::ChangeBase::Contained => match opened.taken_in(tip, trunk)? {
                knives::jj::TakenIn::Merged(fork) => Self::Fork(fork),
                knives::jj::TakenIn::OnTrunkLine => {
                    let mut holders = Vec::new();
                    for other in others {
                        if !opened.is_ancestor(tip, other)? {
                            holders.push(other.clone());
                        }
                    }
                    opened
                        .line_base(tip, &holders)?
                        .map_or(Self::Unread, Self::Line)
                }
            },
        };
        let ordinary = match &unpinned {
            Self::Fork(base) | Self::Line(base) | Self::Pinned(base) => base,
            Self::Unread => return Ok(Self::Unread),
        };
        Ok(pins
            .member_base(opened, (tip, trunk), ordinary)?
            .map_or(unpinned, Self::Pinned))
    }

    /// The commit that X's change is read from; `None` where no line of X
    /// is read.
    pub(crate) fn into_commit(self) -> Option<CommitId> {
        match self {
            Self::Fork(base) | Self::Line(base) | Self::Pinned(base) => Some(base),
            Self::Unread => None,
        }
    }

    /// The line that the check or the measure prints for `member`, X's
    /// label, in `release`, after its own lines: the base it read X from, or
    /// that it read no line of X. None for a fork point. The label and the
    /// release are read from the repository, so each is escaped.
    pub(crate) fn line(&self, member: &str, release: &str) -> Option<String> {
        match self {
            Self::Fork(_) => None,
            Self::Pinned(base) => Some(format!(
                "  {}: read from {}, the base a Historical record gives it",
                inline_human_text(member),
                base
            )),
            Self::Line(base) => Some(format!(
                "  {}: read from {}, the newest trunk commit below it that another parent of {} \
                 holds",
                inline_human_text(member),
                base.short(),
                inline_human_text(release)
            )),
            Self::Unread => Some(format!(
                "  {}: its lines are not read: the trunk holds it on its first-parent line, and \
                 every other parent of {} holds it or no trunk commit below it",
                inline_human_text(member),
                inline_human_text(release)
            )),
        }
    }
}

/// Spec R11's check of `candidate`
/// ([`knives::jj::EditCandidate::lost_lines`]), and the lines that say
/// where a member that the trunk holds on its first-parent line was read
/// from ([`HeldBase::line`]). Each remaining member is a parent of
/// `provenance`, named as the release's description names it, the members
/// that the release in hand keeps through its carrier among them as any
/// member ([`ReleaseInHand::parents`]), and read from its base by spec R6 to
/// its tip ([`HeldBase`]); on the trunk's first-parent line the release in
/// hand's members other than the member, its carriers and a kept release of
/// plain commits among them, at its old tip and at its new one, give that
/// base. A member that no other parent gives a base is not read. `brought`
/// gives each parent the edit brings in, with the one it replaces for an
/// advance. An advanced member whose old tip no other parent gives a base
/// brings in all of its change.
fn edit_losses(
    context: &EditContext<'_>,
    candidate: &knives::jj::EditCandidate<'_>,
    (provenance, brought): (&[(String, CommitId)], &[BroughtParent]),
) -> anyhow::Result<(Vec<knives::jj::EditLoss>, Vec<String>)> {
    let (opened, release) = (context.opened, context.release);
    let trunk = opened.resolve_commit(&context.entry.trunk_ref())?;
    let mut members = Vec::with_capacity(provenance.len());
    let mut bases = Vec::new();
    for (label, tip) in provenance {
        let replaced = brought
            .iter()
            .find(|(new, _)| new == tip)
            .map(|(_, old)| old.as_ref());
        let old = replaced.flatten();
        let others = move || {
            release
                .parents
                .iter()
                .chain(&release.carriers)
                .chain(release.kept.as_ref().map(|kept| &kept.commit))
                .filter(move |parent| Some(*parent) != old)
        };
        let change_base = opened.change_base(tip, &trunk)?;
        let base = HeldBase::read((opened, context.pins), (tip, &trunk), change_base, others())?;
        bases.extend(base.line(label, &release.name));
        let Some(base) = base.into_commit() else {
            continue;
        };
        let brought = match replaced {
            None => knives::jj::Brought::Nothing,
            Some(None) => knives::jj::Brought::Whole,
            Some(Some(old)) => {
                let change_base = opened.change_base(old, &trunk)?;
                let old_base =
                    HeldBase::read((opened, context.pins), (old, &trunk), change_base, others())?;
                old_base
                    .into_commit()
                    .map_or(knives::jj::Brought::Whole, |old_base| {
                        knives::jj::Brought::Since(old_base, old.clone())
                    })
            }
        };
        members.push(knives::jj::EditMember {
            label: label.as_str(),
            change: (base, tip.clone()),
            brought,
        });
    }
    let losses = candidate.lost_lines(&members)?;
    let mut named = std::collections::BTreeSet::new();
    for loss in &losses {
        if named.insert(&loss.label) {
            bases.push(format!(
                "  {}: edit reference {} at {}",
                inline_human_text(&loss.label),
                inline_human_text(&release.name),
                release.commit
            ));
        }
    }
    drop(named);
    Ok((losses, bases))
}

/// What an `advance` records of the old tips that it replaces
/// ([`replaced_tip_losses`]).
struct ReplacedTips {
    /// The lines of each old tip that the write loses, by path, as R11's
    /// count names a member's ([`knives::jj::EditLoss`]).
    losses: Vec<knives::jj::EditLoss>,
    /// The old tips its pass reads, each that its new tip holds in its
    /// history, whether or not the write loses a line of it; which no
    /// member parent of the write is and one holds in its history: its loss
    /// references ([`knives::release_model::superseded_tips`]).
    references: Vec<CommitId>,
    /// Evidence lines of old tips read through the shared stand-in rule.
    readings: Vec<String>,
    /// The same-name supersessions the old tips' references used.
    supersessions: release::SupersessionEvidence,
}

/// What [`read_kept_members`] read of the members a release keeps without
/// merging them.
#[derive(Default)]
pub(crate) struct KeptReadings {
    /// The lines the subject loses of them, by label ([`tip_losses`]).
    pub(crate) losses: Vec<knives::jj::EditLoss>,
    /// The lines that say where each was read from.
    pub(crate) readings: Vec<String>,
    /// Each kept member that loses a line read against a reference only
    /// same-name supersession reached, once: a write that accepts that loss
    /// keeps it as a loss reference too.
    pub(crate) superseded: Vec<CommitId>,
    /// The same-name supersessions those references used.
    pub(crate) supersessions: release::SupersessionEvidence,
    /// Each kept member whose lines were read: one with no base is not.
    pub(crate) compared: Vec<CommitId>,
}

/// R11 compares with the tree in hand. A Historical kept member also needs
/// its recorded listing reference when a member rewrite changed that tree:
/// each member the release keeps without merging it
/// ([`ReleaseInHand::unmerged`]) that `done` keeps is read against it where
/// the candidate loses a line of it ([`read_kept_members`]).
fn inherited_edit_losses(
    context: &EditContext<'_>,
    candidate: &knives::jj::EditCandidate<'_>,
    (provenance, done): (&[(String, CommitId)], &EditDone),
    baseline: &LazyCompositionBaseline<'_>,
) -> anyhow::Result<KeptReadings> {
    let release = context.release;
    if release.inherited_predecessor.is_none() || release.unmerged().is_empty() {
        return Ok(KeptReadings::default());
    }
    let opened = context.opened;
    let trunk = opened.resolve_commit(&context.entry.trunk_ref())?;
    let kept = release
        .unmerged()
        .iter()
        .filter(|member| done.parents.contains(member))
        .map(|member| {
            let label = provenance
                .iter()
                .find(|(_, tip)| tip == member)
                .map_or_else(|| member.short(), |(label, _)| label.as_str());
            (label, member)
        });
    read_kept_members(
        (opened, context.pins, baseline),
        (
            &release.name,
            &trunk,
            release.parents.iter().chain(&release.carriers),
        ),
        kept,
        (
            |label: &str, change: (&CommitId, &CommitId)| candidate.member_lines(label, change),
            ReadReference::WhereLost,
            |_: &str, member: &CommitId, write: Option<&RecordedCut>| {
                write.map_or_else(
                    || anyhow::anyhow!("kept member {member} has no recorded listing reference"),
                    |write| {
                        anyhow::anyhow!(
                            "kept member {member} cannot be read against {} of {}. {}",
                            release::described_write(&write.as_write()),
                            write.name,
                            release::UNREAD_REFERENCE
                        )
                    },
                )
            },
        ),
    )
}

/// Each line of an old tip O of a member that `done`, an `advance`,
/// replaces with a new tip that holds O in its history, that `candidate`
/// lacks: R11's count reads the new tip alone ([`edit_losses`]).
///
/// O is read as the composition gate reads a recorded member: its own
/// change from its base by spec R6, against the candidate, carried forward
/// against its reference, the newest recorded write of the series that
/// lists it ([`release::read_against_reference`]), never against the
/// release in hand, which can be an older write than that one. A line that
/// the reference already lacked is not lost again, and a path that the
/// reading cannot read, at a conflict, is a person's ([`lost_by_write`]).
/// Each lost line is named by path under `<branch>@<O>`, as R11's count
/// names a member's, so the edit refuses it, or records it as `include
/// --allow-loss` records a loss. Each O read is a loss reference of the
/// write, whether or not it lost a line: at a path the write leaves
/// conflicted the reading charges nothing, and the `adopt` that records
/// the person's resolution there reads O against it
/// ([`super::release_adopt`]). A tip that no new tip holds in its history,
/// as one that `--from` names for a branch rebuilt with `jj duplicate`, is
/// not read and is no loss reference: no member of the write carries it.
/// `Err` is the refusal where this
/// repository does not hold O's reference, no stand-in proves its
/// composition, and no later published write of its name supersedes it
/// ([`release::MemberReference::Superseded`]): it names that write and its
/// fetch, as the gate names an unread member, and no `--allow-loss` lets
/// the write through ([`unread_tip_lines`]).
fn replaced_tip_losses(
    context: &EditContext<'_>,
    candidate: &knives::jj::EditCandidate<'_>,
    (provenance, done): (&[(String, CommitId)], &EditDone),
    baseline: &LazyCompositionBaseline<'_>,
) -> anyhow::Result<Result<ReplacedTips, Vec<String>>> {
    let opened = context.opened;
    let mut tips = ReplacedTips {
        losses: Vec::new(),
        references: Vec::new(),
        readings: Vec::new(),
        supersessions: release::SupersessionEvidence::default(),
    };
    let replaced: Vec<(&CommitId, &CommitId)> = done
        .brought
        .iter()
        .filter_map(|(new, old)| old.as_ref().map(|old| (new, old)))
        .collect();
    if replaced.is_empty() {
        return Ok(Ok(tips));
    }
    let trunk = opened.resolve_commit(&context.entry.trunk_ref())?;
    let mut read_tips = Vec::new();
    let mut superseded = Vec::new();
    for (new, old) in replaced {
        if !opened.is_ancestor(old, new)? {
            continue;
        }
        read_tips.push(old);
        let label = provenance.iter().find(|(_, tip)| tip == new).map_or_else(
            || old.short().to_owned(),
            |(source, _)| format!("{source}@{}", old.short()),
        );
        let ordinary = opened.unpinned_member_base(old, &trunk, &done.parents)?;
        let base = context
            .pins
            .member_base(opened, (old, &trunk), &ordinary)?
            .unwrap_or(ordinary);
        let mut lines = candidate.member_lines(&label, (&base, old))?;
        if !lines.lost.iter().any(lost_by_write) {
            continue;
        }
        let read =
            release::read_against_reference(opened, baseline.get(), (old, &base), &mut lines)?;
        let (listing, unread) = match read {
            release::MemberReference::Held(write) => (Some(write), None),
            release::MemberReference::StandIn(stand_in) => {
                tips.readings.push(release::stand_in_line(old, stand_in));
                (Some(stand_in.listing), None)
            }
            release::MemberReference::Unlisted => (None, None),
            release::MemberReference::Absent(write)
            | release::MemberReference::AbsentNewest(write) => (None, Some(write)),
            // The evidence names the effective reference itself.
            release::MemberReference::Superseded(resolved) => {
                let effective = resolved.effective;
                tips.supersessions.record(old, resolved);
                match effective {
                    release::EffectiveReference::Held(_) | release::EffectiveReference::Zero => {
                        (None, None)
                    }
                    release::EffectiveReference::StandIn(stand_in) => {
                        tips.readings.push(release::stand_in_line(old, stand_in));
                        (None, None)
                    }
                    release::EffectiveReference::Absent(write) => (None, Some(write)),
                }
            }
        };
        if let Some(write) = unread {
            let mut refusal = unread_tip_lines(context, (&label, write), &lines);
            refusal.extend(tips.supersessions.lines());
            return Ok(Err(refusal));
        }
        if lines.lost.iter().any(lost_by_write)
            && let Some(write) = listing
        {
            tips.readings.push(format!(
                "  {}: {}, its newest listing write",
                inline_human_text(&label),
                release::read_against_text(&write.as_write(), &write.name)
            ));
        }
        let lost = tip_losses(&label, &lines);
        if !lost.is_empty() && tips.supersessions.used_for(old) {
            superseded.push(old.clone());
        }
        tips.losses.extend(lost);
    }
    tips.references = knives::release_model::superseded_tips(opened, read_tips, &done.parents)?;
    for tip in superseded {
        if !tips.references.contains(&tip) {
            tips.references.push(tip);
        }
    }
    Ok(Ok(tips))
}

/// Whether `lost`, an entry of the reading of an old tip that an `advance`
/// replaces ([`replaced_tip_losses`]), is a line the write loses: one its
/// reference did not already lack ([`Lost::carried_forward`]), and one the
/// reading could read, not a path at an unresolved conflict nor a file the
/// tip adds that the candidate changed, which are a person's.
const fn lost_by_write(lost: &Lost) -> bool {
    !lost.carried_forward && !matches!(lost.kind, LostKind::Conflict | LostKind::AddedFileChanged)
}

/// The lines of `lines`, the reading of an old tip that an `advance`
/// replaces, that the write loses ([`lost_by_write`]), by path in the
/// reading's order, each named `label`, as R11's count names the lines it
/// counts of a member at a path ([`knives::jj::EditLoss`]).
pub(crate) fn tip_losses(label: &str, lines: &MemberLines) -> Vec<knives::jj::EditLoss> {
    let mut losses: Vec<knives::jj::EditLoss> = Vec::new();
    for lost in lines.lost.iter().filter(|lost| lost_by_write(lost)) {
        match losses.iter_mut().find(|loss| loss.path == lost.path) {
            Some(loss) => loss.lost.push(lost.clone()),
            None => losses.push(knives::jj::EditLoss {
                path: lost.path.clone(),
                label: label.to_owned(),
                lost: vec![lost.clone()],
                word_step_skipped: lines
                    .word_step_skipped
                    .iter()
                    .filter(|range| range.path == lost.path)
                    .cloned()
                    .collect(),
            }),
        }
    }
    losses
}

/// One edit's or adopt's composition baseline, shared by its loss and fix
/// readers. The ledger is read at most once, only where a reader needs a
/// recorded reference.
pub(crate) struct LazyCompositionBaseline<'a> {
    entries: &'a [knives::ledger::Entry],
    entry: &'a knives::config::RepoEntry,
    read: std::cell::OnceCell<CompositionBaseline<'a>>,
}

impl<'a> LazyCompositionBaseline<'a> {
    pub(crate) const fn new(
        entries: &'a [knives::ledger::Entry],
        entry: &'a knives::config::RepoEntry,
    ) -> Self {
        Self {
            entries,
            entry,
            read: std::cell::OnceCell::new(),
        }
    }

    /// Read the ledger on first use and share that baseline with every reader.
    pub(crate) fn get(&self) -> &CompositionBaseline<'a> {
        self.read
            .get_or_init(|| CompositionBaseline::read(self.entries, self.entry, None))
    }
}

/// Where [`read_kept_members`] reads a kept member against its listing
/// reference: the part of the reading where an edit and an `adopt` differ.
#[derive(Clone, Copy)]
pub(crate) enum ReadReference {
    /// Where the subject loses a line of the member ([`lost_by_write`]), as
    /// an edit reads it ([`inherited_edit_losses`]).
    WhereLost,
    /// Where the subject lacks the member's lines ([`Reading::Missing`]),
    /// as an `adopt` reads it.
    WhereMissing,
}

/// The lines that a subject loses of each of `kept`, by label: the members
/// that a release with an inherited predecessor keeps without merging them
/// as parents. Beside them, the lines that say where each was read from.
///
/// Each member is read from its base by spec R6 to its tip ([`HeldBase`]),
/// on the trunk's first-parent line the base that one of `others`, the
/// release's other parents, gives, by `read_lines`. Where `read_reference`
/// says so, it is read against its listing reference too
/// ([`release::read_against_reference`]): a line that reference already
/// lacked is not lost again. Its lost lines are named as an old tip's
/// ([`tip_losses`]). Where this repository does not hold that reference, no
/// stand-in proves its composition and no later published write of its
/// name supersedes it, or no write lists the member, the
/// reading fails with `refusal`'s error, given the member's label, its
/// commit and that write, `None` where no write lists it. Same-name
/// supersession's zero outcome is no such refusal: it carries nothing
/// forward. `name` is the release's name, and `trunk` its trunk.
pub(crate) fn read_kept_members<'m, 'p>(
    (opened, pins, baseline): (
        &knives::jj::Repo,
        &knives::release_pins::Pins,
        &LazyCompositionBaseline<'_>,
    ),
    (name, trunk, others): (
        &str,
        &CommitId,
        impl IntoIterator<Item = &'p CommitId> + Clone,
    ),
    kept: impl IntoIterator<Item = (&'m str, &'m CommitId)>,
    (read_lines, read_reference, refusal): (
        impl Fn(&str, (&CommitId, &CommitId)) -> Result<MemberLines, knives::jj::JjError>,
        ReadReference,
        impl Fn(&str, &CommitId, Option<&RecordedCut>) -> anyhow::Error,
    ),
) -> anyhow::Result<KeptReadings> {
    let mut read = KeptReadings::default();
    for (label, member) in kept {
        let change_base = opened.change_base(member, trunk)?;
        let base = HeldBase::read((opened, pins), (member, trunk), change_base, others.clone())?;
        read.readings.extend(base.line(label, name));
        let Some(base) = base.into_commit() else {
            continue;
        };
        read.compared.push(member.clone());
        let mut lines = read_lines(label, (&base, member))?;
        let against_reference = match read_reference {
            ReadReference::WhereLost => lines.lost.iter().any(lost_by_write),
            ReadReference::WhereMissing => lines.reading == Reading::Missing,
        };
        if against_reference {
            let unread = match release::read_against_reference(
                opened,
                baseline.get(),
                (member, &base),
                &mut lines,
            )? {
                release::MemberReference::Held(write) => {
                    read.readings.push(format!(
                        "  {}@{}: kept member {}",
                        inline_human_text(label),
                        member.short(),
                        release::read_against_text(&write.as_write(), &write.name)
                    ));
                    None
                }
                release::MemberReference::StandIn(stand_in) => {
                    read.readings.push(release::stand_in_line(member, stand_in));
                    None
                }
                release::MemberReference::Absent(write)
                | release::MemberReference::AbsentNewest(write) => Some(Some(write)),
                release::MemberReference::Unlisted => Some(None),
                // The evidence names the effective reference; the zero
                // outcome carries nothing forward and is no `Unlisted`.
                release::MemberReference::Superseded(resolved) => {
                    let effective = resolved.effective;
                    read.supersessions.record(member, resolved);
                    match effective {
                        release::EffectiveReference::Held(_)
                        | release::EffectiveReference::Zero => None,
                        release::EffectiveReference::StandIn(stand_in) => {
                            read.readings.push(release::stand_in_line(member, stand_in));
                            None
                        }
                        release::EffectiveReference::Absent(write) => Some(Some(write)),
                    }
                }
            };
            if let Some(write) = unread {
                // What the reading proved stays visible beside the refusal.
                for line in read.supersessions.lines() {
                    println!("{line}");
                }
                return Err(refusal(label, member, write));
            }
        }
        let lost = tip_losses(label, &lines);
        if !lost.is_empty()
            && read.supersessions.used_for(member)
            && !read.superseded.contains(member)
        {
            read.superseded.push(member.clone());
        }
        read.losses.extend(lost);
    }
    Ok(read)
}

/// Preserve inherited fixes through member rewrites as cut does, for a
/// release with active historical evidence: `pins`, or an inherited
/// predecessor. An adopt may replace a fix only at a path its existing
/// hand-change measure reviewed.
pub(crate) fn preserve_inherited_fixes<'a>(
    (fork, opened): (&Fork<'_>, &knives::jj::Repo),
    (subject, members): (&mut impl knives::jj::CompositionTree, &[CommitId]),
    (ledger, baseline, pins, inherited_predecessor): (
        &'a [knives::ledger::Entry],
        &LazyCompositionBaseline<'a>,
        &knives::release_pins::Pins,
        Option<&CommitId>,
    ),
    (verb, name, reviewed): (&str, &str, Option<&knives::jj::ResolutionChanges>),
) -> anyhow::Result<()> {
    if pins.is_empty() && inherited_predecessor.is_none() {
        return Ok(());
    }
    let tips = opened.bookmark_tips()?;
    let writes = knives::release_model::series_writes(ledger, &fork.entry.release_scheme(), None);
    let fixes = release::adopted_fixes(opened, fork.entry, (ledger, &tips), &writes)?;
    let baseline = baseline.get();
    let check = release::uncarried_recorded_fixes(
        (opened, subject),
        &fork.checkout.path,
        (baseline, members, &fixes),
        &tips,
    )?;
    if check.absent_write
        && let Some(write) = &baseline.newest_write
    {
        anyhow::bail!(
            "refusing to {verb} {name}: newest recorded reference {} of {} is not held here",
            write.commit,
            write.name
        );
    }
    let measured = |path: &String| {
        reviewed
            .is_some_and(|changes| changes.resolved.contains(path) || changes.beyond.contains(path))
    };
    for fix in check.dropped_fixes {
        for file in fix.files {
            if measured(&file.path) {
                continue;
            }
            let reference = match file.reference {
                release::FixReference::Write(commit) => format!("recorded write {commit}"),
                release::FixReference::Unread { name, commit } => {
                    format!("unread recorded write {commit} of {name}")
                }
                release::FixReference::Conflicted => {
                    "no unconflicted recorded reference".to_owned()
                }
            };
            anyhow::bail!(
                "refusing to {verb} {name}: retained fix {} of {} is not carried at {}. \
                 Its reference is {reference}. No event was appended",
                fix.commit,
                fix.name,
                file.path
            );
        }
    }
    for fix in check.undecided_fixes {
        for file in fix.files {
            if !measured(&file.path) {
                let path = inline_human_text(&file.path);
                let title = format!(
                    "the fix by hand of {}'s adopt {}",
                    inline_human_text(&fix.name),
                    fix.commit
                );
                let reason =
                    super::release_cut::undecided_line(&fork.name, (&path, &title), &file.why);
                anyhow::bail!("refusing to {verb} {name}: {reason}. No event was appended");
            }
        }
    }
    Ok(())
}

/// The refusal of an `advance` whose old tip, `label`, lacks lines in the
/// candidate, `lines`, where this repository does not hold `write`, the
/// newest recorded write that lists the tip ([`replaced_tip_losses`]): as
/// the composition gate names an unread member, the write, that no older
/// write stands in for it, and its fetch by `knives sync`, knives' own
/// fetch, which also brings the writes the publish remote keeps, with each
/// line the candidate lacks between. The release, the write's release and
/// commit, and the tip's label and lines are read from the repository and
/// the ledger, so each is escaped.
fn unread_tip_lines(
    context: &EditContext<'_>,
    (label, write): (&str, &RecordedCut),
    lines: &MemberLines,
) -> Vec<String> {
    let repo = context.repo;
    let described = release::described_write(&write.as_write());
    let open: Vec<Lost> = lines
        .lost
        .iter()
        .filter(|lost| lost_by_write(lost))
        .cloned()
        .collect();
    let mut refusal = vec![format!(
        "{repo}: refusing to write {}: it lacks lines of {}, the old tip of a member it \
         replaces, that {} of {} lists, the newest recorded write that lists it; {}; nothing written",
        context.release.shown_name(),
        inline_human_text(label),
        inline_human_text(&described),
        inline_human_text(&write.name),
        release::UNREAD_REFERENCE
    )];
    refusal.extend(release::lost_lines(
        (&open, &lines.word_step_skipped),
        release::LOST_LINE_INDENT,
    ));
    refusal.push(format!(
        "{repo}: fetch {} with `knives sync`, then run the advance again",
        inline_human_text(write.commit.short())
    ));
    refusal
}

/// The lines an edit prints when spec R11's check counts lines of a
/// remaining member that its write would lose: for each path and member,
/// that it refuses and writes nothing, then each counted line; then the
/// remedy. The release, each path, member and line are read from the
/// repository, so each is escaped.
fn refusal_lines(repo: &RepoName, release: &str, losses: &[knives::jj::EditLoss]) -> Vec<String> {
    let shown_release = inline_human_text(release);
    let mut lines = loss_lines(losses, |path, member| {
        format!(
            "{repo}: refusing to write {shown_release}: {path} would lose {member}'s lines; \
             nothing written"
        )
    });
    lines.push(format!(
        "{repo}: run the edit again with `--allow-loss <reason>`, put the named lines back by \
         hand, and record that with `knives release adopt {} --why <reason>`",
        shell_word(release)
    ));
    lines
}

/// The lines an `--allow-loss` edit prints for the lines it wrote without:
/// for each path and member, that they are lost by this write, then each
/// line; then how to put them back. Nothing where it lost none. Each text
/// is read from the repository, so it is escaped.
pub(crate) fn allowed_loss_lines(
    repo: &RepoName,
    release: &str,
    losses: &[knives::jj::EditLoss],
) -> Vec<String> {
    if losses.is_empty() {
        return Vec::new();
    }
    let mut lines = loss_lines(losses, |path, member| {
        format!("{repo}: {path}: {member}'s lines lost by this write (--allow-loss)")
    });
    lines.push(format!(
        "{repo}: put the named lines back by hand and record that with `knives release adopt {} \
         --why <reason>`",
        shell_word(release)
    ));
    lines
}

/// For each path and member of `losses`, the line `header` makes of the
/// path and the member's label, each escaped, then each of the member's
/// lines lost there ([`release::lost_lines`]).
pub(crate) fn loss_lines(
    losses: &[knives::jj::EditLoss],
    header: impl Fn(&str, &str) -> String,
) -> Vec<String> {
    let mut lines = Vec::new();
    for loss in losses {
        lines.push(header(
            &inline_human_text(&loss.path),
            &inline_human_text(&loss.label),
        ));
        lines.extend(release::lost_lines(
            (&loss.lost, &loss.word_step_skipped),
            release::LOST_LINE_INDENT,
        ));
    }
    lines
}

/// `; lost: <path> (<member>: <n> line(s))` for each path and member whose
/// lines an `--allow-loss` write lost, then `; why lost: <reason>`; nothing
/// where it lost none, or where no reason allowed a loss. An edit's event
/// holds it after its delta and before its parents ([`edit_event`]).
/// The ledger keeps each text raw.
pub(crate) fn loss_event_text(losses: &[knives::jj::EditLoss], reason: Option<&str>) -> String {
    use std::fmt::Write as _;
    let Some(reason) = reason.filter(|_| !losses.is_empty()) else {
        return String::new();
    };
    let mut text = String::new();
    for loss in losses {
        // Writing to a String does not fail.
        let _ = write!(
            text,
            "; lost: {} ({}: {} line(s))",
            loss.path,
            loss.label,
            loss.lost.len()
        );
    }
    let _ = write!(text, "; why lost: {reason}");
    text
}

/// The lines an edit prints for each file its write put as the plain merge
/// of the new parents (spec R11): that it did, and whether the file holds a
/// conflict; then, where the release had also changed lines outside the
/// conflict there, that this hand change was not carried. A path is read
/// from the tree, so it is escaped.
fn plain_merged_lines(repo: &RepoName, files: &[knives::jj::PlainMergedFile]) -> Vec<String> {
    let mut lines = Vec::new();
    for file in files {
        let path = inline_human_text(&file.path);
        let left = if file.conflicted {
            "which leaves a conflict"
        } else {
            "with no conflict"
        };
        lines.push(format!(
            "{repo}: {path}: written as the plain merge of the new parents (the resolution \
             answers another conflict), {left}"
        ));
        if file.hand_change_left_out {
            lines.push(format!(
                "{repo}: {path}: the hand change outside the resolved conflict was not carried"
            ));
        }
    }
    lines
}

/// One line on the commit a release write replaced under `release`: abandoned,
/// or kept with what rests on it. Silent when the write replaced nothing.
pub(crate) fn report_replaced(
    repo: &RepoName,
    release: &str,
    written: &knives::jj::ReleaseWritten,
) {
    for line in replaced_lines(repo, release, written) {
        println!("{line}");
    }
}

/// The lines [`report_replaced`] prints. The release is a name read from the
/// repository, and what keeps the old commit (`what_keeps`, src/jj.rs) names
/// bookmarks, tags and jj workspaces, so each is escaped.
fn replaced_lines(
    repo: &RepoName,
    release: &str,
    written: &knives::jj::ReleaseWritten,
) -> Vec<String> {
    let shown_release = inline_human_text(release);
    let mut lines = Vec::new();
    if let Some(replaced) = &written.replaced {
        let old = replaced.commit.short();
        lines.push(replaced.kept.as_ref().map_or_else(
            || format!("{repo}: abandoned {old}, the {shown_release} commit this write replaced"),
            |reason| {
                format!(
                    "{repo}: note: kept {old}, the {shown_release} commit this write replaced: {}",
                    inline_human_text(reason)
                )
            },
        ));
    }
    lines.extend(abandoned_earlier_lines(
        repo,
        release,
        &written.abandoned_earlier,
    ));
    lines.extend(hidden_lines(repo, release, &written.hidden));
    lines
}

/// One line per earlier write of `release` abandoned because nothing rests on
/// it any more.
pub(crate) fn report_abandoned_earlier(
    repo: &RepoName,
    release: &str,
    abandoned: &[knives::ids::CommitId],
) {
    for line in abandoned_earlier_lines(repo, release, abandoned) {
        println!("{line}");
    }
}

fn abandoned_earlier_lines(
    repo: &RepoName,
    release: &str,
    abandoned: &[knives::ids::CommitId],
) -> Vec<String> {
    let shown_release = inline_human_text(release);
    abandoned
        .iter()
        .map(|commit| {
            format!(
                "{repo}: abandoned {}, an earlier {shown_release} commit nothing rests on any more",
                commit.short()
            )
        })
        .collect()
}

/// One line per head a write left that nothing held, and abandoned in the
/// same operation (`hide_exposed`, src/jj.rs).
pub(crate) fn report_hidden(repo: &RepoName, release: &str, hidden: &[knives::jj::HiddenHead]) {
    for line in hidden_lines(repo, release, hidden) {
        println!("{line}");
    }
}

fn hidden_lines(repo: &RepoName, release: &str, hidden: &[knives::jj::HiddenHead]) -> Vec<String> {
    let shown_release = inline_human_text(release);
    hidden
        .iter()
        .map(|head| {
            let commit = head.commit.short();
            head.superseded_by.as_ref().map_or_else(
                || {
                    format!(
                        "{repo}: abandoned {commit}, an earlier {shown_release} commit this write \
                         left a head nothing holds"
                    )
                },
                |by| {
                    format!(
                        "{repo}: abandoned {commit}, which this write left a head nothing holds; \
                         its rewrite {} is visible",
                        by.short()
                    )
                },
            )
        })
        .collect()
}

/// Every earlier write of `release` ([`EarlierWrites`]): the fork's ledger's
/// writes of the name, with the publish remote's commit of it in `opened`'s
/// view only where it is one.
pub(crate) fn release_writes(
    fork: &Fork<'_>,
    opened: &knives::jj::Repo,
    release: &str,
) -> anyhow::Result<EarlierWrites> {
    Ok(ledger_and_release_writes(fork, opened, release)?.1)
}

/// The fork's ledger, with the writes of each fixed release branch in the
/// order of their history ([`knives::release_model::order_writes_by_history`]),
/// and every earlier write of `release` read from it ([`release_writes`]):
/// what reads the release in hand's members
/// ([`knives::release_model::read_release_in_hand`]).
pub(crate) fn ledger_and_release_writes(
    fork: &Fork<'_>,
    opened: &knives::jj::Repo,
    release: &str,
) -> anyhow::Result<(Vec<knives::ledger::Entry>, EarlierWrites)> {
    let mut entries = Ledger::for_fork(fork).read()?.entries;
    knives::release_model::order_writes_by_history(
        opened,
        &fork.entry.release_scheme(),
        &mut entries,
    )?;
    let published = opened
        .bookmark_tips()?
        .remove(&knives::ids::BookmarkRef::Remote {
            branch: BranchName::new(release),
            remote: knives::ids::RemoteName::new(fork.entry.publish_remote()),
        });
    let writes = EarlierWrites::read(opened, release, &entries, published.as_ref())?;
    Ok((entries, writes))
}

/// What one release edit wrote: the name, the delta with the loss an
/// `--allow-loss` write recorded after it ([`loss_event_text`]), the new
/// merge with its change id, its parent set with the branch each parent came
/// from, the release logs it unioned, the mark of a release in hand knives
/// could not check ([`release::unchecked_suffix`]), and the old tips its
/// pass reads that it keeps as loss references.
pub(crate) struct EditRecord<'a> {
    pub(crate) release: &'a str,
    /// The delta, then `; lost: …` and `; why lost: …` where an
    /// `--allow-loss` write recorded a loss.
    pub(crate) delta: &'a str,
    pub(crate) created: &'a knives::ids::CommitId,
    pub(crate) change: &'a knives::ids::ChangeId,
    pub(crate) provenance: &'a [(String, knives::ids::CommitId)],
    pub(crate) unions: &'a [knives::jj::UnionedFile],
    pub(crate) unchecked: &'a str,
    /// The old tips of members that an `advance` replaced with tips built
    /// on them, each its pass reads ([`replaced_tip_losses`]), whether or
    /// not it records a lost line: the event keeps each as a loss reference
    /// ([`knives::ledger::Entry::loss_references`]), never as a member or
    /// evidence. Empty for every other edit.
    pub(crate) loss_references: &'a [knives::ids::CommitId],
    pub(crate) inherited_predecessor: Option<&'a CommitId>,
}

/// The edit's parent set goes to the ledger the way a cut's does, so a later
/// `advance` or `include` can still tell which parent is which branch after a
/// rebase that left no ancestry or change id behind. Like a cut event, it names
/// the written commit, its change id and its parents, and the commit leads the
/// evidence: it is the position `audit` holds the release against. The release
/// logs the edit unioned close the text ([`union_event_text`]). The loss an
/// `--allow-loss` write recorded ends the delta, before the parents, and
/// each old tip its pass read is kept as a loss reference
/// ([`EditRecord::loss_references`]). A parent
/// the provenance names as an earlier write of the release, a kept release
/// of plain commits ([`apply_edit`]), is recorded under that carrier label
/// alone, as a cut and an `adopt` record a carrier, so no reader takes it
/// for a member of a branch whose bookmark shares its commit. The event is
/// built before its write is visible, so a confirming pass compares the
/// whole event before it moves any bookmark or appends anything.
pub(crate) fn edit_event(
    entry: &knives::config::RepoEntry,
    opened: &knives::jj::Repo,
    record: &EditRecord<'_>,
) -> anyhow::Result<EventDraft> {
    let parents: Vec<CommitId> = record
        .provenance
        .iter()
        .map(|(_, commit)| commit.clone())
        .collect();
    let label = carrier_label(record.release);
    let mut recorded = recorded_parents(opened, entry, &parents)?;
    for (parent, (source, _)) in recorded.iter_mut().zip(record.provenance) {
        if *source == label {
            parent.branches = vec![label.clone()];
        }
    }
    Ok(EventDraft {
        subject: Some(record.release.to_owned()),
        historical: None,
        inherited_predecessor: record.inherited_predecessor.map(ToString::to_string),
        evidence: std::iter::once(record.created.as_str().to_owned())
            .chain(parents.iter().map(|commit| commit.as_str().to_owned()))
            .collect(),
        parents: recorded,
        loss_references: record
            .loss_references
            .iter()
            .map(|tip| tip.as_str().to_owned())
            .collect(),
        fix_files: Vec::new(),
        text: format!(
            "{}{}{}",
            edit_event_text(
                record.release,
                (record.created, record.change),
                record.provenance,
                record.delta
            ),
            union_event_text(record.unions),
            record.unchecked
        ),
    })
}

/// An edit event's text through its parents: `edited <release> as <commit>
/// (change <id>) with <n> parent(s): <delta>; parents: <provenance>`. A
/// write's unions and its unchecked mark close the text after it. The delta
/// an edit's event holds ends with the loss an `--allow-loss` write
/// recorded ([`apply_edit`]), so a reason that holds `; unchecked: …` or
/// `; parents: …` is never read as the event's mark or its parents.
pub(crate) fn edit_event_text(
    release: &str,
    (created, change): (&knives::ids::CommitId, &knives::ids::ChangeId),
    provenance: &[(String, knives::ids::CommitId)],
    delta: &str,
) -> String {
    format!(
        "edited {release} as {} (change {}) with {} parent(s): {delta}; parents: {}",
        created.short(),
        change.short(),
        provenance.len(),
        members_event_text(provenance)
    )
}

/// `; union: CHANGELOG.md, RELEASE_NOTES.md` for the release logs a write
/// unioned, or nothing when it unioned none, after the one mark that the
/// stand-in reads too ([`knives::release_model::UNION_DELIMITER`]). A cut
/// or edit event ends with it, because every reader of those events parses
/// only how the text starts (`recorded_writes`, `last_recorded_cut`).
pub(crate) fn union_event_text(unions: &[knives::jj::UnionedFile]) -> String {
    if unions.is_empty() {
        return String::new();
    }
    let paths: Vec<&str> = unions.iter().map(|union| union.path.as_str()).collect();
    format!(
        "{}{}",
        knives::release_model::UNION_DELIMITER,
        paths.join(", ")
    )
}

/// Each parent with every branch at it now, for a cut or edit event's record.
pub(crate) fn recorded_parents(
    opened: &knives::jj::Repo,
    entry: &knives::config::RepoEntry,
    parents: &[knives::ids::CommitId],
) -> anyhow::Result<Vec<knives::ledger::RecordedParent>> {
    Ok(knives::release_model::parents_with_branches(
        &opened.bookmark_tips()?,
        entry.trunk(),
        &entry.release_scheme(),
        parents,
    ))
}

/// Whether the release name has one local position to move, saying why not when
/// it has none.
///
/// Editing and rebasing both move a local bookmark. A release held only as a
/// remote-tracking ref — what a fetch of somebody else's cut leaves, since jj
/// creates no local bookmark for an untracked remote one — and one whose local
/// bookmark is divergent both lack a single local position. jj rejects
/// `name@remote` as a bookmark name outright, and it did so only after the
/// duplicate had been made and described.
pub(crate) fn release_is_locally_movable(
    opened: &knives::jj::Repo,
    repo: &RepoName,
    name: &str,
) -> bool {
    if opened.local_bookmark_tip(name).is_some() {
        return true;
    }
    let shown = inline_human_text(name);
    match knives::ids::BookmarkRef::parse(name) {
        // The branch is one shell word inside the command; the remote is a
        // name read from the repository, escaped beside it.
        knives::ids::BookmarkRef::Remote { branch, remote } => println!(
            "{repo}: {shown} is here only as a remote ref, so there is no local bookmark to \
             move; `jj bookmark track {}@{}` first",
            shell_word(branch.as_str()),
            inline_human_text(remote.as_str())
        ),
        knives::ids::BookmarkRef::Local(_) => println!(
            "{repo}: {shown} has no single local position, so there is nothing to move; \
             resolve its divergence first"
        ),
    }
    false
}

fn include_edit(
    context: &EditContext<'_>,
    target: &str,
    why: Option<&str>,
) -> anyhow::Result<EditOutcome> {
    let (repo, opened, release) = (context.repo, context.opened, context.release);
    // The caller typed the target, but these lines are the ones that print
    // the release's own name beside it, and the caller may have copied the
    // target from a remote bookmark jj imported.
    let (shown_target, shown_release) = (inline_human_text(target), release.shown_name());
    let tip = opened
        .local_bookmark_tip(target)
        .or_else(|| opened.resolve_commit(target).ok());
    let Some(tip) = tip else {
        println!("{repo}: {shown_target} is neither a local bookmark nor a resolvable revision");
        return Ok(EditOutcome::Settled(Exit::Incomplete));
    };
    if release.parents.contains(&tip) {
        println!("{repo}: {shown_release} already carries {shown_target}");
        return Ok(EditOutcome::Settled(Exit::Ok));
    }
    if release.stacked_under(opened, &tip)? {
        // Built on top of the release or its plain commits, not off the
        // trunk. Including it would put the cut in its own successor's
        // ancestry, and it carries the whole release with it rather than one
        // branch's work.
        println!(
            "{repo}: {shown_target} is stacked on {shown_release}, so it is not a member of it; \
             rebase it off the trunk to include it"
        );
        return Ok(EditOutcome::Settled(Exit::Incomplete));
    }
    if opened.is_ancestor(&tip, &release.commit)? {
        // Reachable through another parent's history — a stacked branch, or one
        // whose content landed in the base. Membership is the parent set, so
        // this is not a member; say which situation holds rather than
        // pretending the include happened.
        println!(
            "{repo}: {shown_target}'s content is already in {shown_release} through another \
             parent's history; it is not a member parent itself, and whichever parent carries \
             it represents it"
        );
        return Ok(EditOutcome::Settled(Exit::Ok));
    }
    if release.trunk_tips.contains(&tip) {
        // A release is a flat merge of feature and fix branches; upstream enters
        // through the members' bases, never as a parent. Checked before the
        // member scan below, because a member that landed upstream is an
        // ancestor of the trunk and would otherwise answer for it.
        println!(
            "{repo}: {shown_target} is the trunk, not a feature or fix branch; {shown_release} \
             carries upstream through its members' bases, never as a parent"
        );
        return Ok(EditOutcome::Settled(Exit::Incomplete));
    }
    if context.refuse_if_other_series(target, &tip, "including it")? {
        return Ok(EditOutcome::Settled(Exit::Incomplete));
    }
    let Some(merged) = context.admit_history(target, &tip, ("including it", &[]))? else {
        return Ok(EditOutcome::Settled(Exit::Incomplete));
    };
    let lookup = context.member_parents(target, &tip)?;
    if context.refuse_if_trunk_has(target, &tip, lookup.parents.first())? {
        return Ok(EditOutcome::Settled(Exit::Incomplete));
    }
    // A branch that merges the members it descends from is a new member built
    // on them, not a later state of any one of them: they stay, and it joins
    // beside them.
    let integrates = merged && context.integrates(target, &tip, &lookup)?;
    if integrates {
        let listed: Vec<&str> = lookup.parents.iter().map(CommitId::short).collect();
        println!(
            "{repo}: {shown_target} builds on {} member(s) of {shown_release} ({}), which stay \
             members",
            lookup.parents.len(),
            listed.join(", ")
        );
    } else if let Some(parent) =
        knives::release_model::replaced_member(context.recorded, &lookup, target)
            .or_else(|| lookup.parents.first())
    {
        // A successor that carries its member's line past the other members
        // (its own earlier tip merged back in) is refused by `advance` too.
        if merged
            && let MemberHistory::Stacked(stacked) =
                carries_member_line(context.stacked, parent, (target, &tip))?
        {
            println!(
                "{repo}: {}; rebase it off the trunk before advancing onto it",
                inline_human_text(&stacked.detail)
            );
            return Ok(EditOutcome::Settled(Exit::Incomplete));
        }
        // Moving a member is its own decision, and including it again would
        // carry it twice; say which situation the record describes.
        let parent = parent.short();
        // The branch is one shell word inside each command a person pastes.
        let word = shell_word(target);
        match lookup.evidence {
            MemberEvidence::Succession => println!(
                "{repo}: {shown_release} carries {parent} of {shown_target}, and the branch has \
                 moved on (grown or rebased); moving a member is its own decision: `knives \
                 release advance {word}`"
            ),
            MemberEvidence::Record => println!(
                "{repo}: {shown_release} carries {shown_target} as {parent} per its last cut or \
                 edit, and the branch has moved on without ancestry or change ids back to it \
                 (rebased outside jj?); including it again would carry it twice: `knives \
                 release advance {word}` moves it through that record"
            ),
            MemberEvidence::LandedRecord => println!(
                "{repo}: {shown_release} carries {shown_target} as {parent} per its last cut or \
                 edit, and {parent} has landed upstream; including the branch again would carry \
                 it twice: `knives release advance {word}` moves the member to the \
                 branch's tip, `knives release rebase` retires the landed parent"
            ),
        }
        return Ok(EditOutcome::Settled(Exit::Incomplete));
    }
    let mut parents = release.parents.clone();
    parents.push(tip.clone());
    let why = why.map_or_else(String::new, |why| format!(" ({why})"));
    Ok(EditOutcome::Done(EditDone {
        parents,
        delta: format!("included {target}{why}"),
        uncarried: None,
        brought: vec![(tip, None)],
    }))
}

/// Remove one member parent. The branch and its bookmark are untouched.
fn drop_edit(context: &EditContext<'_>, target: &str, why: &str) -> anyhow::Result<EditOutcome> {
    let (repo, opened, release) = (context.repo, context.opened, context.release);
    let (shown_target, shown_release) = (inline_human_text(target), release.shown_name());
    let mut candidates = Vec::new();
    if let Some(tip) = opened.local_bookmark_tip(target) {
        if release.parents.contains(&tip) {
            // The bookmark sits exactly on a parent: that parent is the branch.
            candidates.push(tip);
        } else if !release.on_plain_commits(opened, &tip)? {
            // Succession, then the record, for a branch that has advanced past or
            // been rebased off its released parent — outside jj too. Succession
            // can be ambiguous — a parent whose history the branch shares also
            // matches — and ambiguity refuses below. A branch built on the
            // plain commits of a recorded release of plain commits descends
            // from every member their write merged, and continues none.
            candidates.extend(context.member_parents(target, &tip)?.parents);
        }
    } else if let Ok(commit) = opened.resolve_commit(target) {
        // A carrier is no member, but dropping it by its id is what a person
        // who read it in the parent list asks for: the write leaves it out.
        if release.parents.contains(&commit) || release.carriers.contains(&commit) {
            candidates.push(commit);
        }
    } else {
        println!("{repo}: {shown_target} is neither a local bookmark nor a resolvable revision");
        return Ok(EditOutcome::Settled(Exit::Incomplete));
    }
    match candidates.as_slice() {
        [] => {
            println!(
                "{repo}: {shown_release} carries no parent of {shown_target}; name the parent's \
                 commit id"
            );
            Ok(EditOutcome::Settled(Exit::Incomplete))
        }
        [parent] => {
            let mut parents = release.parents.clone();
            parents.retain(|kept| kept != parent);
            // A drop only removes the parent; whether the content survives
            // depends on the remaining members. Losing it is often the point
            // (a bad fix) and sometimes a surprise (a landed pull the
            // members' bases do not reach yet), so the fact is stated rather
            // than judged, once the written tree says which it is.
            let mut carried_elsewhere = false;
            for kept in &parents {
                if opened.is_ancestor(parent, kept)? {
                    carried_elsewhere = true;
                    break;
                }
            }
            let delta = format!("dropped {target}: {why}");
            Ok(EditOutcome::Done(EditDone {
                parents,
                delta,
                uncarried: (!carried_elsewhere).then(|| target.to_owned()),
                brought: Vec::new(),
            }))
        }
        many => {
            let listed: Vec<&str> = many.iter().map(CommitId::short).collect();
            println!(
                "{repo}: {shown_target} matches {} parents of {shown_release} ({}); name one by \
                 commit id",
                many.len(),
                listed.join(", ")
            );
            Ok(EditOutcome::Settled(Exit::Incomplete))
        }
    }
}

/// Move member parents to their branches' current tips, and only those named.
///
/// Bare `advance` is parent-driven: every member whose branch moved on. Named
/// branches are strict — asking to advance something that is not a member is
/// answered, not improvised around. Both work from the same population, the
/// branches a release can carry: the trunk and our release names are not among
/// them, and a member advanced onto either would leave the release carrying a
/// second base or its own predecessor.
fn advance_edit(
    context: &EditContext<'_>,
    entry: &knives::config::RepoEntry,
    branches: &[BranchName],
    from: Option<&str>,
) -> anyhow::Result<EditOutcome> {
    let tips = context.opened.bookmark_tips()?;
    let carried = carried_from_tips(&tips, entry.trunk(), &entry.release_scheme());
    // A bare advance considers only the selected series' branches: another
    // series' branch never succeeds one of this release's members, and one
    // that fits no series is refused when named, not guessed about here.
    let carried = if from.is_none() && branches.is_empty() {
        knives::release_model::series_members(context.opened, entry, carried)?.0
    } else {
        carried
    };
    let outcome = if let Some(from) = from {
        let [branch] = branches else {
            println!(
                "{}: --from names the old commit one branch replaces; give exactly one branch",
                context.repo
            );
            return Ok(EditOutcome::Settled(Exit::Usage));
        };
        let Ok(old) = context.opened.resolve_commit(from) else {
            println!("{}: cannot resolve {from}", context.repo);
            return Ok(EditOutcome::Settled(Exit::Incomplete));
        };
        advance_named_member_from(context, &carried, branch, &old)?
    } else if branches.is_empty() {
        advance_every_member(context, &carried)?
    } else {
        advance_named_members(context, &carried, branches)?
    };
    let Some((parents, moved)) = outcome else {
        return Ok(EditOutcome::Settled(Exit::Incomplete));
    };
    if moved.is_empty() {
        // Only a bare advance looked at every member, so only it can say so; a
        // named advance has already reported each branch it found at its tip.
        if branches.is_empty() {
            println!(
                "{}: every member of {} is at its branch tip",
                context.repo,
                context.release.shown_name()
            );
        }
        return Ok(EditOutcome::Settled(Exit::Ok));
    }
    // Each member moved, with the parent it replaces: each advance keeps the
    // parents' places.
    let brought = context
        .release
        .parents
        .iter()
        .zip(&parents)
        .filter(|(old, new)| old != new)
        .map(|(old, new)| (new.clone(), Some(old.clone())))
        .collect();
    // Stacked members advanced to one tip collapse into a single parent.
    let mut deduped = Vec::new();
    for parent in parents {
        if !deduped.contains(&parent) {
            deduped.push(parent);
        }
    }
    let delta = format!("advanced {}", moved.join(", "));
    Ok(EditOutcome::Done(EditDone {
        parents: deduped,
        delta,
        uncarried: None,
        brought,
    }))
}

/// Advance every member whose branch has moved on. `None` is a refusal that
/// has already said why.
///
/// Two-phase: every move and every ambiguity is found first, and any ambiguity
/// refuses the whole edit. A bare `advance` promises "every advanced member",
/// and advancing some while skipping others would deliver a composition nobody
/// asked for while reporting success.
fn advance_every_member(
    context: &EditContext<'_>,
    carried: &[(String, knives::ids::CommitId)],
) -> anyhow::Result<Option<(Vec<knives::ids::CommitId>, Vec<String>)>> {
    let (repo, opened, release) = (context.repo, context.opened, context.release);
    // A branch built on top of the release, or on the plain commits of a
    // recorded release of plain commits, descends from every member, so
    // ancestry alone would call it their advanced tip. Advancing onto one folds
    // work nobody included into the release and puts the cut in its own
    // successor's ancestry, so it is not a candidate at all.
    let mut off_release: Vec<(String, knives::ids::CommitId)> = Vec::new();
    for (branch, tip) in carried {
        if release.stacked_under(opened, tip)? {
            continue;
        }
        if !context.bare_advance_candidate(branch, tip)? {
            continue;
        }
        off_release.push((branch.clone(), tip.clone()));
    }
    let successions = off_release
        .iter()
        .map(|(_, tip)| MemberSuccession::of(opened, &release.trunk_tips, tip))
        .collect::<Result<Vec<_>, _>>()?;
    let mut parents = release.parents.clone();
    let mut advances: Vec<(usize, String, knives::ids::CommitId)> = Vec::new();
    let mut ambiguous: Vec<String> = Vec::new();
    for (index, parent) in parents.iter().enumerate() {
        let mut successors = Vec::new();
        for ((branch, tip), succession) in off_release.iter().zip(&successions) {
            if succession.succeeds(parent)? {
                successors.push((branch.clone(), tip.clone()));
            }
        }
        match successors.as_slice() {
            [] => {}
            [(branch, tip)] => advances.push((index, branch.clone(), tip.clone())),
            many => {
                // Bookmark names read from the repository.
                let names: Vec<String> = many.iter().map(|(branch, _)| branch.clone()).collect();
                ambiguous.push(format!(
                    "parent {} has several advanced branches ({})",
                    parent.short(),
                    inline_human_text(&names.join(", "))
                ));
            }
        }
    }
    if !ambiguous.is_empty() {
        for line in &ambiguous {
            println!("{repo}: {line}");
        }
        println!("{repo}: nothing advanced; advance the ambiguous members by name");
        return Ok(None);
    }
    // The mirror image of the ambiguity above: one branch found as the sole
    // successor of more than one stale parent is not evidence it replaced all
    // of them. A branch stacked across several former members' tips (an
    // integration branch built across them, or a member rebuilt with `jj
    // duplicate` that left an unrelated branch still reachable from its old
    // tip) satisfies the ancestry check for each parent individually, and
    // deduping the result would silently fold distinct members into one,
    // discarding a match nobody asked for. Refuse instead of guessing.
    let mut overreaching: Vec<(String, Vec<knives::ids::CommitId>)> = Vec::new();
    for (index, branch, _tip) in &advances {
        let Some(stale) = parents.get(*index).cloned() else {
            continue;
        };
        match overreaching.iter_mut().find(|entry| &entry.0 == branch) {
            Some(entry) => entry.1.push(stale),
            None => overreaching.push((branch.clone(), vec![stale])),
        }
    }
    overreaching.retain(|(_, stale_parents)| stale_parents.len() > 1);
    if !overreaching.is_empty() {
        for (branch, stale_parents) in &overreaching {
            let listed: Vec<&str> = stale_parents.iter().map(CommitId::short).collect();
            println!(
                "{repo}: {} descends from {} parents of {} ({}); drop and include instead",
                inline_human_text(branch),
                stale_parents.len(),
                release.shown_name(),
                listed.join(", ")
            );
        }
        println!("{repo}: nothing advanced; one candidate cannot silently replace several members");
        return Ok(None);
    }
    let mut moved: Vec<String> = Vec::new();
    for (index, branch, tip) in advances {
        if let Some(slot) = parents.get_mut(index) {
            *slot = tip;
        }
        moved.push(branch);
    }
    Ok(Some((parents, moved)))
}

/// Advance exactly the named branches, refusing anything unanswerable: `None`
/// is a refusal that has already said why.
fn advance_named_members(
    context: &EditContext<'_>,
    carried: &[(String, knives::ids::CommitId)],
    branches: &[BranchName],
) -> anyhow::Result<Option<(Vec<knives::ids::CommitId>, Vec<String>)>> {
    let (repo, opened, release) = (context.repo, context.opened, context.release);
    let shown_release = release.shown_name();
    let mut parents = release.parents.clone();
    let mut moved: Vec<String> = Vec::new();
    for branch in branches {
        let shown_branch = inline_human_text(branch.as_str());
        let named = carried
            .iter()
            .find(|(carried, _)| carried == branch.as_str())
            .map(|(_, tip)| tip.clone());
        let Some(tip) = named else {
            if opened.local_bookmark_tip(branch.as_str()).is_some() {
                // The trunk and our release names are the two bookmarks a release
                // can never carry, and naming one here reached the same mover the
                // bare advance deliberately keeps them away from.
                println!(
                    "{repo}: {shown_branch} is the trunk or a release name, so it is never a \
                     member of {shown_release}"
                );
            } else {
                println!("{repo}: no local bookmark named {shown_branch}");
            }
            return Ok(None);
        };
        if parents.contains(&tip) {
            println!("{repo}: {shown_branch} is already at its tip in {shown_release}");
            continue;
        }
        if release.stacked_under(opened, &tip)? {
            println!(
                "{repo}: {shown_branch} is stacked on {shown_release}, so advancing a member \
                 onto it would fold in work nobody included and put the cut in its own ancestry"
            );
            return Ok(None);
        }
        if context.refuse_if_other_series(branch.as_str(), &tip, "advancing onto it")? {
            return Ok(None);
        }
        let Some(lookup) = context.named_advance_lookup(branch.as_str(), &tip)? else {
            return Ok(None);
        };
        // One member it continues, or among several the one recorded under
        // this branch's own name: the others it merged stay.
        let replaced =
            knives::release_model::replaced_member(context.recorded, &lookup, branch.as_str());
        match (lookup.parents.as_slice(), replaced) {
            ([], _) => {
                println!(
                    "{repo}: {shown_release} carries no parent of {shown_branch}; `knives \
                     release include {}` adds it",
                    shell_word(branch.as_str())
                );
                return Ok(None);
            }
            (_, Some(parent)) => {
                // Measured against the members it does not replace, as the plan
                // measures it once it is in.
                if context
                    .admit_history(
                        branch.as_str(),
                        &tip,
                        ("advancing onto it", std::slice::from_ref(parent)),
                    )?
                    .is_none()
                {
                    return Ok(None);
                }
                for slot in parents.iter_mut().filter(|slot| **slot == *parent) {
                    *slot = tip.clone();
                }
                moved.push(branch.to_string());
            }
            (many, None) => {
                let listed: Vec<&str> = many.iter().map(CommitId::short).collect();
                println!(
                    "{repo}: {shown_branch} descends from {} parents of {shown_release} ({}); \
                     drop and include instead",
                    many.len(),
                    listed.join(", ")
                );
                return Ok(None);
            }
        }
    }
    Ok(Some((parents, moved)))
}

/// Advance one named branch onto the parent explicitly given by `old`,
/// bypassing the ancestry search entirely.
///
/// Ancestry is the right default: it survives an ordinary `jj rebase`, which
/// keeps a commit's descendants reachable from it. It cannot survive a `jj
/// duplicate` rebuild -- routine in these repos precisely because `jj rebase
/// -s` drags in whatever else is stacked on the branch -- which produces a new
/// change id sharing no ancestry with the commit it replaces. Without this,
/// the only way forward is `drop` then `include`, which loses the release's
/// recorded resolution for that member and rebuilds it from scratch.
fn advance_named_member_from(
    context: &EditContext<'_>,
    carried: &[(String, knives::ids::CommitId)],
    branch: &BranchName,
    old: &knives::ids::CommitId,
) -> anyhow::Result<Option<(Vec<knives::ids::CommitId>, Vec<String>)>> {
    let (repo, opened, release) = (context.repo, context.opened, context.release);
    let (shown_branch, shown_release) = (inline_human_text(branch.as_str()), release.shown_name());
    let Some(tip) = carried
        .iter()
        .find(|(carried, _)| carried == branch.as_str())
        .map(|(_, tip)| tip.clone())
    else {
        if opened.local_bookmark_tip(branch.as_str()).is_some() {
            println!(
                "{repo}: {shown_branch} is the trunk or a release name, so it is never a member \
                 of {shown_release}"
            );
        } else {
            println!("{repo}: no local bookmark named {shown_branch}");
        }
        return Ok(None);
    };
    if release.stacked_under(opened, &tip)? {
        println!(
            "{repo}: {shown_branch} is stacked on {shown_release}, so advancing a member onto \
             it would fold in work nobody included and put the cut in its own ancestry"
        );
        return Ok(None);
    }
    if context.refuse_if_other_series(branch.as_str(), &tip, "advancing onto it")? {
        return Ok(None);
    }
    if context
        .admit_history(
            branch.as_str(),
            &tip,
            ("advancing onto it", std::slice::from_ref(old)),
        )?
        .is_none()
    {
        return Ok(None);
    }
    if context.refuse_if_trunk_has(branch.as_str(), &tip, Some(old))? {
        return Ok(None);
    }
    let mut parents = release.parents.clone();
    if parents.contains(&tip) {
        println!("{repo}: {shown_branch} is already at its tip in {shown_release}");
        return Ok(Some((parents, Vec::new())));
    }
    let Some(index) = parents.iter().position(|parent| parent == old) else {
        println!(
            "{repo}: {} is not a parent of {shown_release}; `knives release include \
             {}` adds {shown_branch} instead",
            old.short(),
            shell_word(branch.as_str())
        );
        return Ok(None);
    };
    if let Some(slot) = parents.get_mut(index) {
        *slot = tip;
    }
    Ok(Some((parents, vec![branch.to_string()])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use knives::ids::ChangeId;
    use knives::jj::{ReleaseWritten, ReplacedRelease};

    #[test]
    fn a_kept_replaced_commit_names_its_workspace_and_release_escaped() {
        // `jj workspace add --name` accepts ESC and C1; `what_keeps` names
        // the workspace whose working copy rests on the replaced commit.
        let written = ReleaseWritten {
            commit: CommitId::new("aaaa"),
            change: ChangeId::new("zzzz"),
            replaced: Some(ReplacedRelease {
                commit: CommitId::new("bbbb"),
                kept: Some("the working copy of workspace ws\u{1b}x\u{9b}y rests on it".to_owned()),
            }),
            abandoned_earlier: vec![CommitId::new("cccc")],
            hidden: Vec::new(),
            unions: Vec::new(),
            same_tree_as_source: false,
        };

        let lines = replaced_lines(&RepoName::new("demo"), "release/x\u{9b}2J", &written);

        for line in &lines {
            assert!(!line.chars().any(char::is_control), "{line:?}");
        }
        assert_eq!(
            lines,
            [
                "demo: note: kept bbbb, the release/x\u{fffd}2J commit this write replaced: the \
                 working copy of workspace ws\u{fffd}x\u{fffd}y rests on it",
                "demo: abandoned cccc, an earlier release/x\u{fffd}2J commit nothing rests on any \
                 more",
            ]
        );
    }

    /// What an edit loses of `member` at `path`: one added line, at its
    /// tip's line 2.
    fn loss(path: &str, member: &str, text: &str) -> knives::jj::EditLoss {
        knives::jj::EditLoss {
            path: path.to_owned(),
            label: member.to_owned(),
            lost: vec![knives::own_lines::Lost {
                path: path.to_owned(),
                kind: knives::own_lines::LostKind::Added,
                line: Some(2),
                text: Some(text.to_owned()),
                carried_forward: false,
                conflict: None,
            }],
            word_step_skipped: Vec::new(),
        }
    }

    #[test]
    fn a_refusal_names_each_path_member_and_line_and_the_remedy_escaped() {
        // Given: an edit that would lose a line of each of two members, one
        // path holding a C1 character, as a path read from a tree can.
        let losses = [
            loss("CHANGELOG.md", "feat/a", "- a entry"),
            loss("n\u{9b}2J.md", "feat/q", "- q entry"),
        ];

        // When: the refusal's lines are read.
        let lines = refusal_lines(&RepoName::new("demo"), "release/2026-08-04", &losses);

        // Then: each path and member, its line, then the remedy; no line holds
        // a control character.
        for line in &lines {
            assert!(!line.chars().any(char::is_control), "{line:?}");
        }
        assert_eq!(
            lines,
            [
                "demo: refusing to write release/2026-08-04: CHANGELOG.md would lose feat/a's \
                 lines; nothing written",
                "      CHANGELOG.md:2: added line lost ‹- a entry›",
                "demo: refusing to write release/2026-08-04: n\u{fffd}2J.md would lose feat/q's \
                 lines; nothing written",
                "      n\u{fffd}2J.md:2: added line lost ‹- q entry›",
                "demo: run the edit again with `--allow-loss <reason>`, put the named lines back \
                 by hand, and record that with `knives release adopt release/2026-08-04 --why \
                 <reason>`",
            ]
        );
    }

    #[test]
    fn an_allowed_loss_names_its_lines_and_how_to_put_them_back() {
        let losses = [loss("CHANGELOG.md", "feat/a", "- a entry")];
        let repo = RepoName::new("demo");

        // A write that lost lines names them, then the adopt that records
        // them put back.
        assert_eq!(
            allowed_loss_lines(&repo, "release/2026-08-04", &losses),
            [
                "demo: CHANGELOG.md: feat/a's lines lost by this write (--allow-loss)",
                "      CHANGELOG.md:2: added line lost ‹- a entry›",
                "demo: put the named lines back by hand and record that with `knives release \
                 adopt release/2026-08-04 --why <reason>`",
            ]
        );
        // A write that lost none prints nothing.
        assert_eq!(
            allowed_loss_lines(&repo, "release/2026-08-04", &[]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_loss_follows_the_delta_before_the_parents_and_holds_no_mark() {
        // Given: a drop that `--allow-loss` let lose a line of feat/a, with a
        // reason that ends with an unchecked mark and holds `; parents: `.
        let losses = [loss("CHANGELOG.md", "feat/a", "- a entry")];
        let reason = "see; parents: x; unchecked: no record";
        let lost = loss_event_text(&losses, Some(reason));

        // When: the event's text is written, over a checked release.
        let text = edit_event_text(
            "release/2026-08-04",
            (
                &CommitId::new("a".repeat(40)),
                &ChangeId::new("k".repeat(32)),
            ),
            &[("feat/m".to_owned(), CommitId::new("b".repeat(40)))],
            &format!("dropped feat/d: x{lost}"),
        );

        // Then: the loss and its reason follow the delta and come before
        // knives' own parents, which stay last.
        assert_eq!(
            lost,
            "; lost: CHANGELOG.md (feat/a: 1 line(s)); why lost: see; parents: x; unchecked: no \
             record"
        );
        assert!(
            text.contains(&format!(
                "parent(s): dropped feat/d: x{lost}; parents: feat/m@"
            )),
            "{text}"
        );
        assert_eq!(
            text.rsplit_once("; parents: ").map(|(_, parents)| parents),
            Some("feat/m@bbbbbbbbbbbb")
        );
        assert!(!text.ends_with(reason), "{text}");
        // And: no loss, or no reason, writes nothing.
        assert_eq!(loss_event_text(&[], Some(reason)), "");
        assert_eq!(loss_event_text(&losses, None), "");
    }

    #[test]
    fn a_file_written_as_the_plain_merge_is_named_escaped_with_its_left_out_hand_change() {
        // Given: one file written with no conflict, whose release had a hand
        // change outside the conflict, and one left conflicted, its path
        // holding a C1 character, as a path read from a tree can.
        let files = [
            knives::jj::PlainMergedFile {
                path: "src/f.ml".to_owned(),
                conflicted: false,
                hand_change_left_out: true,
            },
            knives::jj::PlainMergedFile {
                path: "g\u{9b}2J".to_owned(),
                conflicted: true,
                hand_change_left_out: false,
            },
        ];

        // When: the edit's lines for them are read.
        let lines = plain_merged_lines(&RepoName::new("demo"), &files);

        // Then: each file is named with whether it holds a conflict, the
        // first with its hand change not carried, and no line holds a
        // control character.
        for line in &lines {
            assert!(!line.chars().any(char::is_control), "{line:?}");
        }
        assert_eq!(
            lines,
            [
                "demo: src/f.ml: written as the plain merge of the new parents (the resolution \
                 answers another conflict), with no conflict",
                "demo: src/f.ml: the hand change outside the resolved conflict was not carried",
                "demo: g\u{fffd}2J: written as the plain merge of the new parents (the \
                 resolution answers another conflict), which leaves a conflict",
            ]
        );
    }

    #[test]
    fn a_hidden_head_is_named_as_an_earlier_write_or_with_its_rewrite() {
        // Given: a write that hid an earlier write of the release and a
        // member commit a visible rewrite supersedes.
        let hidden = [
            knives::jj::HiddenHead {
                commit: CommitId::new("dddd"),
                superseded_by: None,
            },
            knives::jj::HiddenHead {
                commit: CommitId::new("eeee"),
                superseded_by: Some(CommitId::new("ffff")),
            },
        ];

        // When: the write reports them.
        let lines = hidden_lines(&RepoName::new("demo"), "sami\u{9b}2J", &hidden);

        // Then: each says why it was the write's to hide, the name escaped.
        assert_eq!(
            lines,
            [
                "demo: abandoned dddd, an earlier sami\u{fffd}2J commit this write left a head \
                 nothing holds",
                "demo: abandoned eeee, which this write left a head nothing holds; its rewrite \
                 ffff is visible",
            ]
        );
    }

    /// A kept member with no base, one the trunk holds on its first-parent
    /// line that no other parent gives a base, is read for no line, so it is
    /// no reading an adopt counts; a kept member read from its fork point is.
    #[test]
    fn a_kept_member_with_no_base_is_not_compared() {
        // Given: trunk T on X on C0, Y forked at C0, and a release on T and
        // Y that holds Y's line.
        let directory = tempfile::tempdir().expect("fixture directory");
        let repository = crate::jj_fixture::repository(directory.path());
        let commit = |parents: &[&str], file| crate::jj_fixture::commit(&repository, parents, file);
        let c0 = commit(&["root()"], "c0.txt");
        let x = commit(&[c0.as_str()], "x.txt");
        let trunk = commit(&[x.as_str()], "t.txt");
        let y = commit(&[c0.as_str()], "y.txt");
        let release = commit(&[trunk.as_str(), y.as_str()], "r.txt");
        crate::jj_fixture::jj(&repository, &["new", "root()"]);
        let opened = knives::jj::Repo::open(&repository).expect("open the fixture");
        let entry: knives::config::RepoEntry =
            toml::from_str("upstream = \"upstream\"\norigin = \"origin\"\n").expect("entry");
        let pins = knives::release_pins::Pins::for_release(&[], "integration");
        let baseline = LazyCompositionBaseline::new(&[], &entry);

        // When: X and Y are read as kept members, T the release's one other
        // parent, which holds X's tip, so X has no base.
        let read = read_kept_members(
            (&opened, &pins, &baseline),
            ("integration", &trunk, std::slice::from_ref(&trunk)),
            [("feat/x", &x), ("feat/y", &y)],
            (
                |label: &str, change: (&CommitId, &CommitId)| {
                    opened.member_lines(label, change, &release)
                },
                ReadReference::WhereMissing,
                |_: &str, _: &CommitId, _: Option<&RecordedCut>| {
                    anyhow::anyhow!("no listing reference is read here")
                },
            ),
        )
        .expect("read the kept members");

        // Then: only Y is compared, and X's no-base line is said.
        assert_eq!(read.compared, [y]);
        let unread = HeldBase::Unread
            .line("feat/x", "integration")
            .expect("the no-base line");
        assert!(read.readings.contains(&unread), "{:?}", read.readings);
    }
}
