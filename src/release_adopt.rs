//! `knives release adopt`: record a release finished by hand as its newest
//! knives write.
//!
//! A person who resolves a release's conflicts, renumbers a release log or
//! repairs the release commit leaves a commit knives did not write, and every
//! write over it refuses until it is recorded. Adopting it is one edit event,
//! which every reader of knives' own writes already reads, after the checks
//! that make it that release finished: its members are a recorded write's
//! (beside any earlier write of the name a fast-forward push added), no
//! conflicts, and a reason for any change beyond the conflicts the write left.
//! The superseded tips the replaced write keeps as loss references are read
//! against the adopted tree too: each new loss refuses the adopt unless
//! `--allow-loss` states its reason, and each tip stays a loss reference.
//!
//! A release re-signed or metaedited after a knives write (by `jj describe`,
//! `jj sign`, `jj metaedit` or a push that signs) holds the write's change,
//! parents and tree under a new commit id. Where the write's event bears no
//! `; unchecked:` mark and the write is unpublished, adopting that commit
//! records it, the one that is pushed, so another machine on the ledger,
//! which holds only what was pushed, can read the release. A copy of a
//! published write is nothing to adopt. Where the event is marked, the copy
//! is checked and measured as any release knives could not check.
//!
//! The commit's message holds a parent block ([`release::read_parent_block`])
//! that jj keeps when it writes the commit again, as it does when a member
//! is rewritten in place under it. Where the block is not true of the
//! commit's parents and adopt may write the commit ([`kept_as_it_is`]: it
//! is unpublished, and jj's default rule does not hold it immutable), adopt
//! writes the message again with a true block
//! ([`release::rewritten_parent_block`]), on a copy of the commit with its
//! tree, parents and change ([`knives::jj::describe_commit`]), and records
//! that copy; the newest recorded write itself is adopted that way too
//! ([`Newest::Itself`]). Where the commit is published or jj's default rule
//! holds it immutable, adopt records it as it is, or finds nothing to
//! adopt, as without the block, and names each false line on stderr with
//! the reason.
//!
//! An adopt is checked, and its rewrite staged, under the fork's lock; the
//! commit it records is pushed without the lock; then the adopt is checked
//! again under it before its compare-and-swap, its abandons, its event and
//! its report ([`super::release_recording::record_in_two_passes`]). A
//! refused push or a fork that changed during it leaves no new visible
//! commit, moves no bookmark and appends no event.

use std::borrow::Cow;

use knives::{say as println, say_err as eprintln};
use std::collections::BTreeMap;

use knives::bind::Fork;
use knives::cli::Exit;
use knives::commands::claim::Bound;
use knives::commands::release;
use knives::forge::github::CliForge;
use knives::ids::{BookmarkRef, BranchName, ChangeId, CommitId, RemoteName, RepoName};
use knives::jj::{JjError, Repo, ResolutionBaseline, ResolutionChanges};
use knives::ledger::{
    Entry, EventDraft, FixChange, FixFile, RecordedParent, inline_human_text, shell_word,
};
use knives::ledger_retention::Namespace;
use knives::own_lines::{ConflictAt, LostKind, MemberLines};
use knives::release_model::{
    ADOPTED_BEYOND, ADOPTED_RESOLVED, EarlierWrites, RecordedCut, RecordedWrite, carrier_label,
    matched_write, newest_release, recorded_members, recorded_write_events,
};

use super::release_edit::{
    HeldBase, KeptReadings, LazyCompositionBaseline, ReadReference, allowed_loss_lines,
    edit_event_text, loss_event_text, loss_lines, preserve_inherited_fixes, read_kept_members,
    recorded_parents, refuse_plan_problems, refuse_unresolved_trunk, report_abandoned_earlier,
    report_hidden, tip_losses,
};
use super::release_recording::{Pass, Prepared, Recording, Verdict, record_in_two_passes};
use super::scribe_for;

/// Adopt the commit `reference` holds, or the release in hand when there is
/// no reference, as the name's newest write. `why` is the reason for a change
/// beyond the conflicts the replaced write left; `allow_loss` states the
/// reason for lines lost from the superseded tips that write keeps.
pub(crate) fn run_release_adopt(
    fork: &Fork<'_>,
    extra_consumers: &[&std::path::Path],
    (reference, why, allow_loss): (Option<&str>, Option<&str>, Option<&str>),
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
    let consumers = release::ConsumerInputs {
        slugs: &fork.entry.consumers,
        locals: &locals,
        forge: &forge,
        cache_root: cache_root.as_deref(),
        heads: &heads,
    };
    let fetched_first = fetch_unheld(fork, reference)?;
    let fetched = release::fetch(fork, bound.registry, &consumers);
    // Every network call is behind this adopt, so each pass takes the fork's
    // lock now, and reads the plan, the repository and the ledger it decides
    // from under it ([`release::Fetched::plan`]). The first pass stages what
    // the adopt writes and lets the lock go for the push of the commit it
    // records; the second takes the lock again and checks everything again
    // before it moves anything or appends the event
    // ([`record_in_two_passes`]).
    record_in_two_passes(fork, "adopt", |recording| {
        adopt_pass(
            (fork, &fetched, &consumers),
            (reference, why, allow_loss),
            (fetched_first, bound),
            recording,
        )
    })
}

/// One pass of an adopt under the fork's lock: the plan, the release and
/// every check read as they are now, then [`adopt`]. `fetched_first` is
/// whether the adopt fetched the release before either pass
/// ([`fetch_unheld`]).
fn adopt_pass(
    (fork, fetched, consumers): (&Fork<'_>, &release::Fetched, &release::ConsumerInputs<'_>),
    (reference, why, allow_loss): (Option<&str>, Option<&str>, Option<&str>),
    (fetched_first, bound): (bool, Bound<'_>),
    recording: &mut Recording<'_, CommitId>,
) -> anyhow::Result<Exit> {
    let repo = &fork.name;
    let (plan, ledger) = fetched.plan(fork, consumers)?;
    if refuse_plan_problems(repo, &plan, "adopt") {
        return Ok(Exit::Incomplete);
    }
    let Some(reference) = reference.map(str::to_owned).or(plan.release) else {
        println!("{repo}: no release to adopt; cut one first");
        return Ok(Exit::Incomplete);
    };
    // The plan names a release held only on a remote as `name@remote`; the
    // name is what the ledger records writes under.
    let name = BookmarkRef::parse(&reference).branch().as_str().to_owned();
    if let Some(exit) = refuse_other_series(fork, &name) {
        return Ok(exit);
    }
    // The trunk bounds what adopt measures: each member's lines are counted
    // from its fork point with it, the check that catches a resolution
    // dropping a member's work. So no adopt is recorded without it.
    let opened = Repo::open(&fork.checkout.path)?;
    if refuse_unresolved_trunk(&opened, repo, fork.entry) {
        return Ok(Exit::Incomplete);
    }
    let Some(held) = Held::read(fork, opened, name, fetched_first)? else {
        return Ok(Exit::Incomplete);
    };
    adopt(
        fork,
        (&held, &ledger),
        (why, allow_loss),
        (bound, recording),
    )
}

/// Fetch every remote, and the release writes the publish remote keeps,
/// before the fork's lock, when the release to adopt has no local bookmark
/// here: `reference`'s, or else the newest release's
/// ([`knives::jj::fetch_all`]). A release somebody else published is held
/// here only as the publish remote's ref, which is as old as the last fetch.
/// Each published write the fetch did not take is said. Whether it fetched:
/// not where the release has a local bookmark, is divergent, or does not
/// exist.
fn fetch_unheld(fork: &Fork<'_>, reference: Option<&str>) -> anyhow::Result<bool> {
    let path = &fork.checkout.path;
    let opened = Repo::open(path)?;
    let name = if let Some(reference) = reference {
        BookmarkRef::parse(reference).branch().as_str().to_owned()
    } else {
        let tips = opened.bookmark_tips()?;
        let entry = fork.entry;
        let Some((newest, _)) =
            newest_release(&tips, &entry.release_scheme(), entry.publish_remote())
        else {
            return Ok(false);
        };
        newest.branch().as_str().to_owned()
    };
    let local = BookmarkRef::Local(BranchName::new(name.as_str()));
    if opened.local_bookmark_tip(&name).is_some()
        || opened
            .conflicted_bookmarks()?
            .iter()
            .any(|(conflicted, _)| *conflicted == local)
    {
        return Ok(false);
    }
    for line in knives::jj::fetch_all(path, fork.declared_publish_remote())? {
        println!("{}: {}", fork.name, inline_human_text(&line));
    }
    Ok(true)
}

/// Refuse, naming the series that owns it, a name that is not a release of
/// the selected series: `Some(Usage)` after refusing. A release's writes are
/// recorded under its own series, so another series' name is a mistyped
/// command, not a release to measure.
fn refuse_other_series(fork: &Fork<'_>, name: &str) -> Option<Exit> {
    let entry = fork.entry;
    if entry.release_scheme().owns(name) {
        return None;
    }
    let shown = inline_human_text(name);
    match entry
        .all_series()
        .into_iter()
        .find(|series| series.release_scheme().owns(name))
    {
        Some(owner) => eprintln!(
            "{}: {shown} is a release of the {}, not of the {}; adopt it with {}",
            fork.name,
            owner.series_label(),
            entry.series_label(),
            owner.selected_series.as_ref().map_or_else(
                || "no --series".to_owned(),
                |series| format!("--series {series}")
            )
        ),
        None => eprintln!(
            "{}: {shown} is not a release of the {}, whose releases are named {}",
            fork.name,
            entry.series_label(),
            entry.release_scheme().cut_shape()
        ),
    }
    Some(Exit::Usage)
}

/// The release being adopted, as this repository holds it.
struct Held {
    name: String,
    opened: Repo,
    /// The commit to adopt: the local bookmark's, or, where there is no local
    /// bookmark, the publish remote's.
    commit: CommitId,
    parents: Vec<CommitId>,
    /// The commit's message, whose parent block adopt reads against
    /// `parents` ([`release::read_parent_block`]).
    message: String,
    /// The publish remote's commit of the name, in jj's view.
    published: Option<CommitId>,
}

impl Held {
    /// Read the commit `name` holds in `opened`, or `None` after saying why
    /// there is no one commit to adopt.
    ///
    /// A name with no local bookmark is read from the publish remote's ref
    /// as the fetch before the fork's lock left it ([`fetch_unheld`]);
    /// `fetched` is whether that fetch ran. Where it did not, the release it
    /// read then needed none, and another command changed it while this adopt
    /// asked the network: the ref is as old as an earlier fetch, and the
    /// adopt refuses.
    fn read(
        fork: &Fork<'_>,
        opened: Repo,
        name: String,
        fetched: bool,
    ) -> anyhow::Result<Option<Self>> {
        let repo = &fork.name;
        let shown = inline_human_text(&name);
        let local = opened.local_bookmark_tip(&name);
        if local.is_none() {
            let reference = BookmarkRef::Local(BranchName::new(name.as_str()));
            if let Some((_, targets)) = opened
                .conflicted_bookmarks()?
                .into_iter()
                .find(|(conflicted, _)| *conflicted == reference)
            {
                println!(
                    "{repo}: {shown} is divergent ({} targets), so there is no one commit to \
                     adopt; resolve its divergence first",
                    targets.len()
                );
                return Ok(None);
            }
            if !fetched {
                println!(
                    "{repo}: {shown} has no local bookmark, and this adopt fetched nothing \
                     before it took the fork's lock: the release it read then needed no fetch, \
                     and another command changed it meanwhile; nothing was adopted; run \
                     `knives release adopt` again"
                );
                return Ok(None);
            }
        }
        let remote = fork.entry.publish_remote();
        let published = opened.bookmark_tips()?.remove(&BookmarkRef::Remote {
            branch: BranchName::new(name.as_str()),
            remote: RemoteName::new(remote),
        });
        let Some(commit) = local.or_else(|| published.clone()) else {
            println!(
                "{repo}: {shown} has no local bookmark, and {remote} holds no {shown} after a \
                 fetch; there is no commit to adopt"
            );
            return Ok(None);
        };
        let parents = opened.parent_commits(commit.as_str())?;
        let message = opened.description_of(commit.as_str())?;
        Ok(Some(Self {
            name,
            opened,
            commit,
            parents,
            message,
            published,
        }))
    }

    fn shown_name(&self) -> String {
        inline_human_text(&self.name)
    }

    /// The commit as the release in hand `in_hand_write` reads, `writes` read
    /// with its publish remote's commit.
    fn in_hand<'a>(
        &'a self,
        ledger: &'a [Entry],
        writes: &'a EarlierWrites,
    ) -> release::InHand<'a> {
        release::InHand {
            repo: &self.opened,
            ledger,
            name: &self.name,
            commit: &self.commit,
            writes,
            published: self.published.as_ref(),
        }
    }

    /// How the commit stands to the writes `ledger` records under its name
    /// ([`release::in_hand_write`]).
    fn standing(
        &self,
        (ledger, writes): (&[Entry], &EarlierWrites),
    ) -> anyhow::Result<release::InHandWrite> {
        Ok(release::in_hand_write(&self.in_hand(ledger, writes))?)
    }
}

/// The write the adopted commit replaces: the recorded write it equals, when
/// it equals an older one, and otherwise the newest recorded write whose
/// members are its own ([`matched_write`]).
struct Replaced {
    write: RecordedWrite,
    /// Whether this repository holds the write's commit. A write made on
    /// another machine and never pushed is not here.
    here: bool,
    /// Whether the adopted commit is this write, or it re-signed or
    /// metaedited: an older recorded write adopted as the newest, the newest
    /// one re-signed or metaedited ([`Newest::Rewritten`]), or the newest one
    /// itself, whose parent lines adopt writes again ([`Newest::Itself`]).
    equal: bool,
    /// What the write composes, where it is the baseline a resolution is
    /// measured against ([`release::baseline_write`]): this repository holds
    /// it, and its event says knives checked the release it was written
    /// over (no `; unchecked:`). That is its own parents less the earlier
    /// writes of the name among them, which a rebuild of it leaves out
    /// ([`ResolutionBaseline::Rebuilt`]). `None` where nothing measured that
    /// write, and a resolution is measured against an automerge instead.
    composed: Option<Vec<CommitId>>,
    /// The parent set its event records, its own carriers left out, each
    /// parent with every branch at it then, which `include` and `advance`
    /// match a member by once its bookmark has moved on.
    parents: Vec<RecordedParent>,
    /// Each loss reference its event keeps, which this adopt keeps too
    /// ([`adopt_event`]).
    loss_references: Vec<CommitId>,
    /// The listed members that are not parents, where the write has an
    /// inherited predecessor, which [`kept_member_losses`] chooses from.
    kept_members: Vec<CommitId>,
    inherited_predecessor: Option<CommitId>,
}

impl Replaced {
    /// The write `held` replaces, or `None` when no recorded write has its
    /// `members` ([`release::Unchecked::NoMatch`], already refused).
    ///
    /// An event an older knives wrote has no `parents`; the set is then built
    /// as a write builds it, from the write's own parents where this
    /// repository holds it and from the event's evidence where it does not.
    fn read(
        held: &Held,
        entry: &knives::config::RepoEntry,
        (ledger, writes): (&[Entry], &EarlierWrites),
        members: &[CommitId],
    ) -> anyhow::Result<Option<Self>> {
        let opened = &held.opened;
        let mut equal = None;
        for (event, write) in recorded_write_events(ledger, &held.name) {
            if opened.is_same_or_metadata_rewrite(&write.commit, &held.commit)? {
                equal = Some((event, write));
                break;
            }
        }
        let (event, write, recorded, equal) = match equal {
            Some((event, write)) => {
                let recorded = recorded_members(opened, (&held.name, event, &write), writes)?;
                (event, write, recorded, true)
            }
            None => match matched_write(opened, (ledger, &held.name), writes, members)? {
                Some(matched) => (matched.event, matched.write, matched.members, false),
                None => return Ok(None),
            },
        };
        let parents = if event.parents.is_empty() {
            let commits: Vec<CommitId> = recorded
                .iter()
                .map(|parent| CommitId::new(parent.commit.as_str()))
                .collect();
            recorded_parents(opened, entry, &commits)?
        } else {
            recorded
        };
        let here = opened.resolve_commit(write.commit.as_str()).is_ok();
        let composed = release::baseline_write(opened, (writes, (event, &write.commit)))?;
        let inherited_predecessor = knives::release_model::inherited_predecessor(event);
        let is_parent = |member: &CommitId| {
            parents
                .iter()
                .any(|parent| parent.commit == member.as_str())
        };
        let kept_members: Vec<CommitId> = if inherited_predecessor.is_some() {
            knives::release_model::recorded_write_members(event, &held.name)
                .into_iter()
                .filter(|member| !is_parent(member))
                .collect()
        } else {
            Vec::new()
        };
        let loss_references: Vec<CommitId> = event
            .loss_references
            .iter()
            .map(|tip| CommitId::new(tip.as_str()))
            .collect();
        Ok(Some(Self {
            write,
            here,
            equal,
            composed,
            parents,
            loss_references,
            kept_members,
            inherited_predecessor,
        }))
    }

    /// The loss references read as superseded tips against the adopted tree
    /// ([`superseded_tip_losses`]): every one that no other reader of this
    /// adopt compared. `forked` is the member parents [`lost_lines`] reads,
    /// and `kept` the kept members [`read_kept_members`] read. A rewrite
    /// that `lost_lines` reads does not compare the reference it rewrites.
    fn superseded_tips(&self, forked: &[CommitId], kept: &[CommitId]) -> Vec<CommitId> {
        self.loss_references
            .iter()
            .filter(|tip| !forked.contains(tip))
            .filter(|tip| !kept.contains(tip))
            .cloned()
            .collect()
    }

    /// Whether the write is the baseline a resolution is measured against
    /// ([`release::baseline_write`]). Otherwise the baseline is an automerge
    /// of what the commit composes.
    const fn is_baseline(&self) -> bool {
        self.composed.is_some()
    }

    /// The baseline for a commit that composes `composition`, and how a
    /// reader is told it: the write itself, when the commit is it or a copy
    /// of it; the write rebuilt on `composition`, the tree a write onto it
    /// holds, when the write is the baseline ([`Self::is_baseline`]);
    /// otherwise a fresh automerge of `composition`, saying why
    /// ([`release::resolution_baseline`]).
    fn baseline<'a>(&'a self, composition: &'a [CommitId]) -> (ResolutionBaseline<'a>, String) {
        if self.is_baseline() && self.equal {
            return (
                ResolutionBaseline::Written(&self.write.commit),
                self.described(),
            );
        }
        let composed = || format!("its {} member parent(s)", composition.len());
        let replaced = self
            .composed
            .as_deref()
            .map(|written| (&self.write.commit, written));
        let described = match replaced {
            // Rebuilt on its own composition, a write is its own tree, so it
            // is named as itself.
            Some((_, written)) if written == composition => self.described(),
            Some(_) => format!("{} rebuilt on {}", self.described(), composed()),
            None => {
                let reason = if self.here {
                    format!(
                        "knives could not check the release {} was written over",
                        self.described()
                    )
                } else {
                    format!("this repository does not hold {}", self.described())
                };
                format!(
                    "an automerge of {} with the release-log union, because {reason}",
                    composed()
                )
            }
        };
        (
            release::resolution_baseline(replaced, composition),
            described,
        )
    }

    /// `the recorded edit 0123456789ab`.
    fn described(&self) -> String {
        release::described_write(&self.write)
    }
}

/// How the commit to adopt stands to the newest recorded write of its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Newest {
    /// The write's event bears no `; unchecked:` mark, and the commit is
    /// that write itself, its parent block true or the write kept as it is
    /// ([`kept_as_it_is`]), or that write re-signed or metaedited while the
    /// write is published ([`is_published`]): there is nothing to adopt.
    /// Recording a copy of a published write would make every other machine
    /// wait for a push that moves a published name, which knives never does.
    NothingToAdopt,
    /// The write's event bears no `; unchecked:` mark, the write is
    /// unpublished, and the commit is that write re-signed or metaedited:
    /// the same change, parents and tree under another commit id. Adopting
    /// it records the commit that is pushed, which another machine can read,
    /// and changes no content.
    Rewritten,
    /// The write's event bears no `; unchecked:` mark, the write is
    /// unpublished and jj's default rule does not hold it immutable
    /// ([`kept_as_it_is`]), and
    /// the commit is that write itself, whose parent block is not true of
    /// its parents ([`release::read_parent_block`]): an older knives wrote
    /// it, or recorded a commit it did not write. Adopting
    /// it writes the block again on a copy of the write, with its change,
    /// parents and tree, and records that copy as it records a
    /// [`Self::Rewritten`] commit.
    Itself,
    /// Neither, in one of two cases.
    ///
    /// Where the write's event bears no `; unchecked:` mark, the commit is
    /// an older recorded write or a hand edit. Adopt then measures the
    /// commit against the recorded write it replaces ([`Replaced`]), and it
    /// can exit 1 for lost lines. Where this repository does not hold that
    /// write, or the event that records that write is marked `; unchecked:`,
    /// adopt measures against an automerge instead
    /// ([`release::baseline_write`]), and then it cannot exit 1. The newest
    /// event bears no mark, so the record ends none.
    ///
    /// Where the write's event is marked `; unchecked:`, the commit is any
    /// commit, the write itself and a copy of it included. Adopt then checks
    /// and measures the commit as any release knives could not check, and
    /// its record ends the mark.
    Neither,
}

/// How `held` stands to the newest recorded write of its name, saying so
/// where there is nothing to adopt ([`Newest::NothingToAdopt`]). A write
/// whose event is marked `; unchecked:` answers [`Newest::Neither`] before
/// the commit is read at all. Where the commit is the write itself, or that
/// write re-signed or metaedited, its parent block is read against its
/// parents: where it is not true and the commit is kept as it is
/// ([`kept_as_it_is`]: published, or held immutable by jj's default rule),
/// or the copy's write is published, each false line is named on stderr.
fn is_newest(repo: &RepoName, held: &Held, ledger: &[Entry]) -> anyhow::Result<Newest> {
    let Some((event, newest)) = recorded_write_events(ledger, &held.name).next() else {
        return Ok(Newest::Neither);
    };
    if knives::release_model::unchecked_mark(event).is_some() {
        return Ok(Newest::Neither);
    }
    let (shown, at) = (held.shown_name(), held.commit.short());
    let described = release::described_write(&newest);
    if held.commit == newest.commit {
        let block = release::read_parent_block(&held.message, &held.parents);
        let kept = if block.is_true() {
            None
        } else {
            match kept_as_it_is(held, ledger)? {
                None => return Ok(Newest::Itself),
                kept => kept,
            }
        };
        println!("{repo}: {shown} is at {at}, {described}; nothing to adopt");
        if let Some(why) = kept {
            name_kept_false_lines(repo, held, &why, &block.false_lines);
        }
        return Ok(Newest::NothingToAdopt);
    }
    if !held
        .opened
        .is_same_or_metadata_rewrite(&newest.commit, &held.commit)?
    {
        return Ok(Newest::Neither);
    }
    if !is_published(held, ledger, &newest.commit)? {
        return Ok(Newest::Rewritten);
    }
    println!(
        "{repo}: {shown} is at {at}, {described} re-signed or metaedited (same change, parents \
         and tree); nothing to adopt"
    );
    let block = release::read_parent_block(&held.message, &held.parents);
    name_kept_false_lines(repo, held, &published_reason(held), &block.false_lines);
    Ok(Newest::NothingToAdopt)
}

/// Why adopt must not write `held`'s parent lines again, as a reader is
/// told it, or `None` where it may: the commit is published
/// ([`is_published`], [`published_reason`]), or jj's default rule holds it
/// immutable ([`knives::jj::Repo::immutable_pin`]), read before any write.
fn kept_as_it_is(held: &Held, ledger: &[Entry]) -> anyhow::Result<Option<String>> {
    if is_published(held, ledger, &held.commit)? {
        return Ok(Some(published_reason(held)));
    }
    // The pin names a ref read from the repository.
    Ok(held.opened.immutable_pin(&held.commit)?.map(|pin| {
        format!(
            "jj's default rule holds {} at {} immutable, pinned by {}",
            held.shown_name(),
            held.commit.short(),
            inline_human_text(&pin)
        )
    }))
}

/// The reason a published release keeps its parent lines, as a reader is
/// told it ([`name_kept_false_lines`]).
fn published_reason(held: &Held) -> String {
    format!("{} is published", held.shown_name())
}

/// Whether the recorded write `write` of `held`'s name is published, read
/// on that commit itself and under every release scheme, a fixed release
/// included: the publish remote holds it ([`release::publish_remote_holds`]),
/// a tag is on it, or a `record: published` note of the name names it
/// ([`release::PublishedNotes::tag_or_note_publishes`]).
fn is_published(held: &Held, ledger: &[Entry], write: &CommitId) -> anyhow::Result<bool> {
    Ok(
        release::publish_remote_holds(&held.opened, write, held.published.as_ref())?
            || release::PublishedNotes::read(ledger, &held.name)
                .tag_or_note_publishes(&held.opened, write)?,
    )
}

/// Name on stderr each of `false_lines`, the false lines of `held`'s parent
/// block ([`release::false_parent_line_text`]), which adopt does not write
/// again for the reason `why` gives ([`kept_as_it_is`]).
fn name_kept_false_lines(repo: &RepoName, held: &Held, why: &str, false_lines: &[String]) {
    for line in false_lines {
        eprintln!(
            "{repo}: {}; {why}, so its parent lines are not written again",
            release::false_parent_line_text(&held.commit, line)
        );
    }
}

/// What every check reads: whose release, the commit to adopt, the ledger and
/// the write it replaces.
struct Adopting<'a, 'f> {
    fork: &'a Fork<'f>,
    held: &'a Held,
    ledger: &'a [Entry],
    replaced: &'a Replaced,
    /// How the commit stands to the newest recorded write ([`is_newest`]),
    /// never [`Newest::NothingToAdopt`].
    newest: Newest,
}

impl Adopting<'_, '_> {
    /// Whether the commit holds the newest recorded write's change, parents
    /// and tree, its event unmarked and the write unpublished: that write
    /// re-signed or metaedited ([`Newest::Rewritten`]), or the write itself
    /// with a parent block to write again ([`Newest::Itself`]).
    const fn holds_the_newest_write(&self) -> bool {
        matches!(self.newest, Newest::Rewritten | Newest::Itself)
    }

    /// Refuse, saying why, a commit that is not finished
    /// ([`refuse_unfinished_commit`]), and a hand edit of a published release
    /// the publish remote does not hold. For a commit that holds the newest
    /// recorded write's change, parents and tree, its event unmarked and the
    /// write unpublished ([`Self::holds_the_newest_write`]), only the refusal
    /// of a commit a workspace has checked out runs: its tree is that write's
    /// own, conflicts included, and it changes no content, so it is no hand
    /// edit, whatever tag names it or whether the publish remote holds it
    /// yet. `true` after refusing.
    fn refuse_unfinished(&self) -> anyhow::Result<bool> {
        let held = self.held;
        let release = (held.name.as_str(), &held.commit);
        if self.holds_the_newest_write() {
            return refuse_checked_out(&self.fork.name, &held.opened, release, "adopted");
        }
        if refuse_unfinished_commit(&self.fork.name, &held.opened, release, ("adopt", "adopted"))? {
            return Ok(true);
        }
        self.refuse_published()
    }

    /// Refuse a hand edit of a published release while the publish remote
    /// does not hold it: consumers were given the published commit, and
    /// adopting would record under its name a release they were never given.
    /// Published is read as the edit verbs read it, over the commit and the
    /// publish remote's, so the cut and every write print the same remedy
    /// ([`release::published_hand_edit_refusal`]). `true` after refusing.
    fn refuse_published(&self) -> anyhow::Result<bool> {
        let held = self.held;
        let Some(remedy) = release::published_hand_edit_refusal(
            (&held.opened, self.ledger),
            (&held.name, &held.commit, held.published.as_ref()),
            self.fork.entry,
        )?
        else {
            return Ok(false);
        };
        println!("{}: {remedy}", self.fork.name);
        Ok(true)
    }

    /// The commit's message with its parent block written again from its
    /// parents ([`release::rewritten_parent_block`]), where the block is not
    /// true of them and adopt may write it ([`kept_as_it_is`]). `None` where
    /// it is true, or where the commit is published or jj's default rule
    /// holds it immutable: each false line is then named on stderr, and the
    /// commit is recorded as it is.
    fn parent_block_rewrite(
        &self,
        adoption: &Adoption<'_>,
    ) -> anyhow::Result<Option<release::RewrittenParentBlock>> {
        let held = self.held;
        let Some(rewrite) =
            release::rewritten_parent_block(&held.name, &held.message, &adoption.provenance)
        else {
            return Ok(None);
        };
        // `is_newest` answers `Itself` only where nothing keeps the commit as
        // it is.
        if self.newest == Newest::Itself {
            return Ok(Some(rewrite));
        }
        let Some(why) = kept_as_it_is(held, self.ledger)? else {
            return Ok(Some(rewrite));
        };
        name_kept_false_lines(&self.fork.name, held, &why, &rewrite.dropped);
        Ok(None)
    }
}

/// Refuse, saying why, a commit that is not finished, as `adopt` and `cut
/// NAME --at` read one: it still has conflicts, or its conflicts cannot be
/// read, or a workspace has it checked out, where an edit would change it
/// once it is recorded. `name` is the release it would be recorded under;
/// `(verb, done)` name what is refused, as `("adopt", "adopted")`. `true`
/// after refusing.
pub(crate) fn refuse_unfinished_commit(
    repo: &RepoName,
    opened: &Repo,
    (name, commit): (&str, &CommitId),
    (verb, done): (&str, &str),
) -> anyhow::Result<bool> {
    // The release is a name read from the repository.
    let (shown, at) = (inline_human_text(name), commit.short());
    let conflicted = match opened.conflicted_files(commit.as_str()) {
        Ok(conflicted) => conflicted,
        Err(error) => {
            println!(
                "{repo}: could not read whether {shown} at {at} still has conflicts ({}), so it \
                 is not {done}",
                inline_human_text(&error.to_string())
            );
            return Ok(true);
        }
    };
    if !conflicted.is_empty() {
        println!(
            "{repo}: {shown} at {at} still has {} conflicted file(s), so it is not resolved yet; \
             resolve them, then {verb}:",
            conflicted.len()
        );
        // The paths are the repository's, each whole.
        for file in &conflicted {
            println!("    {}", inline_human_text(file));
        }
        return Ok(true);
    }
    refuse_checked_out(repo, opened, (name, commit), done)
}

/// Refuse, saying why, a commit a workspace has checked out, where an edit
/// in that workspace would change it once it is recorded under `name`.
/// `done` names what is refused, as `adopted`. `true` after refusing.
fn refuse_checked_out(
    repo: &RepoName,
    opened: &Repo,
    (name, commit): (&str, &CommitId),
    done: &str,
) -> anyhow::Result<bool> {
    // The release is a name read from the repository.
    let (shown, at) = (inline_human_text(name), commit.short());
    let change = opened.change_id_of(commit.as_str())?;
    let checked_out: Vec<String> = opened
        .workspaces()?
        .into_iter()
        .filter(|(_, working)| *working == change)
        .map(|(workspace, _)| inline_human_text(workspace.as_str()))
        .collect();
    if !checked_out.is_empty() {
        println!(
            "{repo}: {shown} at {at} is the working copy of workspace {}; run `jj new 'trunk()'` \
             there first, so editing in that workspace cannot change the {done} commit",
            checked_out.join(", ")
        );
        return Ok(true);
    }
    Ok(false)
}

/// Write `lines`, the held commit's message with a true parent block, as
/// the message of a copy of it with its tree, parents and change
/// ([`knives::jj::describe_commit`]), staged on `stage`: no head shows the
/// copy, and no bookmark moves to it, until the second pass of the adopt
/// lands the stage after the copy's push ([`record_in_two_passes`]). The
/// copy, or `None` after refusing, writing nothing, where a workspace's
/// working copy rests on a descendant of the held commit, which the rewrite
/// would move ([`knives::jj::JjError::WorkingCopyAbove`]). The refusal is
/// read in the view the rewrite starts from, so no working copy that moved
/// there since adopt opened the repository escapes it. This guard runs only
/// in the first pass: the second pass makes no rewrite, and the landing's
/// compare-and-swap refuses any working-copy move or new descendant that
/// could change the guard's answer during the push.
fn write_parent_lines(
    fork: &Fork<'_>,
    held: &Held,
    (lines, stage): (&release::RewrittenParentBlock, &mut knives::jj::Stage),
) -> anyhow::Result<Option<CommitId>> {
    match knives::jj::describe_commit(
        knives::jj::Writing::Staged(stage),
        &held.commit,
        (&lines.message, &parent_lines_operation(held)),
    ) {
        Ok(commit) => Ok(Some(commit)),
        Err(knives::jj::JjError::WorkingCopyAbove { workspaces, .. }) => {
            // The release and the workspaces are names read from the
            // repository.
            let resting: Vec<String> = workspaces
                .iter()
                .map(|workspace| inline_human_text(workspace))
                .collect();
            println!(
                "{}: the parent lines of {} at {} are to be written again, which moves every \
                 commit on it, and the working copy of workspace {} rests on it; run `jj new \
                 'trunk()'` there first, so the rewrite moves no working copy",
                fork.name,
                held.shown_name(),
                held.commit.short(),
                resting.join(", ")
            );
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// The description of the operation that writes `held`'s parent lines
/// again, staged and landed alike.
fn parent_lines_operation(held: &Held) -> String {
    format!(
        "knives: {}: write the parent lines of {} again",
        held.name,
        held.commit.short()
    )
}

/// What adopting measured: everything the event and the report say.
struct Adoption<'a> {
    change: ChangeId,
    /// The parents that are earlier writes of the name.
    carriers: Vec<CommitId>,
    /// Each parent with the name a reader knows it by.
    provenance: Vec<(String, CommitId)>,
    /// What the commit was measured against, as a reader is told.
    baseline: String,
    changes: ResolutionChanges,
    why: Option<&'a str>,
    /// The counts, one per member and changed file the baseline holds lines
    /// of it added.
    lost: Vec<LostLines>,
    /// The lines of the replaced write's superseded tips the adopted tree
    /// loses, not already lost by that write ([`superseded_tip_losses`]),
    /// then those of its Historical inherited members ([`kept_member_losses`]).
    tip_losses: Vec<knives::jj::EditLoss>,
    /// Historical inherited members kept without fabricating Git parents.
    kept_members: Vec<CommitId>,
    /// Kept members whose accepted losses used same-name supersession.
    supersession_losses: Vec<CommitId>,
    /// The exact qualifications and effective references measured this pass.
    supersessions: release::SupersessionEvidence,
    /// The reason that states those losses, where there are any.
    allow_loss: Option<&'a str>,
    /// The lines the report prints for the member bases: for each member
    /// parent not read from its fork point, the base it was read from or
    /// that none of its lines was read ([`HeldBase::line`]); then the lines
    /// of the kept-member and superseded-tip readings and of the same-name
    /// supersessions they used.
    bases: Vec<String>,
    /// Whether the baseline is a recorded write ([`Replaced::is_baseline`]).
    /// An automerge stands in for a write this repository does not hold or
    /// one marked unchecked, so its counts are printed and never make
    /// findings.
    against_write: bool,
}

impl Adoption<'_> {
    /// A loss a reviewer missed, which makes `adopt` exit with findings
    /// ([`LostLines::is_finding`]).
    fn loses_a_member(&self) -> bool {
        self.lost
            .iter()
            .any(|lost| lost.is_finding(self.against_write))
    }
}

/// Measure the commit against its baseline, or `None` after refusing a change
/// beyond the baseline's conflicts without `--why`, a loss reference this
/// repository does not hold, or a superseded tip's lost lines without
/// `--allow-loss`.
#[allow(
    clippy::too_many_lines,
    reason = "an adopt's baseline, member, kept-member and superseded-tip readings, the check \
              that every loss reference they read is held, and their one loss refusal are \
              measured together"
)]
fn measure<'a>(
    adopting: &Adopting<'_, '_>,
    (carriers, members): (Vec<CommitId>, Vec<CommitId>),
    (why, allow_loss): (Option<&'a str>, Option<&'a str>),
) -> anyhow::Result<Option<Adoption<'a>>> {
    let (fork, held, replaced) = (adopting.fork, adopting.held, adopting.replaced);
    let entry = fork.entry;
    let (baseline, described) = replaced.baseline(&members);
    let changes = knives::jj::resolution_changes(&held.opened, baseline, &held.commit)?;
    if !changes.beyond.is_empty() && why.is_none() {
        println!(
            "{}: {} at {} changes {} file(s) {described} left without a conflict, which is a \
             repair or a renumber rather than a resolution; say why with --why, which the record \
             keeps:",
            fork.name,
            held.shown_name(),
            held.commit.short(),
            changes.beyond.len()
        );
        for file in &changes.beyond {
            println!("    {}", inline_human_text(file));
        }
        return Ok(None);
    }
    let scheme = entry.release_scheme();
    let mut provenance = release::parent_sources(&held.opened, entry, &scheme, &held.parents)?;
    for (source, commit) in &mut provenance {
        if carriers.contains(commit) {
            *source = carrier_label(&held.name);
        }
    }
    // The trunk resolved before the release was read
    // (`refuse_unresolved_trunk`).
    let trunk = held.opened.resolve_commit(&entry.trunk_ref())?;
    let pins = knives::release_pins::Pins::for_release(adopting.ledger, &held.name);
    let mut forked = Vec::new();
    let mut bases = Vec::new();
    for (member, tip) in provenance
        .iter()
        .filter(|(_, commit)| members.contains(commit))
    {
        // The commit holds the member as a parent; on the trunk's
        // first-parent line its other parents give the member its base.
        let change_base = held.opened.change_base(tip, &trunk)?;
        let base = HeldBase::read(
            (&held.opened, &pins),
            (tip, &trunk),
            change_base,
            &held.parents,
        )?;
        bases.extend(base.line(member, &held.name));
        if let Some(base) = base.into_commit() {
            forked.push((member.as_str(), tip, base));
        }
    }
    let lost = lost_lines(&held.opened, &forked, (&held.commit, &changes))?;
    let baseline = LazyCompositionBaseline::new(adopting.ledger, entry);
    if refuses_an_unheld_reference(adopting)? {
        return Ok(None);
    }
    let mut kept = kept_member_losses(adopting, (&members, &trunk), &pins, &baseline)?;
    // Every loss reference this adopt carries, those `adopt_event` copies
    // from W and the supersession losses it appends, is read exactly once:
    // by `lost_lines`, by the kept-member reading, or here as a tip. None is
    // both in `forked` and compared by the kept-member reading, because
    // `kept_member_losses` skips a member of the commit and every member
    // `forked` holds is one.
    let read: Vec<CommitId> = forked.iter().map(|(_, tip, _)| (*tip).clone()).collect();
    let tips = replaced.superseded_tips(&read, &kept.read.compared);
    let mut tip_losses = superseded_tip_losses(
        adopting,
        (&tips, &provenance, &trunk),
        (&pins, &baseline, &members),
        (&mut kept.read.supersessions, &mut kept.read.readings),
    )?;
    kept.read.readings.extend(kept.read.supersessions.lines());
    let superseded = !tip_losses.is_empty();
    tip_losses.extend(kept.read.losses);
    if !tip_losses.is_empty() && allow_loss.is_none() {
        if superseded {
            println!(
                "  superseded tips {}",
                release::read_against_text(&replaced.write, &held.name)
            );
        }
        for line in &kept.read.readings {
            println!("{line}");
        }
        for line in member_loss_refusal(&fork.name, &held.name, &tip_losses) {
            println!("{line}");
        }
        return Ok(None);
    }
    bases.extend(kept.read.readings);
    preserve_inherited_fixes(
        (fork, &held.opened),
        (&mut release::CutSubject::Adopted(&held.commit), &members),
        (
            adopting.ledger,
            &baseline,
            &pins,
            replaced.inherited_predecessor.as_ref(),
        ),
        ("adopt", &held.name, Some(&changes)),
    )?;
    Ok(Some(Adoption {
        change: held.opened.change_id_of(held.commit.as_str())?,
        carriers,
        provenance,
        baseline: described,
        changes,
        why,
        lost,
        tip_losses,
        kept_members: kept.members,
        supersession_losses: kept.read.superseded,
        supersessions: kept.read.supersessions,
        allow_loss,
        bases,
        against_write: replaced.is_baseline(),
    }))
}

/// The kept members this adopt reads against their listing references, and
/// what that reading compared ([`KeptReadings::compared`]).
#[derive(Default)]
struct KeptMembers {
    members: Vec<CommitId>,
    read: KeptReadings,
}

/// Read kept members against their listing references, not just the paths an
/// automerge changed. A member rewrite off the predecessor must not hide a
/// newly lost inherited line from adopt's ordinary baseline comparison. Each
/// is read against its reference where the adopted commit lacks its lines
/// ([`read_kept_members`]).
fn kept_member_losses(
    adopting: &Adopting<'_, '_>,
    (members, trunk): (&[CommitId], &CommitId),
    pins: &knives::release_pins::Pins,
    baseline: &LazyCompositionBaseline<'_>,
) -> anyhow::Result<KeptMembers> {
    let (held, replaced) = (adopting.held, adopting.replaced);
    let mut kept = KeptMembers::default();
    let Some(predecessor) = &replaced.inherited_predecessor else {
        return Ok(kept);
    };
    if replaced.kept_members.is_empty() {
        return Ok(kept);
    }
    let opened = &held.opened;
    let base = release::members_base(opened, &held.commit, trunk)?;
    for member in &replaced.kept_members {
        if members.contains(member)
            || !knives::release_model::holds_kept_member(
                opened,
                [predecessor],
                Some(&base),
                member,
            )?
            || opened
                .standing_rewrites_of(member)?
                .iter()
                .any(|rewrite| members.contains(rewrite))
        {
            continue;
        }
        kept.members.push(member.clone());
    }
    let provenance = release::parent_sources(
        opened,
        adopting.fork.entry,
        &adopting.fork.entry.release_scheme(),
        &kept.members,
    )?;
    kept.read = read_kept_members(
        (opened, pins, baseline),
        (&held.name, trunk, &held.parents),
        provenance
            .iter()
            .map(|(label, member)| (label.as_str(), member)),
        (
            |label: &str, change: (&CommitId, &CommitId)| {
                opened.member_lines(label, change, &held.commit)
            },
            ReadReference::WhereMissing,
            |label: &str, member: &CommitId, write: Option<&RecordedCut>| {
                write.map_or_else(
                    || {
                        anyhow::anyhow!(
                            "refusing to adopt {}: kept member {}@{} has no recorded listing \
                             reference",
                            held.name,
                            label,
                            member
                        )
                    },
                    |write| {
                        anyhow::anyhow!(
                            "refusing to adopt {}: kept member {}@{} is read against {} of {}. {}",
                            held.name,
                            label,
                            member,
                            release::described_write(&write.as_write()),
                            write.name,
                            release::UNREAD_REFERENCE
                        )
                    },
                )
            },
        ),
    )?;
    Ok(kept)
}

/// Whether the adopt refused because this repository does not hold a loss
/// reference of the write it replaces: no reader can read that reference's
/// own lines, and the adopt never skips one.
fn refuses_an_unheld_reference(adopting: &Adopting<'_, '_>) -> anyhow::Result<bool> {
    let (fork, held, replaced) = (adopting.fork, adopting.held, adopting.replaced);
    for reference in &replaced.loss_references {
        if held.opened.held_commit(reference.as_str())?.is_none() {
            println!(
                "{}: refusing to adopt {} at {}: {} keeps {} as a loss reference, whose own \
                 lines this adopt reads; {}; nothing written",
                fork.name,
                held.shown_name(),
                held.commit.short(),
                release::described_write(&replaced.write),
                inline_human_text(reference.short()),
                release::UNREAD_REFERENCE
            );
            println!(
                "{}: fetch {} with `knives sync`, then run the adopt again",
                fork.name,
                inline_human_text(reference.short())
            );
            return Ok(true);
        }
    }
    Ok(false)
}

/// The lines of each superseded tip O, of `tips`, that the write W this
/// adopt replaces keeps as a loss reference ([`Replaced::superseded_tips`]),
/// that the adopted tree loses. O is read from its own base as the gate
/// reads a recorded member. W's already-lost lines are carried forward; at
/// its conflicted paths [`carry_tip_losses`] requires the earlier listing
/// write and every added side to lack them. A tip that the trunk contains
/// and the commit's parents reach has no change of its own to read;
/// `readings` says so, except for a member parent of the commit, which
/// [`measure`] already named.
fn superseded_tip_losses(
    adopting: &Adopting<'_, '_>,
    (tips, provenance, trunk): (&[CommitId], &[(String, CommitId)], &CommitId),
    (pins, baseline, members): (
        &knives::release_pins::Pins,
        &LazyCompositionBaseline<'_>,
        &[CommitId],
    ),
    (supersessions, readings): (&mut release::SupersessionEvidence, &mut Vec<String>),
) -> anyhow::Result<Vec<knives::jj::EditLoss>> {
    let (held, replaced) = (adopting.held, adopting.replaced);
    let mut losses = Vec::new();
    if tips.is_empty() {
        return Ok(losses);
    }
    let opened = &held.opened;
    for tip in tips {
        let mut label = tip.short().to_owned();
        for (source, parent) in provenance {
            if opened.is_ancestor(tip, parent)? {
                label = format!("{source}@{}", tip.short());
                break;
            }
        }
        let ordinary = opened.unpinned_member_base(tip, trunk, &held.parents)?;
        let base = pins
            .member_base(opened, (tip, trunk), &ordinary)?
            .unwrap_or(ordinary);
        if base == *tip {
            // `measure`'s base lines already name a member parent with no
            // base of its own, so the tip reader adds no second line.
            if !members.contains(tip) {
                readings.push(format!(
                    "  {}: its lines are not read: the trunk holds it and a parent of {} \
                     reaches it",
                    inline_human_text(&label),
                    inline_human_text(&held.name)
                ));
            }
            continue;
        }
        let mut lines = opened.member_lines(&label, (&base, tip), &held.commit)?;
        if !lines.lost.is_empty() {
            carry_tip_losses(
                opened,
                (&base, tip),
                (&replaced.write.commit, baseline),
                (&mut lines, supersessions),
            )?;
        }
        losses.extend(tip_losses(&label, &lines));
    }
    Ok(losses)
}

/// Carry forward O's lines that W already lacks. At a path W leaves
/// conflicted, W alone proves nothing: carry a line only if O's newest
/// listing write before W, held here, lacks it too, and W's merged content
/// outside its conflict regions and every side a region adds lack it.
/// Where that write is absent, only the effective held reference that
/// same-name supersession reaches from it is read
/// ([`release::member_reference_before`]); its zero outcome carries nothing.
/// Bases never count. If that earlier write or the conflict cannot be
/// read, nothing is carried forward at that path, and where W cannot be
/// read, nothing is carried forward at all. A commit cannot be read where
/// this repository does not hold it ([`JjError::Revision`]); every other
/// error of the store is returned, never read as a commit that lacks
/// nothing.
fn carry_tip_losses(
    opened: &Repo,
    (base, tip): (&CommitId, &CommitId),
    (write, baseline): (&CommitId, &LazyCompositionBaseline<'_>),
    (lines, supersessions): (&mut MemberLines, &mut release::SupersessionEvidence),
) -> Result<(), JjError> {
    let written = match opened.member_lines(&lines.label, (base, tip), write) {
        Ok(written) => written,
        Err(JjError::Revision { .. }) => return Ok(()),
        Err(error) => return Err(error),
    };
    lines.carry_forward(&written);
    let mut earlier = None;
    for conflict in written.lost.iter().filter(|lost| {
        lost.kind == LostKind::Conflict && lost.conflict == Some(ConflictAt::Release)
    }) {
        if !lines
            .lost
            .iter()
            .any(|lost| !lost.carried_forward && lost.path == conflict.path)
        {
            continue;
        }
        if earlier.is_none() {
            earlier = Some(earlier_reference(
                opened,
                (tip, write),
                baseline.get(),
                supersessions,
            )?);
        }
        let Some(Some(reference)) = earlier else {
            continue;
        };
        let before = match opened.member_lines_at(
            &lines.label,
            (base, tip),
            (&reference.commit, std::slice::from_ref(&conflict.path)),
        ) {
            Ok(before) => before,
            Err(JjError::Revision { .. }) => continue,
            Err(error) => return Err(error),
        };
        let sides =
            match opened.member_lines_by_side(&lines.label, (base, tip), (write, &conflict.path)) {
                Ok(Some(sides)) => sides,
                Ok(None) | Err(JjError::Revision { .. }) => continue,
                Err(error) => return Err(error),
            };
        lines.carry_forward_where_each(&before, &sides);
    }
    Ok(())
}

/// The held reference O is read against at W's conflicted paths: O's newest
/// listing write before W where this repository holds it, or the effective
/// held reference that same-name supersession reaches from it
/// ([`release::member_reference_before`]), whose evidence joins
/// `supersessions`. Today's absent, stand-in and unlisted answers read
/// nothing there, nor does supersession's zero outcome.
fn earlier_reference<'b>(
    opened: &Repo,
    (tip, write): (&CommitId, &CommitId),
    baseline: &'b knives::release_model::CompositionBaseline<'_>,
    supersessions: &mut release::SupersessionEvidence,
) -> Result<Option<&'b RecordedCut>, JjError> {
    Ok(
        match release::member_reference_before(opened, baseline, tip, write)? {
            release::MemberReference::Held(listing) => Some(listing),
            release::MemberReference::Superseded(resolved) => {
                let held = resolved.effective.held();
                supersessions.record(tip, resolved);
                held
            }
            release::MemberReference::StandIn(_)
            | release::MemberReference::Absent(_)
            | release::MemberReference::AbsentNewest(_)
            | release::MemberReference::Unlisted => None,
        },
    )
}

/// An adopt's refusal for the superseded tips' and kept members' lines its
/// tree loses: each path, tip and line, as an advance names them, then the
/// remedy. The release's name and every loss are repository text, so each
/// is escaped.
fn member_loss_refusal(
    repo: &RepoName,
    release: &str,
    losses: &[knives::jj::EditLoss],
) -> Vec<String> {
    let shown = inline_human_text(release);
    let mut lines = loss_lines(losses, |path, member| {
        format!(
            "{repo}: refusing to adopt {shown}: {path} would lose {member}'s lines; nothing written"
        )
    });
    lines.push(format!(
        "{repo}: put the named lines back by hand, or run `knives release adopt {} \
         --allow-loss <reason>` to record their loss",
        shell_word(release)
    ));
    lines
}

/// One member's added lines of one changed file that the baseline holds,
/// never none, and how many of them the resolution does not hold.
struct LostLines {
    member: String,
    file: String,
    /// The member's added lines the baseline holds: the ones a resolution
    /// can lose. A line an earlier recorded write already lost is no line
    /// here, so a loss is never charged twice.
    counted: usize,
    /// Of those, the ones the resolution holds fewer times than the baseline.
    lost: usize,
    /// Whether the baseline left the file conflicted.
    conflicted: bool,
    /// Whether the baseline held one of the blocks the member added and the
    /// resolution holds none of them ([`block_appears`]).
    dropped: bool,
}

impl LostLines {
    /// Measured against a recorded write (`against_write`), a file the
    /// baseline left without a conflict is never part of a resolution, so
    /// any lost line of it is a finding, except in a release log
    /// ([`knives::changelog_union::eligible`]), where a renumber rewrites a
    /// member's heading. In a release log or a conflicted file partial loss
    /// is the normal shape of a resolution, so the finding is a member none
    /// of whose blocks is left. Against an automerge nothing is a finding.
    fn is_finding(&self, against_write: bool) -> bool {
        if !against_write {
            false
        } else if !self.conflicted && !knives::changelog_union::eligible(&self.file) {
            self.lost > 0
        } else {
            self.dropped
        }
    }
}

/// For each file the commit changes against its baseline and each member
/// of `forked` that added lines to it, the member's added non-blank lines,
/// from its base to its tip, that the baseline holds and the resolution
/// holds fewer times, and whether the resolution dropped every block of them
/// the baseline held.
///
/// `forked` holds each member read, by its label, with its tip and its base
/// by spec R6 ([`HeldBase`]). So a trunk commit that the member's tip does
/// not hold is never charged to it. A base on the trunk's first-parent line
/// ([`HeldBase::Line`]) is a commit that another parent holds. It charges
/// the member with each trunk commit between that base and where the member
/// began. Counted as a multiset because a release log repeats lines
/// (`### Added`) that one member adding and another keeping must not
/// cancel.
/// Every file the commit changes is counted, a file the baseline left without
/// a conflict too: restoring such a file can drop a member's line as surely as
/// resolving a conflict can.
fn lost_lines(
    opened: &Repo,
    forked: &[(&str, &CommitId, CommitId)],
    (resolution, changes): (&CommitId, &ResolutionChanges),
) -> anyhow::Result<Vec<LostLines>> {
    let mut lost = Vec::new();
    let files = changes
        .resolved
        .iter()
        .map(|file| (file, true))
        .chain(changes.beyond.iter().map(|file| (file, false)));
    for (file, conflicted) in files {
        let resolved = opened.file_bytes(resolution, file)?.unwrap_or_default();
        let baseline: Vec<&[u8]> = changes
            .baseline
            .get(file)
            .map(|sides| sides.iter().map(Vec::as_slice).collect())
            .unwrap_or_default();
        let lines = FileLines::new(&baseline, &resolved);
        for &(member, tip, ref base) in forked {
            // A member that left the file as it found it added no line of it.
            if opened.same_path_value(base, tip, file)? {
                continue;
            }
            let before = opened.file_bytes(base, file)?.unwrap_or_default();
            let after = opened.file_bytes(tip, file)?.unwrap_or_default();
            let (counted, absent) = lines.counted_and_lost((&before, &after));
            if counted > 0 {
                lost.push(LostLines {
                    member: member.to_owned(),
                    file: file.clone(),
                    counted,
                    lost: absent,
                    conflicted,
                    dropped: blocks_dropped(
                        (&before, &after),
                        (&baseline, &resolved),
                        knives::changelog_union::eligible(file),
                    ),
                });
            }
        }
    }
    Ok(lost)
}

/// Each non-blank line of `text`, with how many times it occurs.
fn line_counts(text: &[u8]) -> BTreeMap<&[u8], usize> {
    let mut counts = BTreeMap::new();
    for line in text.split(|byte| *byte == b'\n') {
        if !line.iter().all(u8::is_ascii_whitespace) {
            *counts.entry(line).or_insert(0) += 1;
        }
    }
    counts
}

/// The lines one changed file's baseline and resolution hold, counted once
/// for every member that added lines to it.
struct FileLines<'a> {
    /// Each non-blank line the baseline holds, as often as the side holding
    /// it most.
    kept: BTreeMap<&'a [u8], usize>,
    /// Each non-blank line the resolution holds, with how many times.
    held: BTreeMap<&'a [u8], usize>,
}

impl<'a> FileLines<'a> {
    /// A baseline the file is conflicted in holds each side's lines:
    /// `baseline` is every side's file, never the markers a materialized
    /// conflict shows.
    fn new(baseline: &[&'a [u8]], resolution: &'a [u8]) -> Self {
        let mut kept: BTreeMap<&[u8], usize> = BTreeMap::new();
        for side in baseline {
            for (line, count) in line_counts(side) {
                let most = kept.entry(line).or_insert(0);
                *most = (*most).max(count);
            }
        }
        Self {
            kept,
            held: line_counts(resolution),
        }
    }

    /// How many of the non-blank lines `after` adds to `before` (as a
    /// multiset) the baseline holds, and how many of those the resolution
    /// holds fewer times than the baseline does, each line capped at the
    /// member's own count.
    fn counted_and_lost(&self, (before, after): (&[u8], &[u8])) -> (usize, usize) {
        let (before, after) = (line_counts(before), line_counts(after));
        let mut counted = 0;
        let mut lost = 0;
        for (line, count) in after {
            let new = count.saturating_sub(before.get(line).copied().unwrap_or(0));
            let in_baseline = self.kept.get(line).copied().unwrap_or(0);
            counted += new.min(in_baseline);
            lost += new.min(in_baseline.saturating_sub(self.held.get(line).copied().unwrap_or(0)));
        }
        (counted, lost)
    }
}

/// The lines of `text`, without the empty one after its last newline.
fn lines_of(text: &[u8]) -> Vec<&[u8]> {
    let mut lines: Vec<&[u8]> = text.split(|byte| *byte == b'\n').collect();
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

/// The blocks a member added to a file: each contiguous run of lines its
/// change from `before` to `after` writes, a run of blank lines left out. In
/// a release log (`release_log`) a run is split where a section begins (a
/// line starting `## `): one member's change can add several sections, and
/// a resolution can rightly put another member's section between them.
fn added_blocks<'a>(before: &'a [u8], after: &'a [u8], release_log: bool) -> Vec<Vec<&'a [u8]>> {
    use jj_lib::diff::{ContentDiff, DiffHunkKind};
    let mut blocks = Vec::new();
    for hunk in ContentDiff::by_line([before, after]).hunks() {
        let Some(added) = hunk
            .contents
            .get(1)
            .filter(|_| hunk.kind == DiffHunkKind::Different)
        else {
            continue;
        };
        let mut block: Vec<&[u8]> = Vec::new();
        for line in lines_of(added) {
            if release_log && line.starts_with(b"## ") && !block.is_empty() {
                blocks.push(std::mem::take(&mut block));
            }
            block.push(line);
        }
        blocks.push(block);
    }
    blocks.retain(|block| {
        block
            .iter()
            .any(|line| !line.iter().all(u8::is_ascii_whitespace))
    });
    blocks
}

/// Whether `text` holds `block`: a contiguous run of as many lines that
/// differs from it in at most one line, so a block whose heading was
/// renumbered is still there and one cut down or rewritten is not. A block
/// of fewer than three lines must appear exactly, or a heading alone would
/// hold a two-line section.
fn block_appears(block: &[&[u8]], text: &[u8]) -> bool {
    let tolerance = usize::from(block.len() >= 3);
    lines_of(text).windows(block.len()).any(|window| {
        window
            .iter()
            .zip(block)
            .filter(|(line, wanted)| line != wanted)
            .count()
            <= tolerance
    })
}

/// Whether the resolution dropped the member's change to a file: the
/// baseline held one of the blocks it added ([`added_blocks`]) and the
/// resolution holds none of them. A block an earlier recorded write already
/// dropped is not charged again.
fn blocks_dropped(
    (before, after): (&[u8], &[u8]),
    (baseline, resolution): (&[&[u8]], &[u8]),
    release_log: bool,
) -> bool {
    let blocks = added_blocks(before, after, release_log);
    let held = blocks
        .iter()
        .any(|block| baseline.iter().any(|side| block_appears(block, side)));
    held && !blocks.iter().any(|block| block_appears(block, resolution))
}

/// Adopt the commit `held` holds: stage the parent lines' rewrite where its
/// parent block is not true and nothing keeps it as it is
/// ([`kept_as_it_is`]: published, or held immutable by jj's default rule),
/// then, once the commit it records is pushed and the second pass agrees,
/// land it, abandon the earlier writes nothing rests on, record the event and
/// report ([`record_in_two_passes`]). Every refusal comes first, so a refused
/// adopt writes nothing at all, and the commit is pushed to the fork's
/// publish remote before anything moves, with no lock held, so a refused push
/// moves no bookmark and records nothing; nor does a second pass whose
/// checks or compare-and-swap find the fork changed during the push.
/// `ledger` is the ledger the plan read, a fixed branch's writes in the order
/// of their history ([`release::Fetched::plan`]), so the write an adopt
/// replaces, and the newest write it checks, is never the record of a release
/// that a newer write descends from.
#[allow(
    clippy::too_many_lines,
    reason = "an adopt's checks, its staged rewrite, its confirmation and its event are one ordered pass"
)]
fn adopt(
    fork: &Fork<'_>,
    (held, ledger): (&Held, &[Entry]),
    reasons: (Option<&str>, Option<&str>),
    (bound, recording): (Bound<'_>, &mut Recording<'_, CommitId>),
) -> anyhow::Result<Exit> {
    let repo = &fork.name;
    let writes = EarlierWrites::read(&held.opened, &held.name, ledger, held.published.as_ref())?;
    // The fast-forward over a published release that no event records gives
    // the commit that release as a parent, and the adopt would record it as
    // a carrier, never as a release: so it waits for that release's record.
    if let Some(refusal) =
        release::unrecorded_published_refusal(&held.in_hand(ledger, &writes), fork.entry)?
    {
        println!("{repo}: adopt refused, nothing written: {refusal}");
        return Ok(Exit::Incomplete);
    }
    match held.standing((ledger, &writes))? {
        release::InHandWrite::NoRecord => {
            println!(
                "{repo}: the ledger records no cut or edit of {}, so there is no write for {} \
                 to replace; cut the release first, or, for a release cut outside knives, \
                 `knives release cut <name> --at <commit>`",
                held.shown_name(),
                held.commit.short()
            );
            return Ok(Exit::Incomplete);
        }
        release::InHandWrite::Unchecked(release::Unchecked::NoMatch(no_match)) => {
            let entry = fork.entry;
            let refusal =
                release::no_match_refusal(&held.in_hand(ledger, &writes), &no_match, entry)?;
            println!("{repo}: {refusal}");
            return Ok(Exit::Incomplete);
        }
        release::InHandWrite::Recorded
        | release::InHandWrite::Unrecorded { .. }
        | release::InHandWrite::Unchecked(
            release::Unchecked::WriteAbsent(_) | release::Unchecked::Inherited { .. },
        ) => {}
    }
    let newest = is_newest(repo, held, ledger)?;
    if newest == Newest::NothingToAdopt {
        return Ok(Exit::Ok);
    }
    let (carriers, members) = writes.partition(&held.parents);
    // The standing found the write that equals the commit or matches its
    // members, so there is one to replace.
    let Some(replaced) = Replaced::read(held, fork.entry, (ledger, &writes), &members)? else {
        return Ok(Exit::Incomplete);
    };
    let adopting = Adopting {
        fork,
        held,
        ledger,
        replaced: &replaced,
        newest,
    };
    if adopting.refuse_unfinished()? {
        return Ok(Exit::Incomplete);
    }
    let Some(adoption) = measure(&adopting, (carriers, members), reasons)? else {
        return Ok(Exit::Incomplete);
    };
    let rewrite = adopting.parent_block_rewrite(&adoption)?;
    // The first pass stages the rewrite, where there is one; the commit it
    // records, the held commit or the staged copy, is pushed between the
    // passes. The second reads that commit from the first and writes none.
    // Either stage watches the release: just before the record, the landing
    // reads Git's refs once more, and refuses where the release's bookmark
    // or its remote ref moved since this pass read them, as where a stage
    // that writes nothing lands ([`knives::jj::Stage::watch`]).
    let (recorded, staged) = match (recording.pass(), &rewrite) {
        (Pass::Build, None) => {
            let mut stage = knives::jj::Stage::new(&fork.checkout.path);
            stage.watch(&held.opened, &held.name);
            (Cow::Borrowed(&held.commit), stage.finish())
        }
        (Pass::Build, Some(lines)) => {
            let mut stage = knives::jj::Stage::new(&fork.checkout.path);
            stage.watch(&held.opened, &held.name);
            match write_parent_lines(fork, held, (lines, &mut stage))? {
                Some(written) => (Cow::Owned(written), stage.finish()),
                None => return Ok(Exit::Incomplete),
            }
        }
        (Pass::Confirm(prepared), _) => (Cow::Borrowed(&prepared.carried), None),
    };
    let event = adopt_event(&adopting, &adoption, &recorded)?;
    let verdict = Verdict::default()
        .fact("the adopted commit", &held.commit)
        .fact("its publish remote's commit", &held.published)
        .fact("how it stands to the newest write", &adopting.newest)
        .fact("the parent lines it writes", &rewrite)
        .fact("the member bases", &adoption.bases)
        .fact("the same-name supersessions", &adoption.supersessions)
        .fact("the adopt event", &event)
        .fact("the exit", &adoption.loses_a_member());
    if matches!(recording.pass(), Pass::Build) {
        recording.prepare(Prepared {
            writes: vec![(Namespace::Adopts, recorded.as_ref().clone())],
            staged,
            verdict,
            report: Vec::new(),
            carried: recorded.into_owned(),
        });
        return Ok(Exit::Ok);
    }
    drop(recorded);
    let Some(confirmed) = recording.confirm(&verdict, &parent_lines_operation(held))? else {
        return Ok(Exit::Incomplete);
    };
    let recorded = confirmed.carried;
    // Each earlier write that is now a visible head nothing rests on goes, as
    // after a cut: a resolution with its own change id leaves the write it
    // replaces as exactly such a head, which audit names as anonymous.
    let abandoned = knives::jj::abandon_unheld_writes(
        &fork.checkout.path,
        writes.commits(),
        Some(&recorded),
        &format!(
            "knives: {}: abandon earlier writes nothing rests on",
            held.name
        ),
    )?;
    scribe_for(fork, bound)?.record(&event.draft())?;
    report(&adopting, &adoption, (&recorded, rewrite.as_ref()));
    report_abandoned_earlier(repo, &held.name, &abandoned.abandoned);
    report_hidden(repo, &held.name, &abandoned.hidden);
    Ok(if adoption.loses_a_member() {
        Exit::Findings
    } else {
        Exit::Ok
    })
}

/// Put `parents`, the replaced write's records then its carriers, in the
/// adopted commit's actual parent order, each with its own branch labels.
/// Only an adopt of a Historical record, or of a write that keeps its
/// inherited predecessor, reorders them ([`adopt_event`]). As in
/// `matched_write`, exact identities are matched before same-change rewrites,
/// and a recorded parent this repository does not hold matches no rewrite.
fn adopted_parents(held: &Held, parents: &mut [RecordedParent]) -> anyhow::Result<()> {
    anyhow::ensure!(
        parents.len() == held.parents.len(),
        "cannot record adopt of {}: its recorded and actual parent counts differ",
        held.commit
    );
    for (at, commit) in held.parents.iter().enumerate() {
        if parents
            .get(at)
            .is_some_and(|parent| parent.commit == commit.as_str())
        {
            continue;
        }
        if let Some(from) = parents
            .iter()
            .position(|parent| parent.commit == commit.as_str())
        {
            parents.swap(at, from);
        }
    }
    for (at, commit) in held.parents.iter().enumerate() {
        if parents
            .get(at)
            .is_some_and(|parent| parent.commit == commit.as_str())
        {
            continue;
        }
        let change = held.opened.change_id_of(commit.as_str())?;
        let mut matched = None;
        for (from, (parent, actual)) in parents.iter().zip(&held.parents).enumerate().skip(at) {
            if parent.commit != actual.as_str()
                && held.opened.resolve_commit(&parent.commit).is_ok()
                && held.opened.change_id_of(&parent.commit)? == change
            {
                matched = Some(from);
                break;
            }
        }
        let from = matched.ok_or_else(|| {
            anyhow::anyhow!(
                "cannot record adopt of {}: no recorded parent matches actual parent {commit}",
                held.commit
            )
        })?;
        parents.swap(at, from);
    }
    Ok(())
}

/// The event that records `recorded`, the held commit or the copy whose
/// parent lines adopt wrote again ([`write_parent_lines`]), as the name's
/// newest write: an edit event, which `recorded_writes`, audit and every
/// knives that reads edit events take with no change. Its evidence is that
/// commit, then each parent it lists ([`Adoption::provenance`]). Its
/// `parents` are the replaced write's, copied with the branches they were
/// recorded under; then one per carrier, labelled. No reader takes a
/// labelled parent for a member. After a Historical record, or a write that
/// keeps its inherited predecessor, they take the adopted commit's Git parent
/// order ([`adopted_parents`]). Its `fix_files` list the files of its fix
/// by hand ([`fix_files`]). It is built before anything lands, so the second
/// pass compares it whole before it appends it.
fn adopt_event(
    adopting: &Adopting<'_, '_>,
    adoption: &Adoption<'_>,
    recorded: &CommitId,
) -> anyhow::Result<EventDraft> {
    let held = adopting.held;
    let mut parents = adopting.replaced.parents.clone();
    parents.extend(adoption.carriers.iter().map(|carrier| RecordedParent {
        commit: carrier.as_str().to_owned(),
        branches: vec![carrier_label(&held.name)],
    }));
    if adopting.replaced.inherited_predecessor.is_some() {
        adopted_parents(held, &mut parents)?;
    }
    let mut evidence = std::iter::once(recorded)
        .chain(adoption.provenance.iter().map(|(_, commit)| commit))
        .map(ToString::to_string)
        .collect();
    let kept = super::release_cut::keep_recorded_members(&adoption.kept_members, &mut evidence);
    let mut text = edit_event_text(
        &held.name,
        (recorded, &adoption.change),
        &adoption.provenance,
        &format!(
            "adopted: {}{}",
            adopted_text(adopting.replaced, adoption),
            loss_event_text(&adoption.tip_losses, adoption.allow_loss)
        ),
    );
    text.push_str(&kept);
    let mut loss_references: Vec<String> = adopting
        .replaced
        .loss_references
        .iter()
        .map(|tip| tip.as_str().to_owned())
        .collect();
    for member in &adoption.supersession_losses {
        if !loss_references.iter().any(|tip| tip == member.as_str()) {
            loss_references.push(member.as_str().to_owned());
        }
    }
    Ok(EventDraft {
        subject: Some(held.name.clone()),
        historical: None,
        inherited_predecessor: adopting
            .replaced
            .inherited_predecessor
            .as_ref()
            .map(ToString::to_string),
        text,
        evidence,
        parents,
        fix_files: fix_files(&adoption.changes),
        loss_references,
    })
}

/// The adopt event's `fix_files`: the files `changes` resolved by hand,
/// then those it changed beyond the conflicts, each path whole. Its text
/// names them too, joined by `, `, as every knives reads them; a path that
/// holds a separator reads back whole only from this list. The cut event of
/// a release of plain commits lists the change of those commits so too.
pub(crate) fn fix_files(changes: &ResolutionChanges) -> Vec<FixFile> {
    let resolved = changes
        .resolved
        .iter()
        .map(|path| (path, FixChange::Resolved));
    let beyond = changes.beyond.iter().map(|path| (path, FixChange::Beyond));
    resolved
        .chain(beyond)
        .map(|(path, change)| FixFile {
            path: path.clone(),
            change,
        })
        .collect()
}

/// What the adopt event says changed, raw: the ledger keeps what the caller
/// and the repository said, and a reader escapes it.
fn adopted_text(replaced: &Replaced, adoption: &Adoption<'_>) -> String {
    let mut parts = vec![format!(
        "replaces {}; measured against {}",
        replaced.described(),
        adoption.baseline
    )];
    let changes = &adoption.changes;
    if !changes.resolved.is_empty() {
        parts.push(format!("{ADOPTED_RESOLVED}{}", changes.resolved.join(", ")));
    }
    match (changes.beyond.is_empty(), adoption.why) {
        (false, why) => parts.push(format!(
            "{ADOPTED_BEYOND}{} (why: {})",
            changes.beyond.join(", "),
            why.unwrap_or_default()
        )),
        (true, Some(why)) => parts.push(format!("why: {why}")),
        (true, None) => {}
    }
    if !adoption.carriers.is_empty() {
        let shorts: Vec<&str> = adoption.carriers.iter().map(CommitId::short).collect();
        parts.push(format!("carriers: {}", shorts.join(", ")));
    }
    if !adoption.lost.is_empty() {
        let counts: Vec<String> = adoption
            .lost
            .iter()
            .map(|lost| {
                format!(
                    "{} {} of {} in {}",
                    lost.member, lost.lost, lost.counted, lost.file
                )
            })
            .collect();
        parts.push(format!("added lines absent: {}", counts.join(", ")));
    }
    parts.join("; ")
}

/// Say what was adopted: the commit recorded, the write it replaces and the
/// baseline, and whether the held commit is that write re-signed or
/// metaedited; where its parent lines were written again, the held commit,
/// the copy recorded and each line dropped, added and kept
/// ([`report_parent_lines`]); the files resolved by hand; the files changed
/// beyond the conflicts, with the reason; each member's lost lines, then the
/// base of each member that the trunk holds on its first-parent line
/// ([`HeldBase::line`]); each carrier, labelled; and each `### ` heading
/// that a release log's one `[Unreleased]` section holds more than once
/// ([`release::report_repeated_headings`]).
fn report(
    adopting: &Adopting<'_, '_>,
    adoption: &Adoption<'_>,
    (recorded, rewrite): (&CommitId, Option<&release::RewrittenParentBlock>),
) {
    let (repo, held, replaced) = (&adopting.fork.name, adopting.held, adopting.replaced);
    // Names, paths and labels are read from the repository, and the reason is
    // the caller's; each is escaped.
    println!(
        "{repo}: adopted {} as the newest write of {}, replacing {}",
        recorded.short(),
        held.shown_name(),
        replaced.described()
    );
    if adopting.newest == Newest::Rewritten {
        println!(
            "  {} is {} re-signed or metaedited (same change, parents and tree): no content \
             changed",
            held.commit.short(),
            replaced.write.commit.short()
        );
    }
    if let Some(rewrite) = rewrite {
        report_parent_lines((&held.commit, recorded), rewrite);
    }
    println!("  baseline: {}", adoption.baseline);
    let changes = &adoption.changes;
    if changes.resolved.is_empty() {
        println!("  no file resolved by hand");
    } else {
        println!("  {} file(s) resolved by hand:", changes.resolved.len());
        for file in &changes.resolved {
            println!("    {}", inline_human_text(file));
        }
    }
    if changes.beyond.is_empty() {
        if let Some(why) = adoption.why {
            println!("  why: {}", inline_human_text(why));
        }
    } else {
        println!(
            "  {} file(s) changed beyond the baseline's conflicts, because: {}",
            changes.beyond.len(),
            inline_human_text(adoption.why.unwrap_or_default())
        );
        for file in &changes.beyond {
            println!("    {}", inline_human_text(file));
        }
    }
    for lost in &adoption.lost {
        let line = format!(
            "{}: {} of {} added line(s) of {} absent from the resolution",
            inline_human_text(&lost.member),
            lost.lost,
            lost.counted,
            inline_human_text(&lost.file)
        );
        // A loss that makes the exit findings is flagged, saying which.
        if !lost.is_finding(adoption.against_write) {
            println!("  {line}");
        } else if lost.lost == lost.counted {
            println!("  !! {line}: every line it added is gone");
        } else if lost.conflicted || knives::changelog_union::eligible(&lost.file) {
            println!("  !! {line}: none of the blocks it added is left");
        } else {
            println!("  !! {line}: a file the baseline left without a conflict");
        }
    }
    for line in allowed_loss_lines(repo, &held.name, &adoption.tip_losses) {
        println!("{line}");
    }
    for line in &adoption.bases {
        println!("{line}");
    }
    for carrier in &adoption.carriers {
        println!(
            "  carrier {}: {}",
            carrier.short(),
            inline_human_text(&carrier_label(&held.name))
        );
    }
    release::report_repeated_headings(&adopting.fork.checkout.path, recorded);
}

/// Say that the parent lines of `held`, the commit adopt found, were written
/// again from its parents as `written`, with the same change, parents and
/// tree, then each line dropped, each line added and each line that is no
/// parent line, kept. Each line is the repository's, escaped.
fn report_parent_lines(
    (held, written): (&CommitId, &CommitId),
    lines: &release::RewrittenParentBlock,
) {
    println!(
        "  parent lines of {} written again from its parents as {} (same change, parents and \
         tree):",
        held.short(),
        written.short()
    );
    for (verb, lines) in [
        ("dropped", &lines.dropped),
        ("added", &lines.added),
        ("kept", &lines.kept),
    ] {
        for line in lines {
            println!("    {verb} `{}`", inline_human_text(line));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FileLines, LostLines, block_appears, blocks_dropped};

    /// One member's counts against one file's baseline and resolution
    /// ([`FileLines::counted_and_lost`]).
    fn counted_and_lost(
        (before, after): (&[u8], &[u8]),
        baseline: &[&[u8]],
        resolution: &[u8],
    ) -> (usize, usize) {
        FileLines::new(baseline, resolution).counted_and_lost((before, after))
    }

    #[test]
    fn a_line_the_resolution_holds_counts_as_held() {
        // Given: a member that adds one line to a file the baseline holds,
        // and a resolution that keeps it beside another member's.
        // When: the member's added lines are counted against the resolution.
        // Then: one counted, none absent.
        assert_eq!(
            counted_and_lost(
                (b"base\n", b"base\nalpha\n"),
                &[b"base\nalpha\n"],
                b"base\nalpha\nbeta\n"
            ),
            (1, 0)
        );
    }

    #[test]
    fn a_resolution_restored_from_the_base_holds_none_of_the_members_lines() {
        assert_eq!(
            counted_and_lost(
                (b"base\n", b"base\nbeta\nmore\n"),
                &[b"base\nbeta\nmore\n"],
                b"base\n"
            ),
            (2, 2)
        );
    }

    #[test]
    fn added_lines_count_as_a_multiset_and_blank_lines_not_at_all() {
        // Given: a member that adds one line twice with a blank line between,
        // a baseline holding both, and a resolution holding that line once.
        // When: its added lines are counted.
        // Then: the line was added twice and is absent once; the blank line
        // is no line at all.
        assert_eq!(
            counted_and_lost(
                (b"base\n", b"base\nx\n\nx\n"),
                &[b"base\nx\n\nx\n"],
                b"base\nx\n"
            ),
            (2, 1)
        );
    }

    #[test]
    fn a_line_the_baseline_already_lost_is_not_charged_again() {
        // Given: a member that added two lines, a baseline (an earlier
        // recorded write) that already holds only one, and a resolution that
        // holds neither.
        // When: its added lines are counted.
        // Then: only the line the baseline held is counted, and lost.
        assert_eq!(
            counted_and_lost(
                (b"base\n", b"base\nkept\ngone\n"),
                &[b"base\nkept\n"],
                b"base\n"
            ),
            (1, 1)
        );
    }

    #[test]
    fn a_conflicted_baseline_holds_each_sides_lines() {
        // Given: a baseline whose file is conflicted between the member's side
        // and another's, and a resolution keeping the other side only.
        // When: the member's added lines are counted.
        // Then: the member's line is held by the baseline through its side,
        // so it is counted and lost.
        assert_eq!(
            counted_and_lost(
                (b"base\n", b"base\nalpha\n"),
                &[b"base\nalpha\n", b"base\nbeta\n"],
                b"base\nbeta\n"
            ),
            (1, 1)
        );
    }

    #[test]
    fn a_line_the_baseline_holds_more_often_than_the_resolution_is_lost() {
        // Given: a member that added a line once, a baseline holding it twice
        // (another member added it too), and a resolution holding it once.
        // When: its added lines are counted.
        // Then: the line is lost once, capped at the member's own count.
        assert_eq!(
            counted_and_lost((b"base\n", b"base\nx\n"), &[b"base\nx\nx\n"], b"base\nx\n"),
            (1, 1)
        );
    }

    #[test]
    fn a_block_with_one_line_changed_still_appears_and_a_cut_down_one_does_not() {
        // Given: a member's three-line block.
        let block: [&[u8]; 3] = [b"## [1.1.0]", b"- alpha", b"- more"];
        // When/Then: renumbered, it appears; cut down to its heading, or with
        // two lines rewritten, it does not.
        assert!(block_appears(
            &block,
            b"top\n## [1.2.0]\n- alpha\n- more\nend\n"
        ));
        assert!(!block_appears(&block, b"top\n## [1.1.0]\nend\n"));
        assert!(!block_appears(
            &block,
            b"## [1.2.0]\n- alpha, reworded\n- more\n"
        ));
        // And: a block of fewer than three lines appears only exactly.
        assert!(block_appears(
            &[b"## [1.1.0]", b"- alpha"],
            b"x\n## [1.1.0]\n- alpha\n"
        ));
        assert!(!block_appears(
            &[b"## [1.1.0]", b"- alpha"],
            b"x\n## [1.2.0]\n- alpha\n"
        ));
        assert!(block_appears(&[b"- alpha"], b"x\n- alpha\n"));
        assert!(!block_appears(&[b"- alpha"], b"x\n- beta\n"));
    }

    #[test]
    fn a_member_is_dropped_only_when_the_baseline_held_a_block_the_resolution_lacks() {
        let (before, after): (&[u8], &[u8]) = (b"base\n", b"base\n## [1.1.0]\n- alpha\n- more\n");
        // Given/When/Then: a baseline holding the block, and a resolution
        // holding none of it: dropped.
        assert!(blocks_dropped(
            (before, after),
            (&[after], b"base\n"),
            false
        ));
        // And: the resolution renumbered it: not dropped.
        assert!(!blocks_dropped(
            (before, after),
            (&[after], b"base\n## [1.2.0]\n- alpha\n- more\n"),
            false
        ));
        // And: a baseline that already lacked it charges nothing again.
        assert!(!blocks_dropped(
            (before, after),
            (&[b"base\n"], b"base\n"),
            false
        ));
    }

    #[test]
    fn a_release_logs_sections_are_blocks_another_members_section_can_split() {
        // Given: a member whose one insert holds two sections, and a
        // resolution that puts another member's section between them.
        let before: &[u8] = b"# Log\n## [1.0.0]\n- base\n";
        let after: &[u8] = b"# Log\n## [1.2.0]\n- two\n## [1.1.0]\n- one\n## [1.0.0]\n- base\n";
        let resolution: &[u8] =
            b"# Log\n## [1.2.0]\n- two\n## [1.1.5]\n- other\n## [1.1.0]\n- one\n## [1.0.0]\n- base\n";
        // When/Then: read as a release log, each section is a block, so
        // neither is dropped; read as code, the one insert no longer appears.
        assert!(!blocks_dropped(
            (before, after),
            (&[after], resolution),
            true
        ));
        assert!(blocks_dropped(
            (before, after),
            (&[after], resolution),
            false
        ));
    }

    #[test]
    fn a_loss_is_a_finding_by_the_file_it_is_from_and_only_against_a_recorded_write() {
        // Given: one of a member's two counted lines lost, from a plain file,
        // a release log and a conflicted file, with or without its blocks.
        let lost = |file: &str, (conflicted, lost, dropped): (bool, usize, bool)| LostLines {
            member: "feat/alpha".to_owned(),
            file: file.to_owned(),
            counted: 2,
            lost,
            conflicted,
            dropped,
        };
        // When/Then: any lost line is a finding only in the plain file the
        // baseline left without a conflict; in a release log or a conflicted
        // file the finding is a member whose blocks are all gone.
        assert!(lost("src/lib.rs", (false, 1, false)).is_finding(true));
        assert!(!lost("src/lib.rs", (false, 0, false)).is_finding(true));
        assert!(!lost("CHANGELOG.md", (false, 1, false)).is_finding(true));
        assert!(lost("docs/RELEASE_NOTES.md", (false, 2, true)).is_finding(true));
        assert!(!lost("src/lib.rs", (true, 1, false)).is_finding(true));
        assert!(lost("src/lib.rs", (true, 2, true)).is_finding(true));
        // And: measured against an automerge, nothing is a finding.
        assert!(!lost("src/lib.rs", (false, 2, true)).is_finding(false));
    }
}
