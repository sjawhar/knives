//! `knives release rebase`: move the release onto an upstream commit, with
//! each member whose commits the target's history does not hold.
//!
//! One ordered gate sequence — frozen pins, a published release in hand, stale
//! bases, the target's provenance, the landed members a bare rebase sheds —
//! around one move of the release's branch, made in process as `jj rebase -b
//! <release> -d <target>` makes it ([`knives::jj::Stage::rebase_branch_onto`]),
//! with the restore of every other pushed or published release name, the
//! cleanup of the copies it makes of earlier releases, and the report of
//! what moved. The rebase and its drop of landed members run as two passes
//! of one body under the fork's lock
//! ([`super::release_recording::record_in_two_passes`]): the first stages
//! every write and makes their local roots, the push of those roots runs with
//! no lock held, and the second reads the repository and the ledger again,
//! runs every gate again, and lands the writes only where each gate gives the
//! answer it gave and nothing the writes move has moved. A refused push, or a
//! fork that changed during it, leaves no new visible commit, moves no
//! bookmark and appends no event. The cut lives in `release_cut`; the
//! membership verbs in `release_edit`.

use std::borrow::Cow;

use knives::bind::Fork;
use knives::cli::Exit;
use knives::commands::claim::Bound;
use knives::commands::release;
use knives::forge::PullRequest;
use knives::forge::github::CliForge;
use knives::ids::{ReleaseScheme, RepoName};
use knives::jj::{Stage, Writing};
use knives::ledger::{EventDraft, inline_human_text};
use knives::ledger_retention::Namespace;
use knives::release_model::{
    BranchSuccessions, EarlierWrites, ReleaseReading, carried_from_tips, carrier_label,
    read_release_in_hand, trunk_positions,
};
use knives::{say as println, say_err as eprintln};

use super::release_edit::{
    EditRecord, edit_event, ledger_and_release_writes, refuse_edit_in_hand,
    release_is_locally_movable, report_hidden, report_replaced,
};
use super::release_recording::{
    Confirmed, Pass, Prepared, Recording, Verdict, record_in_two_passes,
};
use super::scribe_for;

/// Rebase the composition onto an upstream commit, moving the release's
/// branch as `jj rebase -b <release> -d <target>` moves it
/// ([`knives::jj::Stage::rebase_branch_onto`]).
///
/// Each member branch's commits that the target's history does not hold
/// move onto the target, and the release merge moves with them, member
/// bookmarks following their rewritten commits — recorded conflict
/// resolutions replay as ordinary rebase semantics. A member that the
/// target's history holds does not move. The upstream base is never a
/// release parent; this is how the release's members change theirs. A cut
/// deliberately does not do this: which upstream commit to move onto, and
/// whether to move at all, is a judgment. A published release in hand is
/// refused ([`release::published_release`]). Every other release name that
/// is pushed or published is put back on its commit, and one never pushed
/// follows its rewrite; tags stay where they were, and the copies the move
/// makes of pushed, published or tagged releases are abandoned unless
/// something rests on them. After a bare rebase, the members whose pull
/// requests landed and that carry nothing more are dropped, unless
/// `--no-drop` keeps them. A flat release has no base parent, so the target
/// reaches it only through a parent on the target: a member, or a carrier
/// (an earlier write of the release), which the drop leaves out. Where no
/// other member is on the target, the drop keeps the landed members that
/// are; where none is, it refuses and writes nothing
/// ([`drop_landed_members_in`]).
///
/// The forge and the ledger are asked before the fork's lock. Every write
/// is staged under the lock, pushed without it, and lands only in a second
/// locked pass that finds every gate giving the answer it gave and nothing
/// the writes move moved ([`rebase_pass`]).
#[allow(
    clippy::too_many_arguments,
    reason = "the fork, the target, the drop flag, the extra consumers, the forge cache and the cwd binding are independent command inputs"
)]
pub(crate) fn run_rebase(
    fork: &Fork<'_>,
    reference: Option<&str>,
    no_drop: bool,
    extra_consumers: &[&std::path::Path],
    cache_root: Option<&std::path::Path>,
    bound: Bound<'_>,
) -> anyhow::Result<Exit> {
    let entry = fork.entry;
    let mut locals = extra_consumers
        .iter()
        .map(|path| path.to_path_buf())
        .collect::<Vec<_>>();
    locals.sort();
    locals.dedup();
    let forge = CliForge;
    let heads = knives::consumer_pins::ConsumerHeadMemo::default();
    let consumers = release::ConsumerInputs {
        slugs: &entry.consumers,
        locals: &locals,
        forge: &forge,
        cache_root,
        heads: &heads,
    };
    let fetched = release::fetch(fork, bound.registry, &consumers);
    // A bare rebase asks the forge which pull requests merged: network too,
    // so it is asked here, and what it says is said where the target is
    // placed ([`merged_rebase_target`]).
    let asked = reference.map_or_else(
        || Asked::Merged(merged_landings(fork, cache_root)),
        Asked::Reference,
    );
    // Every network call is behind this rebase, so each pass takes the
    // fork's lock and reads the plan, the repository and the ledger it
    // decides from under it ([`release::Fetched::plan`]); the push of what
    // the first pass stages runs between the passes, with no lock held.
    record_in_two_passes(fork, "rebase", |recording| {
        rebase_pass(
            fork,
            (&fetched, &consumers),
            (&asked, no_drop),
            bound,
            recording,
        )
    })
}

/// One pass of the rebase under the fork's lock ([`record_in_two_passes`]):
/// every gate, read from the plan, the repository and the ledger as they are
/// now; then, in the first pass, every write staged with its report held
/// ([`stage_rebase`]), and in the second, the gates' answers compared with
/// the first pass's, the writes landed where nothing they move has moved,
/// and their events appended and their report printed ([`finish_rebase`]).
/// The writes are never built a second time: a rebuild makes new commit
/// ids, and every gate reads the rebase's inputs, never its writes, so the
/// inputs compared and the landing's compare-and-swap stand for them. The
/// release names the move keeps or takes along are read in both passes from
/// the repository before the write that sheds stale bases ([`rebase_names`]).
/// The second pass snapshots the checkout's working copy afresh before it
/// lands, so an edit made there during the push is one the compare-and-swap
/// reads ([`knives::jj::snapshot_checkout`]). A release that already holds
/// the target takes the drop of landed members alone through the same two
/// passes ([`existing_rebase_exit`]).
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "rebasing is one ordered stateful gate sequence; its inputs remain explicit and its stages must not be separated"
)]
fn rebase_pass(
    fork: &Fork<'_>,
    (fetched, consumers): (&release::Fetched, &release::ConsumerInputs<'_>),
    (asked, no_drop): (&Asked<'_>, bool),
    bound: Bound<'_>,
    recording: &mut Recording<'_, RebaseWrites>,
) -> anyhow::Result<Exit> {
    let repo = &fork.name;
    let entry = fork.entry;
    let path = &fork.checkout.path;
    let opened = knives::jj::Repo::open(path)?;
    // The ledger the plan read, a fixed branch's writes in the order of
    // their history, so the record of a release that a newer write descends
    // from is never the newest write ([`release::Fetched::plan`]).
    let (plan, ledger) = fetched.plan(fork, consumers)?;
    if !plan.problems.is_empty() {
        println!("{}", release::render(&plan));
        return Ok(Exit::Incomplete);
    }
    let Some(release_name) = plan.release.clone() else {
        println!("{repo}: no release to move");
        return Ok(Exit::Ok);
    };
    if !release_is_locally_movable(&opened, repo, &release_name) {
        return Ok(Exit::Incomplete);
    }
    if let Some(exit) = stale_rule_exit(fork)? {
        return Ok(exit);
    }
    let Some(destination) = rebase_target(fork, &opened, asked)? else {
        return Ok(Exit::Incomplete);
    };
    let onto = destination.onto.clone();
    let reference = destination.reference.clone();
    let release_commit = opened.resolve_commit(&release_name)?;
    // Both gates come before the already-contains path: it can still drop
    // landed members, which moves the release name.
    let scheme = entry.release_scheme();
    if let Some(exit) = frozen_rebase_exit(
        repo,
        &release_name,
        &scheme,
        release::repair_effect(
            &plan.pins,
            knives::ids::BookmarkRef::parse(&release_name).branch(),
            plan.published.as_ref(),
        ),
    ) {
        return Ok(exit);
    }
    // An earlier write of the release a fast-forward push gave it is no
    // member: nothing classifies it, and the write before the rebase leaves
    // it out, so the rebase moves the members and the release only.
    let writes = EarlierWrites::read(&opened, &release_name, &ledger, plan.published.as_ref())?;
    // A release that carries a change knives did not write or adopt would
    // carry it onto the new base unmeasured, as every write would.
    let in_hand = release::InHand {
        repo: &opened,
        ledger: &ledger,
        name: &release_name,
        commit: &release_commit,
        writes: &writes,
        published: plan.published.as_ref(),
    };
    let unchecked =
        match refuse_edit_in_hand((repo, "rebase"), entry, &in_hand, ("rebasing", "rebase"))? {
            Ok(unchecked) => unchecked,
            Err(exit) => return Ok(exit),
        };
    if let Some(exit) = existing_rebase_exit(
        ExistingRebaseInput {
            opened: &opened,
            ledger: &ledger,
            writes: &writes,
            fork,
            release_name: &release_name,
            release_commit: &release_commit,
            destination: &destination,
            no_drop,
            bound,
            unchecked: &unchecked,
        },
        recording,
    )? {
        return Ok(exit);
    }
    // A recorded release of plain commits moves the members its record
    // keeps, its carrier's recorded members, and never a plain commit; a
    // release that keeps members through its carrier moves them with its
    // member parents, each by the rule of the members of the release in
    // hand. The write before the move composes them afresh, keeping the
    // release's own change ([`read_release_in_hand`], [`shed_stale_bases`]).
    let reading = read_release_in_hand(
        &opened,
        (&ledger, &release_name),
        (&writes, &release_commit),
        members_base(&opened, entry, &release_commit)?.as_ref(),
    )?;
    let context = RebaseContext {
        repo,
        entry,
        opened: &opened,
        reading: &reading,
    };
    let Some((members, shed)) = classify_rebase_parents(&context, &release_name, &onto)? else {
        return Ok(Exit::Incomplete);
    };
    // The release is a name read from the repository.
    let shown_release = inline_human_text(&release_name);
    if all_landed(&opened, &members, &onto)? {
        println!(
            "{repo}: every member of {shown_release} has landed in {reference}; rebasing \
             would make the trunk the only parent, so nothing moved \u{2014} reap the release \
             or include new work"
        );
        return Ok(Exit::Incomplete);
    }
    if members.is_empty() {
        println!("{repo}: {shown_release} has no member parents to move; nothing to rebase");
        return Ok(Exit::Incomplete);
    }
    // The move runs under the fork's rebase rule only where the checkout's
    // rule is the one `knives start` wrote. A rule a person stated, in the
    // repository or their user config, is theirs: the move runs under it as
    // it stands, and refuses where it pins what would move.
    let rebase_rule = knives::jj::repo_immutable_heads(path)?
        .is_some_and(|stated| stated.written_by_knives)
        .then(|| entry.rebase_immutable_heads());
    if rebase_rule.is_none() {
        println!(
            "{repo}: this checkout's jj config does not state the rule `knives start` writes; \
             the rebase runs under the immutable_heads() it states"
        );
    }
    // Every refusal is behind. What the writes are made from, as both passes
    // read it: the release in hand by its content, so a rewrite of its
    // metadata alone is left to the landing's compare-and-swap, which names
    // the release's bookmark.
    let names = rebase_names(&opened, &ledger, entry, (&release_name, &members))?;
    let release_facts = opened.write_facts(&release_commit)?;
    let verdict = Verdict::default()
        .fact(
            "the release in hand",
            &(
                &release_name,
                release_facts.change,
                release_facts.parents,
                release_facts.tree,
                release_facts.description,
            ),
        )
        .fact("its publish remote's commit", &plan.published)
        .fact("the target", &(&onto, &reference))
        .fact("the members the move takes", &members)
        .fact("the stale bases it sheds", &shed)
        .fact("how the release in hand reads", &reading)
        .fact("its unchecked mark", &unchecked)
        .fact("the rule the move runs under", &rebase_rule)
        .fact("the release names it keeps or takes along", &names)
        .fact(
            "the landed members' tips",
            &landed_tips(&opened, &destination),
        );
    match recording.pass() {
        Pass::Build => {
            // Each write's report prints once its writes land; a step that
            // fails leaves nothing visible, so its lines go with it.
            let hold = knives::output::hold();
            let staged = stage_rebase(
                &RebaseInputs {
                    fork,
                    opened: &opened,
                    ledger: &ledger,
                    published: plan.published.as_ref(),
                    release_name: &release_name,
                    release_commit: &release_commit,
                    writes: &writes,
                    members: &members,
                    shed,
                    reading: &reading,
                    destination: &destination,
                    names: &names,
                    rule: rebase_rule.as_deref(),
                    no_drop,
                    unchecked: &unchecked,
                },
                verdict,
            );
            match staged {
                Ok(mut prepared) => {
                    prepared.report = hold.take();
                    recording.prepare(prepared);
                    Ok(Exit::Ok)
                }
                Err(error) => {
                    hold.discard();
                    Err(error.context(format!(
                        "{repo}: the rebase of {shown_release} onto {} wrote nothing: no \
                         bookmark moved and no event was appended",
                        onto.short()
                    )))
                }
            }
        }
        Pass::Confirm(prepared) => {
            // The first pass found that the release already contained the
            // target and staged the drop of landed members alone; this one
            // finds that it does not, as where another writer put back an
            // earlier write of it during the push. The first pass's answers
            // are the drop's, so comparing them with the move's would name
            // every answer as changed, even one that stayed the same: the
            // refusal names the path instead, as [`existing_rebase_exit`]
            // does the other way.
            if prepared.carried.rebase.is_none() {
                let change = format!(
                    "the first pass dropped landed members from {shown_release}, which already \
                     contained {reference}, and now {shown_release} does not contain it"
                );
                return Ok(recording.changed_path(change));
            }
            // The snapshot the first pass took, taken again: an edit made in
            // the working copy during the push is then one the landing's
            // compare-and-swap reads.
            knives::jj::snapshot_checkout(path)?;
            let operation = format!("knives: {release_name}: rebased onto {reference}");
            let Some(confirmed) = recording.confirm(&verdict, &operation)? else {
                return Ok(Exit::Incomplete);
            };
            finish_rebase(fork, &release_name, confirmed, bound)
        }
    }
}

/// What the rebase's writes are made from: every gate's reading, under the
/// fork's lock, in the first pass ([`stage_rebase`]).
#[derive(Clone, Copy)]
struct RebaseInputs<'a> {
    fork: &'a Fork<'a>,
    /// The repository as the gates read it, before any write.
    opened: &'a knives::jj::Repo,
    /// The ledger the plan read.
    ledger: &'a [knives::ledger::Entry],
    /// The publish remote's commit of the release.
    published: Option<&'a knives::ids::CommitId>,
    release_name: &'a str,
    release_commit: &'a knives::ids::CommitId,
    /// Every earlier write of the release, read from `opened`.
    writes: &'a EarlierWrites,
    /// The members the move takes ([`classify_rebase_parents`]).
    members: &'a [knives::ids::CommitId],
    /// How many stale base parents the write before the move sheds.
    shed: usize,
    reading: &'a ReleaseReading,
    destination: &'a RebaseDestination,
    names: &'a RebaseNames,
    /// The `immutable_heads()` the move runs under in place of the
    /// checkout's, where it runs under the fork's.
    rule: Option<&'a str>,
    no_drop: bool,
    /// The mark each event ends with ([`release::unchecked_suffix`]).
    unchecked: &'a str,
}

/// Stage every write of the rebase as one chain, each reported as it is
/// made, under the caller's hold, which keeps the lines until the landing
/// ([`finish_rebase`]): the snapshot jj's own rebase takes first
/// ([`knives::jj::snapshot_checkout`]), the write that sheds stale bases
/// ([`shed_stale_bases`]), the move of the release's branch onto the target
/// ([`Stage::rebase_branch_onto`]), the restore of every pushed or published
/// release name it moved, the re-describe of the moved release, which is the
/// write the rebase records ([`report_rebased_release`]), the cleanup of the
/// copies the move made of earlier releases, and the drop of landed members
/// after it ([`landed_drop_after_rebase`]). Every read after the first write
/// reads the stage ([`Stage::opened`]), since the head holds none of it.
///
/// What it prepares pushes the re-described release, then the drop's write
/// where there is one, as edits: the order their events are appended in.
/// Nothing it stages lands where a step fails, so the caller then discards
/// the held lines, which describe writes that never land.
#[allow(
    clippy::too_many_lines,
    reason = "the rebase's writes are one ordered chain on one stage; each reads the one before it"
)]
fn stage_rebase(
    input: &RebaseInputs<'_>,
    verdict: Verdict,
) -> anyhow::Result<Prepared<RebaseWrites>> {
    let RebaseInputs {
        fork,
        opened,
        ledger,
        published,
        release_name,
        release_commit,
        writes,
        members,
        shed,
        reading,
        destination,
        names,
        rule,
        no_drop,
        unchecked,
    } = *input;
    let repo = &fork.name;
    let path = &fork.checkout.path;
    knives::jj::snapshot_checkout(path)?;
    let mut stage = Stage::new(path);
    // The target the move reads: the landing reads Git's refs once more and
    // refuses where it moved since ([`knives::jj::Stage::watch`]), as a
    // fast-forward of the upstream trunk during the push would otherwise
    // leave the release on the commit the first pass read.
    stage.watch(
        opened,
        knives::ids::BookmarkRef::parse(&destination.reference)
            .branch()
            .as_str(),
    );
    let shed_write = shed_stale_bases(
        (fork, opened, &mut stage),
        (release_name, release_commit),
        (members, shed),
        (reading, writes.commits()),
    )?;
    // The release the move takes: the write, when there was one.
    let (before_rebase, shed_unions) = shed_write.map_or_else(
        || (release_commit.clone(), Vec::new()),
        |written| (written.commit, written.unions),
    );
    // Everything below reads the release the write left, not the old one:
    // through the stage.
    let staged = stage.opened()?;
    let after_shed = staged.resolve_commit(release_name)?;
    // Every earlier write of the name still visible, other than the release
    // in hand and the write just made, is one more commit the move may
    // copy: a carrier a conflicted write left visible, which nothing hid.
    // Its copy is cleaned up as a tagged release's is.
    let releases_own = [
        staged.change_id_of(release_commit.as_str())?,
        staged.change_id_of(after_shed.as_str())?,
    ];
    let mut earlier_originals = Vec::new();
    for earlier in EarlierWrites::read(&staged, release_name, ledger, published)?.commits() {
        if staged.is_visible(earlier)?
            && !releases_own.contains(&staged.change_id_of(earlier.as_str())?)
        {
            earlier_originals.push(earlier.clone());
        }
    }
    let onto = &destination.onto;
    let tagged = staged.tagged_commits_a_rebase_copies(&after_shed, onto)?;
    stage.rebase_branch_onto(
        (&after_shed, onto),
        (
            rule,
            &format!(
                "knives: {release_name}: move onto {}",
                destination.reference
            ),
        ),
    )?;
    let restored = knives::jj::restore_local_bookmarks(
        Writing::Staged(&mut stage),
        &names.kept,
        &format!("knives: {release_name}: keep every pushed release where it was"),
    )?;
    // Release names read from the repository.
    for (name, commit) in &restored {
        println!(
            "{repo}: {} stays at {}: it is pushed or published, and a rebase moves only the \
             release in hand and its members",
            inline_human_text(name),
            commit.short()
        );
    }
    for name in &names.followers {
        println!(
            "{repo}: {} follows the rebase: it was never pushed or published",
            inline_human_text(name)
        );
    }
    let (rebased_commit, rebased, rebase_event, conflicted) = report_rebased_release(
        (fork, &mut stage),
        RebasedRelease {
            name: release_name,
            reference: &destination.reference,
            onto,
            members,
            shed,
            before: &before_rebase,
            shed_unions,
            inherited_predecessor: reading.inherited_predecessor.as_ref(),
        },
        unchecked,
    )?;
    // After the re-describe, so the cleanup reads the release the rebase
    // records, and each copy of an earlier write it made is one of these.
    let mut originals = tagged;
    for commit in restored
        .iter()
        .map(|(_, commit)| commit)
        .chain(&earlier_originals)
    {
        if !originals.contains(commit) {
            originals.push(commit.clone());
        }
    }
    // The release and its earlier writes as the re-describe left them, read
    // through the opening its conflict report read: nothing wrote since.
    let earlier = EarlierWrites::read(
        rebased
            .opened()
            .map_err(|error| anyhow::anyhow!("{error}"))?,
        release_name,
        ledger,
        published,
    )?;
    let cleaned = knives::jj::abandon_tagged_copies(
        Writing::Staged(&mut stage),
        &originals,
        (
            onto,
            knives::jj::RebasedName {
                name: release_name,
                publish_remote: fork.entry.publish_remote(),
                commit: &rebased_commit,
                earlier: earlier.commits(),
            },
        ),
        &format!("knives: {release_name}: abandon rebased copies of earlier releases"),
    )?;
    report_tagged_copies(
        repo,
        &cleaned.copies,
        (&restored, &earlier_originals),
        release_name,
    );
    report_hidden(repo, release_name, &cleaned.hidden);
    // What it drops next is dropped from the rebase's own write, so its
    // event carries the same mark as the rebase's. The members the move left
    // conflicted go with it: when the drop writes, its report ends the
    // command and names them.
    let drop = if no_drop {
        LandedDrop::Nothing
    } else {
        landed_drop_after_rebase((fork, &mut stage), (release_name, destination), unchecked)?
    };
    let mut pushed = vec![(Namespace::Edits, rebased_commit.clone())];
    if let LandedDrop::Written(dropped) = &drop {
        pushed.push((Namespace::Edits, dropped.written.commit.clone()));
    }
    Ok(Prepared {
        writes: pushed,
        staged: stage.finish(),
        verdict,
        report: Vec::new(),
        carried: RebaseWrites {
            rebase: Some(RecordedRebase {
                commit: rebased_commit,
                event: rebase_event,
            }),
            conflicted,
            drop,
        },
    })
}

/// What the first pass staged, carried to the second: the write the rebase
/// records and its event, the members its move left conflicted, and the
/// drop of landed members after it.
struct RebaseWrites {
    /// `None` for a drop of landed members alone ([`drop_landed_members_in`]).
    rebase: Option<RecordedRebase>,
    /// The members the move left conflicted ([`conflicted_moved_members`]),
    /// which the last write's report names.
    conflicted: Vec<release::ConflictedMember>,
    drop: LandedDrop,
}

/// The re-described release, the write a rebase records, and its edit event,
/// appended once every write of the command is pushed and landed.
struct RecordedRebase {
    commit: knives::ids::CommitId,
    event: EventDraft,
}

/// The second pass's end, once its landing confirmed what the first pass
/// staged: the report the first pass held, the rebase's event, then the
/// drop's event and report ([`finish_landed_drop`]), each event appended
/// only now that the write it records is pushed and landed, and the
/// repeated `### ` headings of the last write once, after it all
/// ([`release::with_last_write_headings`]). A working copy of this checkout
/// that the landing moved is then checked out at its new commit
/// ([`knives::jj::update_stale_checkout`]), as jj's own rebase checked it out.
fn finish_rebase(
    fork: &Fork<'_>,
    release_name: &str,
    confirmed: Confirmed<RebaseWrites>,
    bound: Bound<'_>,
) -> anyhow::Result<Exit> {
    let path = &fork.checkout.path;
    let Confirmed {
        carried,
        report,
        landed,
    } = confirmed;
    let RebaseWrites {
        rebase,
        conflicted,
        drop,
    } = carried;
    let last_write = match &drop {
        LandedDrop::Written(dropped) => Some(dropped.written.commit.clone()),
        LandedDrop::Nothing | LandedDrop::Refused => {
            rebase.as_ref().map(|rebase| rebase.commit.clone())
        }
    };
    let recorded = release::with_last_write_headings(|last| {
        knives::output::emit(report);
        *last = last_write.map(|commit| release::ReportedWrite::read(path, commit));
        if let Some(rebase) = &rebase {
            scribe_for(fork, bound)?.record(&rebase.event.draft())?;
        }
        finish_landed_drop(
            fork,
            (release_name, drop),
            (bound, &conflicted),
            last.as_ref(),
        )
    });
    if !landed.own_working_copy_moved {
        return recorded;
    }
    match knives::jj::update_stale_checkout(path) {
        Ok(()) => recorded,
        Err(error) => {
            let stale = anyhow::Error::from(error).context(format!(
                "{}: the rebase landed and moved this checkout's working copy, which was not \
                 checked out at its new commit; `jj workspace update-stale` checks it out",
                fork.name
            ));
            Err(match recorded {
                Ok(_) => stale,
                Err(recording) => recording.context(format!("{stale:#}")),
            })
        }
    }
}

/// The release names other than the release in hand that the move rewrites
/// ([`rebase_names`]).
#[derive(Debug, Default)]
struct RebaseNames {
    /// Each pushed or published release name, with the commit it stays at.
    kept: Vec<(String, knives::ids::CommitId)>,
    /// Each release name never pushed or published that rests on a member,
    /// which follows its rewrite.
    followers: Vec<String>,
}

/// [`RebaseNames`] as `opened` holds them, other than `release_name`, for a
/// move of `members`.
///
/// A pushed or published release name stays where it is: the move rewrites
/// each descendant of a moved member, earlier release merges among them,
/// and a push of the moved name would move what consumers were given. A
/// name never pushed follows its rewrite: nothing outside this repository
/// names it, and putting it back would make the old member commits visible
/// beside their rebased copies, divergent.
///
/// Both passes read them from `opened`, the repository before the write that
/// sheds stale bases ([`shed_stale_bases`]), so the second pass, which
/// stages nothing, compares what the first read: that write moves only the
/// release's own name, which this leaves out, and hides only the release's
/// carriers, which no other release name keeps, so it changes no answer here.
fn rebase_names(
    opened: &knives::jj::Repo,
    ledger: &[knives::ledger::Entry],
    entry: &knives::config::RepoEntry,
    (release_name, members): (&str, &[knives::ids::CommitId]),
) -> anyhow::Result<RebaseNames> {
    let scheme = entry.release_scheme();
    let tips = opened.bookmark_tips()?;
    let publish_remote = knives::ids::RemoteName::new(entry.publish_remote());
    let mut names = RebaseNames::default();
    for (reference, commit) in &tips {
        let knives::ids::BookmarkRef::Local(branch) = reference else {
            continue;
        };
        if branch.as_str() == release_name || !scheme.owns(branch.as_str()) {
            continue;
        }
        let pushed = tips.get(&knives::ids::BookmarkRef::Remote {
            branch: branch.clone(),
            remote: publish_remote.clone(),
        }) == Some(commit);
        let published = release::published_release(
            opened,
            ledger,
            release::ReleaseAt {
                scheme: &scheme,
                name: branch.as_str(),
                commits: &[Some(commit)],
            },
        )?
        .is_some();
        if pushed || published {
            names.kept.push((branch.to_string(), commit.clone()));
        } else if members.iter().try_fold(false, |found, member| {
            Ok::<bool, knives::jj::JjError>(found || opened.is_ancestor(member, commit)?)
        })? {
            names.followers.push(branch.to_string());
        }
    }
    Ok(names)
}

/// Each landed pull request's head branch and the tip it names in `opened`:
/// what the drop of landed members after the move reads
/// ([`landed_drop_after_rebase`]).
fn landed_tips(
    opened: &knives::jj::Repo,
    destination: &RebaseDestination,
) -> Vec<(String, Option<knives::ids::CommitId>)> {
    destination
        .landed
        .iter()
        .map(|pull| {
            (
                pull.head_ref_name.clone(),
                opened.local_bookmark_tip(&pull.head_ref_name),
            )
        })
        .collect()
}

fn frozen_rebase_exit(
    repo: &RepoName,
    release_name: &str,
    scheme: &ReleaseScheme,
    effect: release::RepairEffect,
) -> Option<Exit> {
    if effect != release::RepairEffect::NewDatedName {
        return None;
    }
    let shown_release = inline_human_text(release_name);
    match scheme {
        ReleaseScheme::Dated | ReleaseScheme::Series(_) => println!(
            "{repo}: every pin of {shown_release} is frozen, so moving it would reach \
             nobody; cut a new dated release instead"
        ),
        ReleaseScheme::Fixed(_) => println!(
            "{repo}: every pin of {shown_release} is frozen, so moving the fixed branch \
             would reach nobody; update the frozen consumer pins, or change the release \
             scheme before advancing it (fixed branches cannot reach revision pins)"
        ),
    }
    Some(Exit::Incomplete)
}

/// Refuse while the checkout's jj config states a rule an earlier `knives start`
/// wrote that is no longer this fork's: the tag-pinning rule knives wrote before
/// its own release tags were exempt froze every member beneath a tagged release,
/// and the move would refuse with a bare "is immutable". Refreshing is
/// `start`'s job; a rule a human stated is theirs, and `status` reports it.
fn stale_rule_exit(fork: &Fork<'_>) -> anyhow::Result<Option<Exit>> {
    let rule = fork.entry.immutable_heads();
    let Some(stated) = knives::jj::repo_immutable_heads(&fork.checkout.path)? else {
        return Ok(None);
    };
    if !stated.written_by_knives || stated.rule == rule {
        return Ok(None);
    }
    // The rule is read back from this checkout's jj config, which an earlier
    // `knives start` wrote but a person may have edited since, so it reaches
    // the terminal escaped; `rule` is the entry's `repos.toml` value.
    println!(
        "{}: this checkout's jj config states immutable_heads() = `{}`, written by an \
         earlier `knives start`; this fork runs under `{rule}`. Any `knives start <branch>` \
         in this fork refreshes it; rebase again after that. Nothing moved",
        fork.name,
        knives::ledger::inline_human_text(&stated.rule)
    );
    Ok(Some(Exit::Incomplete))
}

/// Rewrite the release to its members only, shedding stale bases and
/// leaving out its carriers, the earlier writes of it a fast-forward push gave
/// it, and the plain commits of a recorded release of plain commits, in one
/// write; what the write made, or `None` when there was nothing to leave
/// out.
///
/// A carrier left in would make the move copy it: the move, as `jj rebase
/// -b`, rewrites every descendant of the members it moves, and a carrier is
/// a merge of them. Written out first, the release's resolutions over it
/// become its own change and move with it, and the carrier is hidden in the
/// same write when nothing holds it. A release whose record keeps members
/// through its carrier is written so too, with those members among its
/// parents: they move with its member parents, and the write is measured
/// against every member, so what the release resolved over them becomes its
/// own change and moves with it. A recorded release of plain commits is
/// written so too:
/// its members are those its record keeps, none of them a parent of it, and
/// the write composes them afresh with no plain commit among its parents,
/// measured against them, so the plain commits' change becomes its own and
/// moves with it ([`ReleaseReading::measured`]). Its message is a cut's of
/// the member parents, each named from `opened`, the repository before the
/// write, with what the write left out as its own paragraph
/// ([`release::composition_message`]), so the write's parent block is true
/// of its parents ([`release::read_parent_block`]). The write is staged on
/// the rebase's chain (`stage`), and lands with the move or not at all. It
/// prints no conflict report: the re-describe after the move reports its
/// unions.
fn shed_stale_bases(
    (fork, opened, stage): (&Fork<'_>, &knives::jj::Repo, &mut Stage),
    (release_name, release_commit): (&str, &knives::ids::CommitId),
    (members, shed): (&[knives::ids::CommitId], usize),
    (reading, earlier): (&ReleaseReading, &[knives::ids::CommitId]),
) -> anyhow::Result<Option<knives::jj::ReleaseWritten>> {
    let mut done = Vec::new();
    if shed > 0 {
        done.push(format!("shed {shed} stale base parent(s)"));
    }
    if !reading.carriers.is_empty() {
        done.push(format!(
            "leave out {} earlier write(s) of the release",
            reading.carriers.len()
        ));
    }
    if reading.kept.is_some() {
        done.push("leave out its plain commits, keeping their change".to_owned());
    } else if !reading.unmerged().is_empty() {
        done.push(format!(
            "merge the {} member(s) it keeps through its carrier",
            reading.unmerged().len()
        ));
    }
    if done.is_empty() {
        return Ok(None);
    }
    let delta = done.join("; ");
    let provenance =
        release::parent_sources(opened, fork.entry, &fork.entry.release_scheme(), members)?;
    let message = release::composition_message(release_name, &provenance, &delta);
    let written = knives::jj::write_release(
        Writing::Staged(stage),
        &knives::jj::ReleaseWrite {
            source: Some(release_commit),
            parents: members,
            measured: reading.measured(),
            message: Some(&message),
            bookmark: Some(release_name),
            publish_remote: Some(fork.entry.publish_remote()),
            earlier,
            operation: &format!("knives: {release_name}: {delta}"),
        },
    )?;
    report_replaced(&fork.name, release_name, &written);
    Ok(Some(written))
}

/// One repo mid-rebase: what parent classification needs to read and say.
struct RebaseContext<'a> {
    repo: &'a RepoName,
    entry: &'a knives::config::RepoEntry,
    opened: &'a knives::jj::Repo,
    /// How the release in hand reads ([`read_release_in_hand`]): its
    /// carriers, which no classification reads, and its members, the member
    /// parents and, for a recorded release of plain commits or a release
    /// that keeps members through its carrier, the kept ones, which are
    /// classified.
    reading: &'a ReleaseReading,
}

/// The release's moving members and the count of shed legacy base parents, or
/// `None` after printing the stale-parent refusal.
///
/// A stale parent is the old tip of a branch that has moved on: rebasing
/// carries pre-rewrite code onto the new base. A held parent — any bookmark
/// still on it whose branch is neither a release name nor the trunk — is a
/// member and moves. An unheld parent already reachable from the target is a
/// legacy trunk parent: the base is never a parent, so it is shed. A carrier
/// is neither: the write before the rebase leaves it out. The parents
/// classified are the release's members as [`read_release_in_hand`] reads
/// them: its member parents, then, for a release that keeps members
/// through its carrier, the kept ones; a recorded release of plain commits
/// merges none of its members, so every member is classified as its
/// parents would be, and no plain commit is.
fn classify_rebase_parents(
    context: &RebaseContext<'_>,
    release_name: &str,
    onto: &knives::ids::CommitId,
) -> anyhow::Result<Option<(Vec<knives::ids::CommitId>, usize)>> {
    let (repo, entry, opened) = (context.repo, context.entry, context.opened);
    let scheme = entry.release_scheme();
    let parents =
        knives::detect::release_parents(&opened.bookmark_tips()?, &context.reading.members);
    let mut members: Vec<knives::ids::CommitId> = Vec::new();
    let mut shed = 0usize;
    for parent in &parents {
        let held = parent.bookmarks.iter().any(|reference| {
            !knives::ids::is_release_name(reference.branch(), &scheme)
                && reference.branch().as_str() != entry.trunk()
        });
        if held {
            members.push(parent.commit.clone());
            continue;
        }
        if opened.is_ancestor(&parent.commit, onto)? {
            shed += 1;
            continue;
        }
        let no_bookmark = if parent.bookmarks.is_empty() {
            "; no bookmark points at it"
        } else {
            ""
        };
        // The branch this parent belonged to, found by ancestry or by change
        // id, so a member rebased onto the newer trunk is named as itself and
        // the refusal says how it moves — never "fix the branch", which read as
        // an instruction to put a copy back on the old base.
        let moved = stale_parent_moved_branches(opened, entry, &parent.commit)?;
        // The release is a name read from the repository.
        let shown_release = inline_human_text(release_name);
        match moved {
            // `moved` is jj's account of where the member went, built from the
            // bookmarks and ids it holds, so the refusal escapes it.
            Some(moved) => eprintln!(
                "{repo}: refusing to rebase {shown_release}: parent {} is stale{no_bookmark}; it \
                 was {}. `knives release advance` moves the member to its branch, then \
                 re-run; carrying the old commit could ship pre-rewrite code.",
                parent.commit.short(),
                inline_human_text(&moved),
            ),
            None => eprintln!(
                "{repo}: refusing to rebase {shown_release}: parent {} is stale{no_bookmark}, \
                 and no local branch continues it. Drop it from the release (`knives release \
                 drop {}`) or restore its branch, then re-run; carrying it could ship \
                 pre-rewrite code.",
                parent.commit.short(),
                parent.commit.short(),
            ),
        }
        return Ok(None);
    }
    Ok(Some((members, shed)))
}

/// A resolved rebase destination: the commit, the label the report and
/// provenance use, and which of our pull requests the forge says landed by it.
struct RebaseDestination {
    onto: knives::ids::CommitId,
    reference: String,
    /// Empty for an explicit reference: dropping is the bare default's job,
    /// because only it knows the target covers every landing.
    landed: Vec<PullRequest>,
}

/// Where a rebase was asked to go: onto a reference the caller named, or,
/// with none, onto the trunk commit that covers every landing the forge
/// named before the fork's lock ([`merged_landings`]).
enum Asked<'a> {
    Reference(&'a str),
    Merged(Landings),
}

/// What the forge said, asked before the fork's lock, of which of our pull
/// requests merged onto the trunk ([`merged_landings`]).
struct Landings {
    /// The pull requests that landed, or the line that says why the bare
    /// rebase has no target, said where the target is placed.
    landed: Result<Vec<PullRequest>, NoTarget>,
    /// The forge cache's note, where writing it failed: said once the
    /// target is placed, as it was when the forge was asked there.
    persisted: Option<String>,
}

/// Why a bare rebase has no target, in the line that says so.
enum NoTarget {
    /// The forge could not be asked, or did not answer for each candidate:
    /// a line on stderr.
    Unasked(String),
    /// The forge answered, and no pull request merged: a line on stdout.
    NothingMerged(String),
}

#[derive(Clone, Copy)]
struct ExistingRebaseInput<'a> {
    opened: &'a knives::jj::Repo,
    /// The ledger the plan read, which reads the release in hand's members
    /// ([`read_release_in_hand`]).
    ledger: &'a [knives::ledger::Entry],
    /// Every earlier write of the release, read from `opened`.
    writes: &'a EarlierWrites,
    fork: &'a Fork<'a>,
    release_name: &'a str,
    release_commit: &'a knives::ids::CommitId,
    destination: &'a RebaseDestination,
    no_drop: bool,
    bound: Bound<'a>,
    /// The mark the drop's event ends with ([`release::unchecked_suffix`]).
    unchecked: &'a str,
}

/// Where the release already contains the target, the drop of landed members
/// alone ([`drop_landed_members_in`]), or `None` where it does not and the
/// rebase goes on to its move. A second pass that finds it there after a
/// first pass that staged a rebase, as where another writer rebased the
/// release onto the target during the push, refuses and names that path
/// ([`Recording::changed_path`]): nothing it would check says so. A second
/// pass that does not find it there after a first pass that staged the drop
/// alone goes on to the move, and refuses the same way where the move would
/// be confirmed ([`rebase_pass`]).
fn existing_rebase_exit(
    input: ExistingRebaseInput<'_>,
    recording: &mut Recording<'_, RebaseWrites>,
) -> anyhow::Result<Option<Exit>> {
    let ExistingRebaseInput {
        opened,
        ledger,
        writes,
        fork,
        release_name,
        release_commit,
        destination,
        no_drop,
        bound,
        unchecked,
    } = input;
    if !opened.is_ancestor(&destination.onto, release_commit)? {
        return Ok(None);
    }
    // The release is a name read from the repository; the destination is the
    // caller's argument or a commit id this run resolved.
    let shown_release = inline_human_text(release_name);
    println!(
        "{}: {shown_release} already contains {}",
        fork.name, destination.reference
    );
    if let Pass::Confirm(prepared) = recording.pass()
        && prepared.carried.rebase.is_some()
    {
        let change = format!(
            "the first pass rebased {shown_release} onto {}, and now {shown_release} already \
             contains it",
            destination.reference
        );
        return Ok(Some(recording.changed_path(change)));
    }
    if no_drop {
        return Ok(Some(Exit::Ok));
    }
    drop_landed_members_in(
        fork,
        (opened, ledger, writes),
        (release_name, destination),
        (bound, unchecked, recording),
    )
    .map(Some)
}

/// The commit a rebase moves onto, with the label the report and provenance use.
///
/// An explicit reference is taken at its word. Without one, the default is the
/// first upstream trunk commit that contains every merged pull request — merged,
/// not closed, because closed landed nothing.
fn rebase_target(
    fork: &Fork<'_>,
    opened: &knives::jj::Repo,
    asked: &Asked<'_>,
) -> anyhow::Result<Option<RebaseDestination>> {
    match asked {
        Asked::Reference(explicit) => Ok(Some(RebaseDestination {
            onto: opened.resolve_commit(explicit)?,
            reference: (*explicit).to_owned(),
            landed: Vec::new(),
        })),
        Asked::Merged(landings) => merged_rebase_target(fork, opened, landings),
    }
}

fn select_merged_numbers(discovery: &knives::snapshot::Discovery<'_>, trunk: &str) -> Vec<u64> {
    knives::forge::merged_onto(&discovery.ours(), trunk)
        .iter()
        .map(|pull| pull.number)
        .collect()
}

/// Which of our pull requests the forge says merged onto the trunk, asked
/// before the fork's lock; each line it has to say is kept for
/// [`merged_rebase_target`] to say, where the target is placed.
fn merged_landings(fork: &Fork<'_>, cache_root: Option<&std::path::Path>) -> Landings {
    let repo = &fork.name;
    let entry = fork.entry;
    // The forge's own text, which prints more than one line.
    let unasked = |error: &dyn std::fmt::Display| Landings {
        landed: Err(NoTarget::Unasked(format!(
            "{repo}: could not ask the forge which pull requests merged: {}; provide a commit \
             to rebase onto",
            knives::ledger::problem_human_text(&error.to_string())
        ))),
        persisted: None,
    };
    let forge = CliForge;
    let opened_snapshot = match knives::snapshot::open(knives::snapshot::SnapshotConfig {
        forge: &forge,
        path: &fork.checkout.path,
        upstream: entry.remote(knives::config::Role::Upstream),
        remotes: [
            entry.remote(knives::config::Role::Origin),
            entry.remote(knives::config::Role::Release),
        ],
        cache_root,
    }) {
        Ok(opened_snapshot) => opened_snapshot,
        Err(error) => return unasked(&error),
    };
    let snapshot = match opened_snapshot.complete_with(entry.trunk(), select_merged_numbers) {
        Ok(snapshot) => snapshot,
        Err(error) => return unasked(&error),
    };
    let candidates = knives::forge::merged_onto(snapshot.ours(), entry.trunk());
    let landed = verified_merged_candidates(repo, &snapshot, &candidates, entry.trunk()).and_then(
        |landed| {
            if landed.is_empty() {
                Err(NoTarget::NothingMerged(format!(
                    "{repo}: no pull request has merged, so there is no default target; \
                     provide a commit to rebase onto"
                )))
            } else {
                Ok(landed)
            }
        },
    );
    // The note carries the OS's message and the cache path it names.
    let persisted = snapshot.persist(None).err().map(|note| {
        format!(
            "{repo}: {}",
            knives::ledger::problem_human_text(&note.to_string())
        )
    });
    Landings { landed, persisted }
}

/// The bare-rebase default target, or `None` with its reason already printed.
///
/// Rebasing to this point makes every merged branch's work part of the members'
/// shared history without carrying anything upstream has not accepted. With
/// nothing merged there is no such point, and which commit to move onto goes
/// back to being a judgment the caller must make. `landings` is what the
/// forge said before the fork's lock ([`merged_landings`]), read by each pass
/// of the rebase; the merge commits are placed on the trunk as this
/// repository holds it now.
fn merged_rebase_target(
    fork: &Fork<'_>,
    opened: &knives::jj::Repo,
    landings: &Landings,
) -> anyhow::Result<Option<RebaseDestination>> {
    let repo = &fork.name;
    let trunk = fork.entry.trunk_ref();
    let Landings { landed, persisted } = landings;
    let result: anyhow::Result<Option<RebaseDestination>> = (|| {
        let landed = match landed {
            Ok(landed) => landed,
            Err(NoTarget::Unasked(line)) => {
                eprintln!("{line}");
                return Ok(None);
            }
            Err(NoTarget::NothingMerged(line)) => {
                println!("{line}");
                return Ok(None);
            }
        };
        let tip = opened.resolve_commit(&trunk)?;
        let mut placed: Vec<(u64, knives::ids::CommitId)> = Vec::new();
        let mut unplaced: Vec<u64> = Vec::new();
        for pull in landed {
            let oid = pull.merge_commit.as_ref().map(|merge| merge.oid.as_str());
            let number = pull.number;
            // A merge commit the forge did not name, one this repository does
            // not hold, and one held off the trunk are one fact here: the local
            // trunk does not carry that landing yet. A read that fails (the
            // index or the store failing, or a forge answer that is no full
            // commit id) is no such fact, so the rebase fails with what failed.
            let held = match oid {
                Some(oid) => opened.held_commit(oid).map_err(|error| {
                    anyhow::Error::new(error).context(format!(
                        "{repo}: could not read the merge commit {oid} of #{number}"
                    ))
                })?,
                None => None,
            };
            match held {
                Some(commit) if opened.is_resolved_ancestor(&commit, &tip)? => {
                    placed.push((number, commit));
                }
                _ => unplaced.push(number),
            }
        }
        if !unplaced.is_empty() {
            println!(
                "{repo}: the merge commit(s) of {} are not in the local {trunk}; \
                 run knives sync, or provide a commit to rebase onto",
                numbered(&unplaced)
            );
            return Ok(None);
        }
        let Some((onto, reference)) = covering_commit(repo, opened, &placed, &trunk)? else {
            return Ok(None);
        };
        Ok(Some(RebaseDestination {
            onto,
            reference,
            landed: landed.clone(),
        }))
    })();
    if let Some(note) = persisted {
        eprintln!("{note}");
    }
    result
}

/// The candidates the forge says merged onto `trunk`, or why it cannot say:
/// a candidate it reported no facts for.
fn verified_merged_candidates(
    repo: &RepoName,
    snapshot: &knives::snapshot::CompletedSnapshot<'_>,
    candidates: &[knives::forge::PullSummary],
    trunk: &str,
) -> Result<Vec<PullRequest>, NoTarget> {
    let unanswered: Vec<u64> = candidates
        .iter()
        .filter(|candidate| snapshot.fact(candidate.number).is_none())
        .map(|candidate| candidate.number)
        .collect();
    if !unanswered.is_empty() {
        return Err(NoTarget::Unasked(format!(
            "{repo}: could not ask the forge which pull requests merged: it did not report \
             facts for {}; provide a commit to rebase onto",
            numbered(&unanswered)
        )));
    }
    Ok(candidates
        .iter()
        .filter_map(|candidate| snapshot.fact(candidate.number))
        .map(|fact| &fact.pull)
        .filter(|pull| pull.is_merged() && pull.base_ref_name.as_deref() == Some(trunk))
        .cloned()
        .collect())
}

/// The first trunk commit containing every landing in `placed`: their maximum
/// by ancestry, which on a trunk is the newest of them.
fn covering_commit(
    repo: &RepoName,
    opened: &knives::jj::Repo,
    placed: &[(u64, knives::ids::CommitId)],
    trunk: &str,
) -> anyhow::Result<Option<(knives::ids::CommitId, String)>> {
    let Some(((_, first), rest)) = placed.split_first() else {
        anyhow::bail!("{repo}: no landed merge commit to cover; this is a bug");
    };
    let mut covering = first.clone();
    for (_, commit) in rest {
        if opened.is_ancestor(&covering, commit)? {
            covering = commit.clone();
        }
    }
    let numbers: Vec<u64> = placed.iter().map(|(number, _)| *number).collect();
    for (_, commit) in placed {
        if commit != &covering && !opened.is_ancestor(commit, &covering)? {
            // Merge commits that do not sit on one line cannot all be covered by
            // one of them; picking any would leave merged work out silently.
            println!(
                "{repo}: the merge commits of {} do not sit on one line of {trunk}; \
                 provide a commit to rebase onto",
                numbered(&numbers)
            );
            return Ok(None);
        }
    }
    println!(
        "{repo}: every merged pull request ({}) is in {trunk} by {}; rebasing onto it",
        numbered(&numbers),
        covering.short()
    );
    let label = covering.short().to_owned();
    Ok(Some((covering, label)))
}

/// `#7, #12` — pull requests named the way the forge shows them.
fn numbered(numbers: &[u64]) -> String {
    let numbers: Vec<String> = numbers.iter().map(|number| format!("#{number}")).collect();
    numbers.join(", ")
}

/// Whether every member has landed at or before `onto`. No members is not that:
/// it is its own refusal, with its own message.
fn all_landed(
    opened: &knives::jj::Repo,
    members: &[knives::ids::CommitId],
    onto: &knives::ids::CommitId,
) -> anyhow::Result<bool> {
    if members.is_empty() {
        return Ok(false);
    }
    for member in members {
        if !opened.is_ancestor(member, onto)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// What the drop of landed members found and staged
/// ([`landed_drop_after_rebase`]).
enum LandedDrop {
    /// No landed member to drop: nothing is written.
    Nothing,
    /// The drop refused and wrote nothing ([`keep_the_target`]).
    Refused,
    /// The drop's write, staged, whose event is appended once it is pushed
    /// and landed ([`finish_landed_drop`]).
    Written(Box<DroppedWrite>),
}

/// The drop's write, as [`finish_landed_drop`] records and reports it.
struct DroppedWrite {
    /// Its edit event, drafted before the write is visible ([`drop_event`]).
    event: EventDraft,
    delta: String,
    written: knives::jj::ReleaseWritten,
    /// How many parents the written release has.
    kept: usize,
}

/// What the drop of landed members would write, read before it writes
/// anything ([`landed_drop_plan`]).
enum DropPlan {
    /// No landed member to drop.
    Nothing,
    /// The drop refused, saying why ([`keep_the_target`]).
    Refused,
    /// The write to make.
    Write(Box<DropWrite>),
}

/// The write of a drop of landed members ([`stage_landed_drop`]), and what a
/// confirming pass compares: each input of the write but its commit.
#[derive(Debug)]
struct DropWrite {
    /// The release the drop writes again.
    release: knives::ids::CommitId,
    /// The parents it keeps, in parent order.
    kept: Vec<knives::ids::CommitId>,
    /// The delta its write and its event record.
    delta: String,
    /// Each kept parent with its source ([`release::parent_sources`]).
    provenance: Vec<(String, knives::ids::CommitId)>,
    /// The written release's message.
    message: String,
    /// How the release reads ([`read_release_in_hand`]): what its own
    /// change is measured against ([`ReleaseReading::measured`]).
    reading: ReleaseReading,
    /// Every earlier write of the release ([`EarlierWrites`]).
    earlier: Vec<knives::ids::CommitId>,
}

/// The drop of landed members after the move, planned and staged on the
/// rebase's own chain ([`landed_drop_plan`], [`stage_landed_drop`]), over the
/// release as the stage holds it, the rebase moved and re-described
/// ([`Stage::opened`]), and before the rebase's event is appended, so the
/// ledger it reads does not hold that event yet. The drop does not need it:
/// the write before the move leaves out every carrier and plain commit of the
/// release ([`shed_stale_bases`]), so the rebased release reads its members
/// from its parents alone with or without its event
/// ([`read_release_in_hand`]), and it is the drop's source, never one of the
/// earlier writes the drop sweeps. Its event ends with `unchecked`, the
/// rebase's mark.
///
/// With no landed tip a parent of the release there is nothing to drop, so
/// the release's earlier writes are not read.
fn landed_drop_after_rebase(
    (fork, stage): (&Fork<'_>, &mut Stage),
    (release_name, destination): (&str, &RebaseDestination),
    unchecked: &str,
) -> anyhow::Result<LandedDrop> {
    if destination.landed.is_empty() {
        return Ok(LandedDrop::Nothing);
    }
    let opened = stage.opened()?;
    let release_parents = opened.parent_commits(release_name)?;
    if !destination.landed.iter().any(|pull| {
        opened
            .local_bookmark_tip(&pull.head_ref_name)
            .is_some_and(|tip| release_parents.contains(&tip))
    }) {
        return Ok(LandedDrop::Nothing);
    }
    let (ledger, writes) = ledger_and_release_writes(fork, &opened, release_name)?;
    let plan = match landed_drop_plan(
        fork,
        (&opened, &ledger, &writes),
        (release_name, destination),
    )? {
        DropPlan::Nothing => return Ok(LandedDrop::Nothing),
        DropPlan::Refused => return Ok(LandedDrop::Refused),
        DropPlan::Write(plan) => plan,
    };
    let written = stage_landed_drop((fork, stage), (release_name, &plan))?;
    let event = drop_event(
        (fork.entry, &opened),
        (release_name, unchecked),
        &plan,
        &written,
    )?;
    let kept = plan.kept.len();
    Ok(LandedDrop::Written(Box::new(DroppedWrite {
        event,
        delta: plan.delta,
        written,
        kept,
    })))
}

/// The drop of landed members as a command's one write, through both passes
/// of the rebase ([`record_in_two_passes`]). Each pass plans the drop from
/// `opened`, the repository as it reads it, `ledger` and `writes`, the
/// release's earlier writes read from it ([`landed_drop_plan`]). The first
/// stages the write ([`stage_landed_drop`]) and drafts its event; the
/// second compares its plan and the event of the staged write with the first
/// pass's, lands the write where nothing it moves has moved, and appends the
/// event and reports ([`finish_rebase`]). A second pass whose plan finds no
/// landed member to drop refuses and names that path
/// ([`Recording::changed_path`]). Nothing moved before it, so no member was
/// left conflicted by a move.
fn drop_landed_members_in(
    fork: &Fork<'_>,
    (opened, ledger, writes): (&knives::jj::Repo, &[knives::ledger::Entry], &EarlierWrites),
    (release_name, destination): (&str, &RebaseDestination),
    (bound, unchecked, recording): (Bound<'_>, &str, &mut Recording<'_, RebaseWrites>),
) -> anyhow::Result<Exit> {
    let plan = match landed_drop_plan(fork, (opened, ledger, writes), (release_name, destination))?
    {
        DropPlan::Nothing => {
            if matches!(recording.pass(), Pass::Build) {
                return Ok(members_exit(&[]));
            }
            // The first pass staged this drop, and this one finds no landed
            // member to drop, as where another writer deleted or moved a
            // landed member's branch during the push. No check need have said
            // so, so the refusal names the path.
            let change = format!(
                "the first pass dropped landed members from {}, and now it finds none to drop",
                inline_human_text(release_name)
            );
            return Ok(recording.changed_path(change));
        }
        // It said why ([`keep_the_target`]): in a second pass, that is the
        // changed answer the driver points to.
        DropPlan::Refused => return Ok(Exit::Incomplete),
        DropPlan::Write(plan) => plan,
    };
    let (written, staged) = match recording.pass() {
        Pass::Build => {
            let mut stage = Stage::new(&fork.checkout.path);
            let written = stage_landed_drop((fork, &mut stage), (release_name, &plan))?;
            (Cow::Owned(written), stage.finish())
        }
        Pass::Confirm(prepared) => match &prepared.carried.drop {
            LandedDrop::Written(dropped) => (Cow::Borrowed(&dropped.written), None),
            // A first pass that staged a rebase is told before the drop
            // ([`existing_rebase_exit`]), and one that staged the drop alone
            // staged its write: no other first pass reaches this one.
            LandedDrop::Nothing | LandedDrop::Refused => {
                anyhow::bail!("a confirming drop of landed members has no staged write")
            }
        },
    };
    let event = drop_event(
        (fork.entry, opened),
        (release_name, unchecked),
        &plan,
        &written,
    )?;
    let verdict = Verdict::default()
        .fact("the drop of landed members", &plan)
        .fact("the drop's event", &event);
    if matches!(recording.pass(), Pass::Build) {
        let written = written.into_owned();
        recording.prepare(Prepared {
            writes: vec![(Namespace::Edits, written.commit.clone())],
            staged,
            verdict,
            report: Vec::new(),
            carried: RebaseWrites {
                rebase: None,
                conflicted: Vec::new(),
                drop: LandedDrop::Written(Box::new(DroppedWrite {
                    event,
                    delta: plan.delta.clone(),
                    written,
                    kept: plan.kept.len(),
                })),
            },
        });
        return Ok(Exit::Ok);
    }
    drop(written);
    let operation = drop_operation(release_name, &plan.delta);
    let Some(confirmed) = recording.confirm(&verdict, &operation)? else {
        return Ok(Exit::Incomplete);
    };
    finish_rebase(fork, release_name, confirmed, bound)
}

/// What the drop of the members whose pull requests landed at or before the
/// rebase target would write, read from `opened`, with no write.
///
/// Only a member carrying nothing past the target is dropped: a branch with
/// commits beyond its merged pull request still holds undelivered work, and
/// that is said instead. A flat release has no base parent, so the target
/// reaches it only through a parent that descends from it: a member, or a
/// carrier (an earlier write of the release), which the drop leaves out.
/// Where no other kept parent descends from the target, the drop keeps each
/// landed member that does, and says why; where no landed member does
/// either, it refuses and drops nothing ([`keep_the_target`]). Where no
/// parent would remain, it refuses too. The drop writes the release as a
/// duplicate onto the kept parents, which keeps every resolution the release
/// holds. It does not follow `drop`'s rule (spec R11,
/// `knives::jj::edit_candidate`): a member it drops carries nothing past the
/// target, so its removal changes no merge of the kept parents. It leaves
/// out the release's carriers, as every write composing from its parents
/// does: a carrier never counts as a parent that remains. Over a recorded
/// release of plain commits, its members are those its record keeps, and
/// the write keeps the plain commits' change with none of them a parent;
/// over a release that keeps members through its carrier, its members are
/// its member parents and those, and the write keeps its own change over
/// them ([`ReleaseReading::measured`]). `opened` is the repository as the
/// caller reads it, `ledger` this repository's ledger, and `writes` the
/// release's earlier writes read from it. Whether a landed member carries
/// work past the target is jj's reading at `opened`'s operation
/// ([`knives::jj::Repo::carries_work_past`]).
fn landed_drop_plan(
    fork: &Fork<'_>,
    (opened, ledger, writes): (&knives::jj::Repo, &[knives::ledger::Entry], &EarlierWrites),
    (release_name, destination): (&str, &RebaseDestination),
) -> anyhow::Result<DropPlan> {
    let repo = &fork.name;
    let entry = fork.entry;
    let release = opened.resolve_commit(release_name)?;
    // A recorded release of plain commits merges none of its members: they
    // are the ones its record keeps, its carrier's recorded members, and no
    // plain commit is a landing; a release that keeps members through its
    // carrier holds them as members too, each by the rule of the members of
    // the release in hand, read at its base ([`read_release_in_hand`]).
    let base = members_base(opened, entry, &release)?;
    let reading = read_release_in_hand(
        opened,
        (ledger, release_name),
        (writes, &release),
        base.as_ref(),
    )?;
    let parents = &reading.members;
    // Each landed member the drop would take out, with its pull request, in
    // the forge's order.
    let mut dropped: Vec<(knives::ids::CommitId, &PullRequest)> = Vec::new();
    for pull in &destination.landed {
        let Some(tip) = opened.local_bookmark_tip(&pull.head_ref_name) else {
            continue;
        };
        if !parents.contains(&tip) {
            continue;
        }
        if opened.carries_work_past(&destination.onto, &tip)? {
            // The head branch is the forge's name for it, a ref a remote gave.
            println!(
                "{repo}: kept {}: it carries work past #{}",
                inline_human_text(&pull.head_ref_name),
                pull.number
            );
            continue;
        }
        dropped.push((tip, pull));
    }
    if dropped.is_empty() {
        return Ok(DropPlan::Nothing);
    }
    let shown_release = inline_human_text(release_name);
    let Some((kept, delta)) = keep_the_target(
        (repo, &shown_release, destination),
        opened,
        parents,
        dropped,
    )?
    else {
        return Ok(DropPlan::Refused);
    };
    if delta.is_empty() {
        return Ok(DropPlan::Nothing);
    }
    let provenance = release::parent_sources(opened, entry, &entry.release_scheme(), &kept)?;
    let message = release::composition_message(release_name, &provenance, &delta);
    Ok(DropPlan::Write(Box::new(DropWrite {
        release,
        kept,
        delta,
        provenance,
        message,
        reading,
        earlier: writes.commits().to_vec(),
    })))
}

/// Stage the drop `plan` describes of `release_name` on `stage`: the release
/// written again as a duplicate onto the parents it keeps, the name moved to
/// it ([`knives::jj::write_release`]). Nothing is visible, nor any bookmark
/// moved, until the stage lands after the write's push.
fn stage_landed_drop(
    (fork, stage): (&Fork<'_>, &mut Stage),
    (release_name, plan): (&str, &DropWrite),
) -> anyhow::Result<knives::jj::ReleaseWritten> {
    Ok(knives::jj::write_release(
        Writing::Staged(stage),
        &knives::jj::ReleaseWrite {
            source: Some(&plan.release),
            parents: &plan.kept,
            measured: plan.reading.measured(),
            message: Some(&plan.message),
            bookmark: Some(release_name),
            publish_remote: Some(fork.entry.publish_remote()),
            earlier: &plan.earlier,
            operation: &drop_operation(release_name, &plan.delta),
        },
    )?)
}

/// The description of the operation of a drop of landed members that
/// records `delta`, staged and landed alike.
fn drop_operation(release_name: &str, delta: &str) -> String {
    format!("knives: {release_name}: {delta}")
}

/// The edit event of `written`, the drop `plan` planned of `release_name`,
/// read against `opened`, the repository as the write read it, whose
/// bookmarks on each parent it records ([`edit_event`]). Its text ends with
/// `unchecked` ([`release::unchecked_suffix`]).
fn drop_event(
    (entry, opened): (&knives::config::RepoEntry, &knives::jj::Repo),
    (release_name, unchecked): (&str, &str),
    plan: &DropWrite,
    written: &knives::jj::ReleaseWritten,
) -> anyhow::Result<EventDraft> {
    edit_event(
        entry,
        opened,
        &EditRecord {
            release: release_name,
            delta: &plan.delta,
            created: &written.commit,
            change: &written.change,
            provenance: &plan.provenance,
            unions: &written.unions,
            unchecked,
            loss_references: &[],
            inherited_predecessor: plan.reading.inherited_predecessor.as_ref(),
        },
    )
}

/// Append the event of the drop's write, where it wrote one, and report it:
/// the release's parents, the commit it replaced, and its conflict report,
/// which names `conflicted`, the members a move before it left conflicted.
/// `last` is the command's last write, the drop's where it wrote. It gives
/// the exit: [`Exit::Incomplete`] where the drop refused, else
/// [`members_exit`] of `conflicted`.
fn finish_landed_drop(
    fork: &Fork<'_>,
    (release_name, drop): (&str, LandedDrop),
    (bound, conflicted): (Bound<'_>, &[release::ConflictedMember]),
    last: Option<&release::ReportedWrite>,
) -> anyhow::Result<Exit> {
    let dropped = match drop {
        LandedDrop::Nothing => return Ok(members_exit(conflicted)),
        LandedDrop::Refused => return Ok(Exit::Incomplete),
        LandedDrop::Written(dropped) => dropped,
    };
    let repo = &fork.name;
    scribe_for(fork, bound)?.record(&dropped.event.draft())?;
    // The delta names the forge's head branches; the ledger keeps it raw.
    println!(
        "{repo}: {} now has {} parent(s): {}",
        inline_human_text(release_name),
        dropped.kept,
        inline_human_text(&dropped.delta)
    );
    report_replaced(repo, release_name, &dropped.written);
    println!(
        "{}",
        release::rebase_conflict_report(
            (repo, release_name),
            last.map_or(Ok(&[][..]), release::ReportedWrite::conflicts),
            &dropped.written.unions,
            conflicted
        )
    );
    Ok(members_exit(conflicted))
}

/// The parents the landed drop keeps and the delta its write records, or
/// `None` after a refusal, which writes nothing.
///
/// `parents` are the release's members, its carriers left out: a carrier
/// never counts as a parent that remains. `dropped` are the landed members
/// the drop would take out, each with its pull request, in the forge's
/// order. Where no parent would remain, the drop refuses. A flat release
/// has no base parent, so the target reaches it only through a parent that
/// descends from the target or is it: a member, or a carrier (an earlier
/// write of the release), which the drop leaves out. Where a kept member
/// does, every landed member goes. Where none does, the landed members that
/// descend from the target stay, named in one line, and the others go; with
/// none left to go, the delta is empty and nothing is written. Where no
/// landed member descends from it either, as where only a carrier is on the
/// target, the drop refuses.
fn keep_the_target(
    (repo, shown_release, destination): (&RepoName, &str, &RebaseDestination),
    opened: &knives::jj::Repo,
    parents: &[knives::ids::CommitId],
    dropped: Vec<(knives::ids::CommitId, &PullRequest)>,
) -> anyhow::Result<Option<(Vec<knives::ids::CommitId>, String)>> {
    let kept = parents_left(parents, &dropped);
    if kept.is_empty() {
        println!(
            "{repo}: every member of {shown_release} landed; dropping them all would leave it \
             without a parent, so nothing was dropped"
        );
        return Ok(None);
    }
    let onto = &destination.onto;
    let mut carried = false;
    for parent in &kept {
        if opened.is_ancestor(onto, parent)? {
            carried = true;
            break;
        }
    }
    if carried {
        return Ok(Some((kept, dropped_delta(&dropped))));
    }
    let (mut on_target, mut rest) = (Vec::new(), Vec::new());
    for landed in dropped {
        if opened.is_ancestor(onto, &landed.0)? {
            on_target.push(landed);
        } else {
            rest.push(landed);
        }
    }
    // The target is the caller's argument or a commit id this run resolved.
    let target = &destination.reference;
    if on_target.is_empty() {
        println!(
            "{repo}: no member of {shown_release} would carry {target}: dropping {} would take \
             {target}'s changes out of it, so nothing was dropped",
            shown_branches(&rest)
        );
        return Ok(None);
    }
    println!(
        "{repo}: kept {}: no member but the landed ones is on {target}; dropping them would \
         take {target}'s changes out of {shown_release}",
        shown_branches(&on_target)
    );
    Ok(Some((parents_left(parents, &rest), dropped_delta(&rest))))
}

/// `parents` less each landed member in `dropped`, in parent order.
fn parents_left(
    parents: &[knives::ids::CommitId],
    dropped: &[(knives::ids::CommitId, &PullRequest)],
) -> Vec<knives::ids::CommitId> {
    parents
        .iter()
        .filter(|parent| !dropped.iter().any(|(tip, _)| tip == *parent))
        .cloned()
        .collect()
}

/// The delta the release records for the landed members it drops, empty
/// for none.
fn dropped_delta(dropped: &[(knives::ids::CommitId, &PullRequest)]) -> String {
    dropped
        .iter()
        .map(|(_, pull)| {
            format!(
                "dropped {}: landed upstream as #{}",
                pull.head_ref_name, pull.number
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The head branches of `landed`, as a line shows them. Each is the forge's
/// name for it, a ref a remote gave.
fn shown_branches(landed: &[(knives::ids::CommitId, &PullRequest)]) -> String {
    landed
        .iter()
        .map(|(_, pull)| inline_human_text(&pull.head_ref_name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A composition rebase that just happened: what moved, and onto what.
struct RebasedRelease<'a> {
    name: &'a str,
    reference: &'a str,
    onto: &'a knives::ids::CommitId,
    /// The release's members before the move. A member that the target's
    /// history already held keeps its commit, so it did not move.
    members: &'a [knives::ids::CommitId],
    shed: usize,
    /// The release commit the rebase moved: what the fork had before it.
    before: &'a knives::ids::CommitId,
    /// The release logs the shed write unioned before the rebase.
    shed_unions: Vec<knives::jj::UnionedFile>,
    inherited_predecessor: Option<&'a knives::ids::CommitId>,
}

/// Re-describe the rebased release so the recorded provenance names the
/// rewritten parents, writing in the same operation the union of each release
/// log the move left conflicted, and report what moved. The re-describe is
/// the write the rebase records: it is staged on the rebase's chain
/// (`stage`), read through the stage as soon as it is written
/// ([`release::ReportedWrite::of`]), and its event is drafted here, ending
/// with `unchecked`, for the caller to append once every write of the
/// command is pushed and landed. It gives that write's commit, its reading,
/// its event, and the members the move left conflicted
/// ([`conflicted_moved_members`]), which its report names.
fn report_rebased_release(
    (fork, stage): (&Fork<'_>, &mut Stage),
    rebased: RebasedRelease<'_>,
    unchecked: &str,
) -> anyhow::Result<(
    knives::ids::CommitId,
    release::ReportedWrite,
    EventDraft,
    Vec<release::ConflictedMember>,
)> {
    let repo = &fork.name;
    let entry = fork.entry;
    let moved = stage.opened()?;
    let created = moved.resolve_commit(rebased.name)?;
    let new_parents = moved.parent_commits(rebased.name)?;
    let provenance = release::parent_sources(&moved, entry, &entry.release_scheme(), &new_parents)?;
    let conflicted = conflicted_moved_members(&moved, &provenance, rebased.members)?;
    let delta = format!("rebased onto {}", rebased.reference);
    let message = release::composition_message(rebased.name, &provenance, &delta);
    let (described, described_unions) = knives::jj::describe_release(
        Writing::Staged(&mut *stage),
        (&created, rebased.before),
        (
            &message,
            &format!("knives: {}: record rebased provenance", rebased.name),
        ),
    )?;
    let written = release::ReportedWrite::of(stage.opened()?, described.clone());
    let unions = rebase_unions(
        rebased.shed_unions,
        described_unions,
        written.conflicts().unwrap_or_default(),
    );
    // A rebase rewrites every member's commit id; without this the ledger's
    // last (branch, commit) pairing for the release would name commits no
    // longer among its parents, and the next edit could not tell a rebuilt
    // branch from a stranger.
    // `describe` keeps the change id the rebased release already had.
    let change = moved.change_id_of(created.as_str())?;
    let stale_bases = if rebased.shed > 0 {
        format!(", {} stale base parent(s) shed", rebased.shed)
    } else {
        String::new()
    };
    // The release is a name read from the repository; the reference is the
    // caller's argument or a commit id this run resolved.
    println!(
        "{repo}: {} rebased onto {} ({}), {} member(s) moved with it{stale_bases}",
        inline_human_text(rebased.name),
        rebased.reference,
        rebased.onto.short(),
        new_parents.len()
    );
    println!(
        "{}",
        release::rebase_conflict_report(
            (repo, rebased.name),
            written.conflicts(),
            &unions,
            &conflicted
        )
    );
    // The event records the bookmarks on each parent as the move left them.
    let event = edit_event(
        entry,
        &moved,
        &EditRecord {
            release: rebased.name,
            delta: &delta,
            created: &described,
            change: &change,
            provenance: &provenance,
            unions: &unions,
            unchecked,
            loss_references: &[],
            inherited_predecessor: rebased.inherited_predecessor,
        },
    )?;
    Ok((described, written, event, conflicted))
}

/// Each member the move rebased whose new tip holds a conflict, with that
/// tip's conflicted files, read once, right after the move.
///
/// `provenance` names each parent of the moved release ([`release::parent_sources`]:
/// its branch, or its short commit id where no bookmark holds it). A parent
/// that is among `before`, the members before the move, kept its commit:
/// the target's history already held it, so the move did not touch it.
fn conflicted_moved_members(
    opened: &knives::jj::Repo,
    provenance: &[(String, knives::ids::CommitId)],
    before: &[knives::ids::CommitId],
) -> Result<Vec<release::ConflictedMember>, knives::jj::JjError> {
    let mut conflicted = Vec::new();
    for (name, tip) in provenance {
        if before.contains(tip) {
            continue;
        }
        let files = opened.conflicted_files(tip.as_str())?;
        if !files.is_empty() {
            conflicted.push(release::ConflictedMember {
                name: name.clone(),
                files,
            });
        }
    }
    Ok(conflicted)
}

/// The exit a rebase gives once its writes are done.
///
/// It is [`Exit::Findings`] where the move left a member conflicted, which
/// a person resolves on its branch, else [`Exit::Ok`]. A conflicted release
/// with no conflicted member is reported, and exits [`Exit::Ok`].
const fn members_exit(conflicted: &[release::ConflictedMember]) -> Exit {
    if conflicted.is_empty() {
        Exit::Ok
    } else {
        Exit::Findings
    }
}

/// What a rebase unioned, said once for its two writes: every union the
/// re-describe wrote, and each union the shed write made before the rebase
/// that the rebase neither unioned again nor left conflicted. A log the rebase
/// conflicted again and could not union is `conflicted`'s, and naming it as
/// unioned too would say the opposite of the tree.
fn rebase_unions(
    mut shed: Vec<knives::jj::UnionedFile>,
    mut described: Vec<knives::jj::UnionedFile>,
    conflicted: &[String],
) -> Vec<knives::jj::UnionedFile> {
    shed.retain(|union| {
        !conflicted.contains(&union.path) && !described.iter().any(|later| later.path == union.path)
    });
    described.append(&mut shed);
    described.sort_by(|first, second| first.path.cmp(&second.path));
    described
}

/// One line per copy the rebase made of an earlier release — tagged, named
/// by a release bookmark put back on it, or an earlier write of the release
/// in hand (`carriers`): abandoned, or kept with a note naming what rests on
/// it.
fn report_tagged_copies(
    repo: &RepoName,
    copies: &[knives::jj::TaggedCopy],
    (restored, carriers): (&[(String, knives::ids::CommitId)], &[knives::ids::CommitId]),
    release: &str,
) {
    for line in tagged_copy_lines(repo, copies, (restored, carriers), release) {
        println!("{line}");
    }
}

/// The lines [`report_tagged_copies`] prints. Tag and release names are read
/// from the repository, and what keeps a copy names bookmarks, tags and jj
/// workspaces (`what_keeps`, src/jj.rs), so each is escaped. A copy of an
/// earlier write of `release` is labelled as one, so no reader takes it for a
/// member's.
fn tagged_copy_lines(
    repo: &RepoName,
    copies: &[knives::jj::TaggedCopy],
    (restored, carriers): (&[(String, knives::ids::CommitId)], &[knives::ids::CommitId]),
    release: &str,
) -> Vec<String> {
    let mut lines = Vec::new();
    for copy in copies {
        let mut names: Vec<String> = copy.tags.iter().map(|tag| format!("tag {tag}")).collect();
        names.extend(
            restored
                .iter()
                .filter(|(_, commit)| *commit == copy.original)
                .map(|(name, _)| name.clone()),
        );
        let keeps_a_name = !names.is_empty();
        if carriers.contains(&copy.original) {
            names.push(carrier_label(release));
        }
        let of = format!(
            "the rebased copy of {} ({})",
            copy.original.short(),
            inline_human_text(&names.join(", "))
        );
        let copy_id = copy.copy.short();
        let original = if keeps_a_name {
            "the original keeps its name"
        } else {
            "the original stays where it was"
        };
        lines.push(copy.kept.as_ref().map_or_else(
            || format!("{repo}: abandoned {copy_id}, {of}; {original}"),
            |reason| {
                format!(
                    "{repo}: note: kept {copy_id}, {of}: {}",
                    inline_human_text(reason)
                )
            },
        ));
    }
    lines
}

/// The base the members of the release at `commit` are read from
/// ([`release::members_base`]), with the trunk tip of `entry`; `None` where
/// the trunk does not resolve, which holds no member.
fn members_base(
    opened: &knives::jj::Repo,
    entry: &knives::config::RepoEntry,
    commit: &knives::ids::CommitId,
) -> anyhow::Result<Option<knives::ids::CommitId>> {
    opened
        .resolve_commit(&entry.trunk_ref())
        .ok()
        .map(|trunk| release::members_base(opened, commit, &trunk))
        .transpose()
}

/// `feat/alpha (now 1a2b3c4d5e6f)` for every maintained branch that continues a
/// stale parent — grown past it or rebased off it — or `None` when none does.
fn stale_parent_moved_branches(
    opened: &knives::jj::Repo,
    entry: &knives::config::RepoEntry,
    parent: &knives::ids::CommitId,
) -> Result<Option<String>, knives::jj::JjError> {
    let branches = carried_from_tips(
        &opened.bookmark_tips()?,
        entry.trunk(),
        &entry.release_scheme(),
    );
    let trunks = trunk_positions(opened, entry)?;
    let moved: Vec<String> = BranchSuccessions::of(opened, &trunks, &branches)?
        .successors_of(parent)?
        .into_iter()
        .map(|(branch, tip)| format!("{branch} (now {})", tip.short()))
        .collect();
    Ok((!moved.is_empty()).then(|| moved.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use knives::ids::CommitId;
    use knives::jj::TaggedCopy;

    #[test]
    fn a_rebased_copy_names_its_tags_releases_and_keepers_escaped() {
        let copies = [TaggedCopy {
            original: CommitId::new("aaaa"),
            tags: vec!["v1\u{9b}2J".to_owned()],
            copy: CommitId::new("bbbb"),
            kept: Some("the working copy of workspace ws\u{1b}x rests on it".to_owned()),
        }];
        let restored = [("release/2026-01-01\u{9d}".to_owned(), CommitId::new("aaaa"))];

        let lines = tagged_copy_lines(
            &RepoName::new("demo"),
            &copies,
            (&restored, &[]),
            "release/2026-01-02",
        );

        assert_eq!(
            lines,
            [
                "demo: note: kept bbbb, the rebased copy of aaaa (tag v1\u{fffd}2J, \
              release/2026-01-01\u{fffd}): the working copy of workspace ws\u{fffd}x rests on it"
            ]
        );
    }

    #[test]
    fn a_rebased_copy_of_an_earlier_write_is_labelled_a_carrier_copy() {
        // Given: a rebase's copy of an earlier write of the release in hand,
        // which no tag or release bookmark names, abandoned.
        let copies = [TaggedCopy {
            original: CommitId::new("aaaa"),
            tags: Vec::new(),
            copy: CommitId::new("bbbb"),
            kept: None,
        }];
        let carriers = [CommitId::new("aaaa")];

        // When: the rebase reports it.
        let lines = tagged_copy_lines(&RepoName::new("demo"), &copies, (&[], &carriers), "sami");

        // Then: the copy is named as an earlier write's, never a member's.
        assert_eq!(
            lines,
            [
                "demo: abandoned bbbb, the rebased copy of aaaa (sami earlier write (carrier, \
                 not a member)); the original stays where it was"
            ]
        );
    }

    fn unioned(path: &str, first_line: &str) -> knives::jj::UnionedFile {
        knives::jj::UnionedFile {
            path: path.to_owned(),
            first_lines: vec![first_line.to_owned()],
            left_twice: Vec::new(),
        }
    }

    #[test]
    fn a_rebase_names_each_union_once_and_never_one_it_left_conflicted() {
        // Given: a shed write that unioned three logs, a re-describe that
        // unioned one of them again, and a rebase that left another
        // conflicted.
        let shed = vec![
            unioned("CHANGELOG.md", "## shed"),
            unioned("RELEASE_NOTES.md", "## shed"),
            unioned("docs/CHANGELOG.md", "## shed"),
        ];
        let described = vec![unioned("CHANGELOG.md", "## described")];
        let conflicted = ["RELEASE_NOTES.md".to_owned()];

        // When: the rebase says what it unioned.
        let unions = rebase_unions(shed, described, &conflicted);

        // Then: the re-describe's union stands for its path, the shed write's
        // stands where the rebase kept it, and the conflicted log is not named.
        assert_eq!(
            unions,
            [
                unioned("CHANGELOG.md", "## described"),
                unioned("docs/CHANGELOG.md", "## shed"),
            ]
        );
    }
}
