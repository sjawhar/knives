//! `knives release rebase`: move the release onto an upstream commit, with
//! each member whose commits the target's history does not hold.
//!
//! One ordered gate sequence — frozen pins, a published release in hand, stale
//! bases, the target's provenance, the landed members a bare rebase sheds —
//! around one `jj rebase -b <release> -d <target>`, with the restore of every
//! other pushed or published release name, the cleanup of the copies it makes
//! of earlier releases, and the report of what moved. The cut lives in
//! `release_cut`; the membership verbs in `release_edit`.

use knives::bind::Fork;
use knives::cli::Exit;
use knives::commands::claim::Bound;
use knives::commands::release;
use knives::forge::PullRequest;
use knives::forge::github::CliForge;
use knives::ids::{ReleaseScheme, RepoName};
use knives::ledger::inline_human_text;
use knives::ledger_retention::{Namespace, Publication};
use knives::release_model::{
    BranchSuccessions, EarlierWrites, ReleaseReading, carried_from_tips, carrier_label,
    read_release_in_hand, trunk_positions,
};
use knives::store::ForkLock;
use knives::{say as println, say_err as eprintln};

use super::release_edit::{
    EditRecord, ledger_and_release_writes, record_edit_event, refuse_edit_in_hand,
    release_is_locally_movable, report_hidden, report_replaced,
};

/// Rebase the composition onto an upstream commit: `jj rebase -b <release> -d <target>`.
///
/// Each member branch's commits that the target's history does not hold move
/// onto the target, and the release merge moves with them, member bookmarks
/// following their rewritten commits — recorded conflict resolutions replay
/// as ordinary rebase semantics. A member that the target's history holds
/// does not move. The upstream base is never a release parent; this is how
/// the release's members change theirs. A cut deliberately does not do this:
/// which upstream commit to move onto, and whether to move at all, is a
/// judgment. A published release in hand is refused
/// ([`release::published_release`]). Every other release name that is pushed
/// or published is put back on its commit, and one never pushed follows its
/// rewrite; tags stay where they were, and the copies the rebase makes of
/// pushed, published or tagged releases are abandoned unless something rests
/// on them. After a bare rebase, the members whose pull requests landed and
/// that carry nothing more are dropped, unless `--no-drop` keeps them. A
/// flat release has no base parent, so the target reaches it only through a
/// parent on the target: a member, or a carrier (an earlier write of the
/// release), which the drop leaves out. Where no other member is on the
/// target, the drop keeps the landed members that are; where none is, it
/// refuses and writes nothing ([`drop_landed_members_in`]).
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "rebasing is one ordered stateful gate sequence; its inputs remain explicit and its stages must not be separated"
)]
pub(crate) fn run_rebase(
    fork: &Fork<'_>,
    reference: Option<&str>,
    no_drop: bool,
    extra_consumers: &[&std::path::Path],
    cache_root: Option<&std::path::Path>,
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
    // Every network call is behind this rebase, so the fork's lock is taken
    // now, and the plan, the repository and the ledger it decides from are
    // read under it ([`release::Fetched::plan`]).
    let _fork = ForkLock::acquire(&fork.upstream)?;
    let opened = knives::jj::Repo::open(path)?;
    // The ledger the plan read, a fixed branch's writes in the order of
    // their history, so the record of a release that a newer write descends
    // from is never the newest write ([`release::Fetched::plan`]).
    let (plan, ledger) = fetched.plan(fork, &consumers)?;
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
    if let Some(exit) = existing_rebase_exit(ExistingRebaseInput {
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
    })? {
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
    // The rebase runs under the fork's rebase rule only where the checkout's
    // rule is the one `knives start` wrote. A rule a person stated, in the
    // repository or their user config, is theirs: the rebase runs under it as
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
    // Every refusal is behind. From here on the command writes; each write of
    // the release (the shed, the move, the re-describe and the drop) is read
    // into `last` as soon as it is written, and its headings print as
    // README.md's "Release workflow" says ([`release::with_last_write_headings`]).
    // Only the re-describe and the drop print a conflict report; the
    // re-describe reports the shed write's unions.
    release::with_last_write_headings(|last| {
        // The operation the repository is at before the rebase's first
        // write: a refused publication of the write the rebase records puts
        // back every operation of the rebase after it
        // ([`put_back_if_unpublished`]).
        let before = knives::jj::head_operation(path)?;
        let shed_write = shed_stale_bases(
            (fork, &opened, &mut *last),
            (&release_name, &release_commit),
            (&members, shed),
            (&reading, writes.commits()),
        )?;
        // The release the rebase moves: the write, when there was one.
        let (before_rebase, shed_unions) = shed_write.map_or_else(
            || (release_commit.clone(), Vec::new()),
            |written| (written.commit, written.unions),
        );
        // Everything below reads the release the write left, not the old
        // one: through the opening that read the write, else opened again.
        let reopened;
        let opened = if let Some(shed) = last.as_ref() {
            shed.opened().map_err(|error| anyhow::anyhow!("{error}"))?
        } else {
            reopened = knives::jj::Repo::open(path)?;
            &reopened
        };
        let after_shed = opened.resolve_commit(&release_name)?;
        // The change the move rewrites the release under: the reading after
        // the move finds the release by it, not by its name.
        let release_change = opened.change_id_of(after_shed.as_str())?;
        // Every earlier write of the name still visible, other than the
        // release in hand and the write just made, is one more commit the
        // rebase may copy: a carrier a conflicted write left visible, which
        // nothing hid. Its copy is cleaned up as a tagged release's is.
        let releases_own = [
            opened.change_id_of(release_commit.as_str())?,
            release_change.clone(),
        ];
        let mut earlier_originals = Vec::new();
        for earlier in
            EarlierWrites::read(opened, &release_name, &ledger, plan.published.as_ref())?.commits()
        {
            if opened.is_visible(earlier)?
                && !releases_own.contains(&opened.change_id_of(earlier.as_str())?)
            {
                earlier_originals.push(earlier.clone());
            }
        }
        // A pushed or published release name stays where it is: the rebase
        // rewrites each descendant of a moved member, earlier release merges
        // among them, and a push of the moved name would move what consumers
        // were given. A name never pushed follows its rewrite: nothing outside
        // this repository names it, and putting it back would make the old
        // member commits visible beside their rebased copies, divergent.
        let tips = opened.bookmark_tips()?;
        let publish_remote = knives::ids::RemoteName::new(entry.publish_remote());
        let mut kept_releases: Vec<(String, knives::ids::CommitId)> = Vec::new();
        let mut followers: Vec<String> = Vec::new();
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
                &ledger,
                release::ReleaseAt {
                    scheme: &scheme,
                    name: branch.as_str(),
                    commits: &[Some(commit)],
                },
            )?
            .is_some();
            if pushed || published {
                kept_releases.push((branch.to_string(), commit.clone()));
            } else if members.iter().try_fold(false, |found, member| {
                Ok::<bool, knives::jj::JjError>(found || opened.is_ancestor(member, commit)?)
            })? {
                followers.push(branch.to_string());
            }
        }
        let tagged = knives::jj::tagged_commits_a_rebase_copies(path, &release_name, &onto)?;
        knives::jj::rebase_branch_onto(path, &release_name, &onto, rebase_rule.as_deref())?;
        // The move rewrote the release under its change: the release it left
        // is the last write until the re-describe, so a step before that which
        // fails names its headings. It is read by that change, not by its
        // name, which a concurrent operation can leave conflicted, and the
        // reading keeps any error it meets: nothing that can fail comes
        // between the move and the restore of the pushed release names.
        *last = Some(release::ReportedWrite::read_moved(path, &release_change));
        let restored = knives::jj::restore_local_bookmarks(
            knives::jj::Writing::Now(path),
            &kept_releases,
            &format!("knives: {release_name}: keep every pushed release where it was"),
        )?;
        // Release names read from the repository.
        for (name, commit) in &restored {
            println!(
                "{repo}: {} stays at {}: it is pushed or published, and a rebase moves only \
                 the release in hand and its members",
                inline_human_text(name),
                commit.short()
            );
        }
        for name in &followers {
            println!(
                "{repo}: {} follows the rebase: it was never pushed or published",
                inline_human_text(name)
            );
        }
        let (rebased_commit, rebased, rebase_event, conflicted) = put_back_if_unpublished(
            (fork, &before),
            (&release_name, &onto),
            report_rebased_release(
                fork,
                RebasedRelease {
                    name: &release_name,
                    reference: &reference,
                    onto: &onto,
                    members: &members,
                    shed,
                    before: &before_rebase,
                    shed_unions,
                },
                last,
            ),
        )?;
        // After the re-describe, so a failed cleanup cannot leave the rebased
        // release described with its pre-rebase parents. The rebase's event
        // is appended only once every write the command records is made and
        // published: after the cleanup, and after the drop of landed members
        // where there is one.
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
        // The release and its earlier writes as the rebase's write left
        // them, read through the opening its conflict report read: nothing
        // wrote to the repository since.
        let cleaned = rebased
            .opened()
            .map_err(|error| anyhow::anyhow!("{error}"))
            .and_then(|rebased_repo| {
                let earlier = EarlierWrites::read(
                    rebased_repo,
                    &release_name,
                    &ledger,
                    plan.published.as_ref(),
                )?;
                Ok(knives::jj::abandon_tagged_copies(
                    knives::jj::Writing::Now(path),
                    &originals,
                    (
                        &onto,
                        knives::jj::RebasedName {
                            name: &release_name,
                            publish_remote: entry.publish_remote(),
                            commit: &rebased_commit,
                            earlier: earlier.commits(),
                        },
                    ),
                    &format!("knives: {release_name}: abandon rebased copies of earlier releases"),
                )?)
            });
        let cleaned = match cleaned {
            Ok(cleaned) => cleaned,
            Err(cleanup) => {
                // The rebase's write is made and published, and nothing is
                // dropped after a failed cleanup: its event is appended.
                return Err(
                    match rebase_event.record(fork, (&release_name, &unchecked), bound) {
                        Ok(()) => cleanup,
                        Err(recorded) => recorded.context(format!(
                            "could not clean up the rebase's copies: {cleanup:#}; then could \
                             not record the rebase"
                        )),
                    },
                );
            }
        };
        report_tagged_copies(
            repo,
            &cleaned.copies,
            (&restored, &earlier_originals),
            &release_name,
        );
        report_hidden(repo, &release_name, &cleaned.hidden);
        // What it drops next is dropped from the rebase's own write, so its
        // event carries the same mark as the rebase's. The drop's write is
        // made and published before either event is appended, so a refused
        // push puts the whole rebase back and records nothing. The members
        // the move left conflicted go with it: when the drop writes, its
        // report ends the command and names them.
        let drop = if no_drop {
            LandedDrop::Nothing
        } else {
            put_back_if_unpublished(
                (fork, &before),
                (&release_name, &onto),
                landed_drop_after_rebase(fork, (&release_name, &destination), last),
            )?
        };
        rebase_event.record(fork, (&release_name, &unchecked), bound)?;
        finish_landed_drop(
            fork,
            (&release_name, drop),
            (bound, &unchecked, &conflicted),
            last.as_ref(),
        )
    })
}

/// `result`, a write the rebase records, the re-describe of the moved
/// release ([`report_rebased_release`]) or the drop of landed members after
/// it ([`landed_drop_after_rebase`]), as it is, except where the publish
/// remote refused that write ([`knives::jj::JjError::Unpublished`]): its
/// operation was then never committed, no event of the rebase is appended
/// yet, and every other operation of this rebase after `before`, the
/// operation the repository was at before its first write, is put back
/// ([`knives::jj::revert_operations_after`]). Those are the write before the
/// move, the restore of the pushed release names, the re-describe and the
/// cleanup of the rebase's copies, each described `knives: <release>: …`,
/// and the `jj rebase` onto `onto`, which moved the members. So every
/// bookmark the rebase moved, each member's among them, is where it was
/// before it, no event records it, and the same command rebases again once
/// the publish remote takes the push. An operation of another session, and
/// a working-copy snapshot, are kept. Where the put-back fails, the error
/// says so: the bookmarks the rebase moved are then not where they were.
fn put_back_if_unpublished<T>(
    (fork, before): (&Fork<'_>, &str),
    (release_name, onto): (&str, &knives::ids::CommitId),
    result: anyhow::Result<T>,
) -> anyhow::Result<T> {
    let error = match result {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    let Some(knives::jj::JjError::Unpublished(refused)) =
        error.downcast_ref::<knives::jj::JjError>()
    else {
        return Err(error);
    };
    let own = format!("knives: {release_name}: ");
    let ours = |description: &str, args: Option<&str>| {
        description.starts_with(&own)
            || (description.starts_with("rebase ")
                && args.is_some_and(|args| args.contains(onto.as_str())))
    };
    // The release is a name read from the repository.
    let shown = inline_human_text(release_name);
    match knives::jj::revert_operations_after(&fork.checkout.path, before, &ours) {
        Ok(_) => Err(error.context(format!(
            "{}: the rebase of {shown} onto {} is put back, so every bookmark it moved is where \
             it was before it",
            fork.name,
            onto.short()
        ))),
        Err(put_back) => Err(anyhow::anyhow!(
            "{}: {}; putting the rebase of {shown} onto {} back failed too ({put_back}), so the \
             bookmarks it moved are not where they were before it, and no event records it",
            fork.name,
            refused.facts(),
            onto.short()
        )),
    }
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
/// and `jj rebase` would fail with jj's bare "is immutable". Refreshing is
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
/// A carrier left in would make the rebase copy it: `jj rebase -b` rewrites
/// every descendant of the members it moves, and a carrier is a merge of
/// them. Written out first, the release's resolutions over it become its own
/// change and move with it, and the carrier is hidden in the same write when
/// nothing holds it. A release whose record keeps members through its
/// carrier is written so too, with those members among its parents: they
/// move with its member parents, and the write is measured against every
/// member, so what the release resolved over them becomes its own change and
/// moves with it. A recorded release of plain commits is written so too:
/// its members are those its record keeps, none of them a parent of it, and
/// the write composes them afresh with no plain commit among its parents,
/// measured against them, so the plain commits' change becomes its own and
/// moves with it ([`ReleaseReading::measured`]). Its message is a cut's of
/// the member parents, each named from `opened`, the repository before the
/// write, with what the write left out as its own paragraph
/// ([`release::composition_message`]), so a move after it that fails leaves
/// a release whose parent block is true ([`release::read_parent_block`]).
/// The release it writes is read through one opening as soon as the write
/// is done ([`release::ReportedWrite`]) and left in `last`, the command's
/// last write, so a step after the write that fails still leaves it there.
/// It prints no conflict report: the re-describe after the move reports its
/// unions.
fn shed_stale_bases(
    (fork, opened, last): (
        &Fork<'_>,
        &knives::jj::Repo,
        &mut Option<release::ReportedWrite>,
    ),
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
        knives::jj::Writing::Now(&fork.checkout.path),
        &knives::jj::ReleaseWrite {
            source: Some(release_commit),
            parents: members,
            measured: reading.measured(),
            message: Some(&message),
            bookmark: Some(release_name),
            publish_remote: Some(fork.entry.publish_remote()),
            earlier,
            operation: &format!("knives: {release_name}: {delta}"),
            // No event records this write: the rebase records the release
            // it moves, after the move.
            publication: None,
        },
    )?;
    *last = Some(release::ReportedWrite::read(
        &fork.checkout.path,
        written.commit.clone(),
    ));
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

fn existing_rebase_exit(input: ExistingRebaseInput<'_>) -> anyhow::Result<Option<Exit>> {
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
    println!(
        "{}: {} already contains {}",
        fork.name,
        inline_human_text(release_name),
        destination.reference
    );
    if no_drop {
        return Ok(Some(Exit::Ok));
    }
    // The drop is the command's one write: a step after it can fail, and the
    // command prints its repeated headings once, whether its steps end or
    // fail.
    release::with_last_write_headings(|last| {
        drop_landed_members_in(
            fork,
            (opened, ledger, writes),
            // Nothing moved, so no member was left conflicted by a move.
            (release_name, destination, &[]),
            (bound, unchecked, last),
        )
    })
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
    asked: Asked<'_>,
) -> anyhow::Result<Option<RebaseDestination>> {
    match asked {
        Asked::Reference(explicit) => Ok(Some(RebaseDestination {
            onto: opened.resolve_commit(explicit)?,
            reference: explicit.to_owned(),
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
/// forge said before the fork's lock ([`merged_landings`]); the merge commits
/// are placed on the trunk as this repository holds it now.
fn merged_rebase_target(
    fork: &Fork<'_>,
    opened: &knives::jj::Repo,
    landings: Landings,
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
        for pull in &landed {
            let oid = pull.merge_commit.as_ref().map(|merge| merge.oid.clone());
            let number = pull.number;
            // Unrecorded, unresolvable and out-of-trunk merge commits are one fact
            // here: the local trunk does not carry that landing yet.
            match oid.and_then(|oid| opened.resolve_commit(&oid).ok()) {
                Some(commit) if opened.is_ancestor(&commit, &tip)? => placed.push((number, commit)),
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
            landed,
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

/// What the drop of landed members found and did ([`write_landed_drop`]).
enum LandedDrop {
    /// No landed member to drop: nothing is written.
    Nothing,
    /// The drop refused and wrote nothing ([`keep_the_target`]).
    Refused,
    /// The drop's write, made and published, whose event is still to be
    /// appended ([`finish_landed_drop`]).
    Written(Box<DroppedWrite>),
}

/// The drop's write, as [`finish_landed_drop`] records and reports it.
struct DroppedWrite {
    pending: PendingEdit,
    written: knives::jj::ReleaseWritten,
    /// How many parents the written release has.
    kept: usize,
}

/// A write the rebase command made and published, whose edit event is
/// appended only once every write the command records is made and
/// published ([`knives::ledger_retention::Publication`]), in the order made.
struct PendingEdit {
    /// The repository as the write read it: the event records the bookmarks
    /// on each parent from it ([`record_edit_event`]).
    opened: knives::jj::Repo,
    delta: String,
    created: knives::ids::CommitId,
    change: knives::ids::ChangeId,
    provenance: Vec<(String, knives::ids::CommitId)>,
    unions: Vec<knives::jj::UnionedFile>,
}

impl PendingEdit {
    /// Append the write's edit event of `release`, which ends with
    /// `unchecked` ([`release::unchecked_suffix`]).
    fn record(
        &self,
        fork: &Fork<'_>,
        (release, unchecked): (&str, &str),
        bound: Bound<'_>,
    ) -> anyhow::Result<()> {
        record_edit_event(
            fork,
            &self.opened,
            &EditRecord {
                release,
                delta: &self.delta,
                created: &self.created,
                change: &self.change,
                provenance: &self.provenance,
                unions: &self.unions,
                unchecked,
                loss_references: &[],
            },
            bound,
        )
    }
}

/// [`write_landed_drop`] over the repository as it is now, opened here,
/// after the rebase moved and re-described the release and before the
/// rebase's event is appended, so the ledger it reads does not hold that
/// event yet. The drop does not need it: the write before the move leaves
/// out every carrier and plain commit of the release ([`shed_stale_bases`]),
/// so the rebased release reads its members from its parents alone with or
/// without its event ([`read_release_in_hand`]), and it is the drop's source,
/// never one of the earlier writes the drop sweeps.
///
/// With no landed tip a parent of the release there is nothing to drop, so
/// the release's earlier writes are not read.
fn landed_drop_after_rebase(
    fork: &Fork<'_>,
    (release_name, destination): (&str, &RebaseDestination),
    last: &mut Option<release::ReportedWrite>,
) -> anyhow::Result<LandedDrop> {
    if destination.landed.is_empty() {
        return Ok(LandedDrop::Nothing);
    }
    let opened = knives::jj::Repo::open(&fork.checkout.path)?;
    let release_parents = opened.parent_commits(release_name)?;
    if !destination.landed.iter().any(|pull| {
        opened
            .local_bookmark_tip(&pull.head_ref_name)
            .is_some_and(|tip| release_parents.contains(&tip))
    }) {
        return Ok(LandedDrop::Nothing);
    }
    let (ledger, writes) = ledger_and_release_writes(fork, &opened, release_name)?;
    write_landed_drop(
        fork,
        (&opened, &ledger, &writes),
        (release_name, destination),
        last,
    )
}

/// The drop of landed members as a command's one write
/// ([`write_landed_drop`]), its event appended as soon as it is made
/// ([`finish_landed_drop`]).
fn drop_landed_members_in(
    fork: &Fork<'_>,
    (opened, ledger, writes): (&knives::jj::Repo, &[knives::ledger::Entry], &EarlierWrites),
    (release_name, destination, conflicted): (
        &str,
        &RebaseDestination,
        &[release::ConflictedMember],
    ),
    (bound, unchecked, last): (Bound<'_>, &str, &mut Option<release::ReportedWrite>),
) -> anyhow::Result<Exit> {
    let drop = write_landed_drop(
        fork,
        (opened, ledger, writes),
        (release_name, destination),
        last,
    )?;
    finish_landed_drop(
        fork,
        (release_name, drop),
        (bound, unchecked, conflicted),
        last.as_ref(),
    )
}

/// Write the drop of the members whose pull requests landed at or before
/// the rebase target; its event is left to [`finish_landed_drop`].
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
/// them ([`ReleaseReading::measured`]). `opened` is the repository as it is
/// now, `ledger` this repository's ledger, and `writes` the release's
/// earlier writes read from it. The write's commit is published before the
/// operation that moves the release to it is committed, so a refused push
/// moves nothing ([`knives::jj::JjError::Unpublished`]). The release it
/// writes is read through one opening as soon as the write is done
/// ([`release::ReportedWrite`]) and left in `last`, the command's last write,
/// so a step after the write that fails still leaves it there.
fn write_landed_drop(
    fork: &Fork<'_>,
    (opened, ledger, writes): (&knives::jj::Repo, &[knives::ledger::Entry], &EarlierWrites),
    (release_name, destination): (&str, &RebaseDestination),
    last: &mut Option<release::ReportedWrite>,
) -> anyhow::Result<LandedDrop> {
    let repo = &fork.name;
    let entry = fork.entry;
    let path = &fork.checkout.path;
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
        if knives::jj::carries_work_past(path, &destination.onto, &tip)? {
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
        return Ok(LandedDrop::Nothing);
    }
    let shown_release = inline_human_text(release_name);
    let Some((kept, delta)) = keep_the_target(
        (repo, &shown_release, destination),
        opened,
        parents,
        dropped,
    )?
    else {
        return Ok(LandedDrop::Refused);
    };
    if delta.is_empty() {
        return Ok(LandedDrop::Nothing);
    }
    let provenance = release::parent_sources(opened, entry, &entry.release_scheme(), &kept)?;
    let message = release::composition_message(release_name, &provenance, &delta);
    // The repository as the write reads it, whose bookmarks on each parent
    // the drop's event records.
    let read = knives::jj::Repo::open(path)?;
    let written = knives::jj::write_release(
        knives::jj::Writing::Now(path),
        &knives::jj::ReleaseWrite {
            source: Some(&release),
            parents: &kept,
            measured: reading.measured(),
            message: Some(&message),
            bookmark: Some(release_name),
            publish_remote: Some(entry.publish_remote()),
            earlier: writes.commits(),
            operation: &format!("knives: {release_name}: {delta}"),
            publication: Some(Publication::of(fork, Namespace::Edits)),
        },
    )?;
    *last = Some(release::ReportedWrite::read(path, written.commit.clone()));
    Ok(LandedDrop::Written(Box::new(DroppedWrite {
        pending: PendingEdit {
            opened: read,
            delta,
            created: written.commit.clone(),
            change: written.change.clone(),
            provenance,
            unions: written.unions.clone(),
        },
        written,
        kept: kept.len(),
    })))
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
    (bound, unchecked, conflicted): (Bound<'_>, &str, &[release::ConflictedMember]),
    last: Option<&release::ReportedWrite>,
) -> anyhow::Result<Exit> {
    let dropped = match drop {
        LandedDrop::Nothing => return Ok(members_exit(conflicted)),
        LandedDrop::Refused => return Ok(Exit::Incomplete),
        LandedDrop::Written(dropped) => dropped,
    };
    let repo = &fork.name;
    dropped
        .pending
        .record(fork, (release_name, unchecked), bound)?;
    // The delta names the forge's head branches; the ledger keeps it raw.
    println!(
        "{repo}: {} now has {} parent(s): {}",
        inline_human_text(release_name),
        dropped.kept,
        inline_human_text(&dropped.pending.delta)
    );
    report_replaced(repo, release_name, &dropped.written);
    println!(
        "{}",
        release::rebase_conflict_report(
            (repo, release_name),
            last.map_or(Ok(&[][..]), release::ReportedWrite::conflicts),
            &dropped.pending.unions,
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
}

/// Re-describe the rebased release so the recorded provenance names the
/// rewritten parents, writing in the same operation the union of each release
/// log the rebase left conflicted, and report what moved. The re-describe is
/// published before its operation is committed; its event is the caller's to
/// append once every write of the command is made and published. The release
/// it writes is read through one opening as soon as the write is done
/// ([`release::ReportedWrite`]) and left in `last`, the command's last write,
/// so a step after the write that fails still leaves it there; it gives that
/// write's commit, its reading, its event still to append, and the members
/// the move left conflicted ([`conflicted_moved_members`]), which its report
/// names.
fn report_rebased_release<'w>(
    fork: &Fork<'_>,
    rebased: RebasedRelease<'_>,
    last: &'w mut Option<release::ReportedWrite>,
) -> anyhow::Result<(
    knives::ids::CommitId,
    &'w release::ReportedWrite,
    PendingEdit,
    Vec<release::ConflictedMember>,
)> {
    let repo = &fork.name;
    let entry = fork.entry;
    let path = &fork.checkout.path;
    let reopened = knives::jj::Repo::open(path)?;
    let created = reopened.resolve_commit(rebased.name)?;
    let new_parents = reopened.parent_commits(rebased.name)?;
    let provenance =
        release::parent_sources(&reopened, entry, &entry.release_scheme(), &new_parents)?;
    let conflicted = conflicted_moved_members(&reopened, &provenance, rebased.members)?;
    let delta = format!("rebased onto {}", rebased.reference);
    let message = release::composition_message(rebased.name, &provenance, &delta);
    // The re-describe is the write the rebase records: it is published
    // before its operation is committed, and a refusal puts the rebase back
    // ([`put_back_if_unpublished`]).
    let (described, described_unions) = knives::jj::describe_release(
        knives::jj::Writing::Now(path),
        (&created, rebased.before),
        (
            &message,
            &format!("knives: {}: record rebased provenance", rebased.name),
        ),
        Some(Publication::of(fork, Namespace::Edits)),
    )?;
    let written = &*last.insert(release::ReportedWrite::read(path, described.clone()));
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
    let change = reopened.change_id_of(created.as_str())?;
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
    let pending = PendingEdit {
        opened: reopened,
        delta,
        created: described.clone(),
        change,
        provenance,
        unions,
    };
    Ok((described, written, pending, conflicted))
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
