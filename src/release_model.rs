//! Release-domain rules shared by command verbs and reports.
//!
//! This module owns facts about release names, recorded cuts, and consumer pins.
//! Commands gather their I/O and render their answers around these rules.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use crate::config::{RepoEntry, Role};
use crate::detect::{BookmarkTips, Finding, FindingKind, Subject};
use crate::ids::{
    BookmarkRef, BranchName, CommitId, ReleaseScheme, RemoteName, is_our_release, is_release_name,
};
use crate::jj::{self, Repo};
use crate::ledger::{Entry, FixFile, Kind, RecordedParent};
use crate::pins::{Pin, scan};
/// Scan evidence for one consumer's fetched pin texts.
#[derive(Debug, Default, Clone)]
pub struct ConsumerScan {
    pub pins: Vec<Pin>,
    pub notes: Vec<String>,
    pub problems: Vec<String>,
}

impl ConsumerScan {
    pub fn extend(&mut self, other: Self) {
        self.pins.extend(other.pins);
        self.notes.extend(other.notes);
        self.problems.extend(other.problems);
    }
}

/// Classify already-fetched consumer pin texts for one repository's release scheme.
///
/// The caller owns where texts came from (a forge, cache, checkout ref, or working
/// copy); this release-domain function only parses and scopes their pin evidence.
pub fn scan_consumer_texts<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
    slug: Option<&str>,
    scheme: &ReleaseScheme,
) -> ConsumerScan {
    let mut result = ConsumerScan::default();
    let scope = ConsumerPinScope { slug, scheme };
    extend_scanned_texts(&mut result, files, &scope);
    result
}

struct ConsumerPinScope<'a> {
    slug: Option<&'a str>,
    scheme: &'a ReleaseScheme,
}

fn extend_scanned_texts<'a>(
    result: &mut ConsumerScan,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
    scope: &ConsumerPinScope<'_>,
) {
    for (file, text) in files {
        let parsed = scan(file, text, scope.scheme);
        result.pins.extend(
            parsed
                .pins
                .into_iter()
                .filter(|pin| scope.slug.is_none_or(|slug| pin.source.contains(slug))),
        );
        result.problems.extend(
            parsed
                .problems
                .into_iter()
                .filter(|problem| scope.slug.is_none_or(|slug| problem.source.contains(slug)))
                .map(|problem| problem.to_string()),
        );
    }
}

/// The repository's name as it appears in a dependency line, e.g. `sandbox-runner`.
pub fn repo_slug(entry: &RepoEntry) -> Option<String> {
    crate::remote_url::repository_name(entry.remote(Role::Origin)).map(str::to_owned)
}

/// The release the next cut carries: the local composition in hand, preferred
/// over the publish remote so unpushed release edits remain part of the cut.
pub fn previous_release_for_cut(
    entry: &RepoEntry,
    tips: &BookmarkTips,
) -> Option<(BookmarkRef, CommitId)> {
    let scheme = entry.release_scheme();
    newest_release(tips, &scheme, entry.publish_remote())
}

/// The release a record of `name`, a release cut outside knives, follows:
/// [`previous_release_for_cut`] among every release of the series but
/// `name`, whose own refs name the commit recorded.
pub fn previous_release_for_record(
    entry: &RepoEntry,
    tips: &BookmarkTips,
    name: &str,
) -> Option<(BookmarkRef, CommitId)> {
    let scheme = entry.release_scheme();
    newest_release_but(tips, (&scheme, entry.publish_remote()), Some(name))
}

/// The release `name` replaced.
///
/// It is the newest release of the series whose name sorts strictly before
/// `name` in the series' one order ([`ReleaseScheme::cut_key`]). A later
/// release is never one `name` replaced, and `name` with no key, or a fixed
/// branch, replaced none here.
pub fn release_replaced_by(
    entry: &RepoEntry,
    tips: &BookmarkTips,
    name: &str,
) -> Option<(BookmarkRef, CommitId)> {
    let scheme = entry.release_scheme();
    let key = scheme.cut_key(name)?;
    tips.iter()
        .filter(|(reference, _)| is_our_release(reference, &scheme, entry.publish_remote()))
        .filter_map(|(reference, commit)| {
            scheme
                .cut_key(reference.branch().as_str())
                .filter(|other| *other < key)
                .map(|other| (other, reference, commit))
        })
        .max_by_key(|(other, reference, _)| (*other, u8::from(reference.is_local())))
        .map(|(_, reference, commit)| (reference.clone(), commit.clone()))
}

/// Every locally held, non-release, non-trunk branch and its current tip.
pub fn carried_branches(
    repo: &Repo,
    trunk: &str,
    scheme: &ReleaseScheme,
) -> anyhow::Result<Vec<(String, CommitId)>> {
    Ok(carried_from_tips(&repo.bookmark_tips()?, trunk, scheme))
}

/// Every locally held, non-release, non-trunk branch and its current tip.
pub fn carried_from_tips(
    tips: &BookmarkTips,
    trunk: &str,
    scheme: &ReleaseScheme,
) -> Vec<(String, CommitId)> {
    tips.iter()
        .filter_map(|(reference, commit)| match reference {
            BookmarkRef::Local(branch)
                if !is_release_name(branch, scheme) && branch.as_str() != trunk =>
            {
                Some((branch.to_string(), commit.clone()))
            }
            BookmarkRef::Local(_) | BookmarkRef::Remote { .. } => None,
        })
        .collect()
}

/// Which series a branch belongs to, among an entry's series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeriesFit {
    /// The series this command acts on.
    Selected,
    /// Another series, named as a person reads it ([`RepoEntry::series_label`]).
    Other(String),
    /// No series: why, for the refusal.
    None(String),
}

/// The series a branch tip belongs to: the one whose base it forks from latest.
///
/// A branch of series 9.2 forks from that series' base (say `v9.2+ours`) at
/// or after that base's tip, and from the default trunk only where the two
/// bases split, so its fork point with 9.2's base descends from its fork point
/// with every other base. A tip whose fork points tie or criss-cross fits no
/// series: composing it into one would carry whichever base it really stands
/// on into the other.
///
/// Every series' base takes part. A base that does not resolve, or that has no
/// single fork point with the tip, fits the tip to no series: deciding among
/// the remaining bases would assign the branch by elimination, and a 9.2
/// branch whose base was not fetched would then fit the default series. A
/// base that is an ancestor of another base ties for every branch forked at
/// or below it, so such branches fit no series either.
pub fn series_fit(
    repo: &Repo,
    entry: &RepoEntry,
    tip: &CommitId,
) -> Result<SeriesFit, jj::JjError> {
    let mut points: Vec<(Option<String>, String, CommitId)> = Vec::new();
    let mut unplaced = Vec::new();
    for series in entry.all_series() {
        let base = series.trunk_ref();
        let Ok(base_tip) = repo.resolve_commit(&base) else {
            unplaced.push(format!("{base} does not resolve"));
            continue;
        };
        let Some(point) = repo.common_ancestor(std::slice::from_ref(tip), &base_tip)? else {
            unplaced.push(format!("it has no single fork point with {base}"));
            continue;
        };
        let name = series.selected_series.as_ref().map(ToString::to_string);
        points.push((name, series.series_label(), point));
    }
    if !unplaced.is_empty() {
        return Ok(SeriesFit::None(unplaced.join("; ")));
    }
    let mut latest = None;
    for (index, candidate) in points.iter().enumerate() {
        let mut above_every_other = true;
        for (other_index, other) in points.iter().enumerate() {
            if other_index != index
                && (other.2 == candidate.2 || !repo.is_ancestor(&other.2, &candidate.2)?)
            {
                above_every_other = false;
                break;
            }
        }
        if above_every_other {
            latest = Some(candidate);
            break;
        }
    }
    let Some((name, label, _)) = latest else {
        return Ok(SeriesFit::None(format!(
            "it does not fork from one series' base later than from every other ({})",
            points
                .iter()
                .map(|(_, label, point)| format!("{label} at {}", point.short()))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    };
    let selected = entry.selected_series.as_ref().map(ToString::to_string);
    Ok(if *name == selected {
        SeriesFit::Selected
    } else {
        SeriesFit::Other(label.clone())
    })
}

/// Every declared base of an entry with named series that does not resolve in
/// `repo`, as `<base>@<remote>`. Empty for an entry without named series.
///
/// Membership needs every base: with one missing, its series' branches would
/// fit whichever series is left, so every release verb refuses until it is
/// fetched or the registry names the remote it lives on.
pub fn unresolved_bases(repo: &Repo, entry: &RepoEntry) -> Vec<String> {
    if entry.series.is_empty() {
        return Vec::new();
    }
    entry
        .all_series()
        .iter()
        .map(RepoEntry::trunk_ref)
        .filter(|base| repo.resolve_commit(base).is_err())
        .collect()
}

/// A series' member branches, and a line for each that fits no series.
pub type SeriesMembers = (Vec<(String, CommitId)>, Vec<String>);

/// The branches of `carried` that belong to the selected series.
///
/// Each branch that fits no series yields a line saying why. Another series'
/// branches are left out silently: they are that series' members, and so is
/// every series' base, which members fork from and never are. An entry
/// without named series keeps every branch, so nothing changes for it.
pub fn series_members(
    repo: &Repo,
    entry: &RepoEntry,
    carried: Vec<(String, CommitId)>,
) -> Result<SeriesMembers, jj::JjError> {
    if entry.series.is_empty() {
        return Ok((carried, Vec::new()));
    }
    let bases = entry.bases();
    let mut members = Vec::new();
    let mut unfit = Vec::new();
    for (branch, tip) in carried {
        if bases.contains(&branch.as_str()) {
            continue;
        }
        match series_fit(repo, entry, &tip)? {
            SeriesFit::Selected => members.push((branch, tip)),
            SeriesFit::Other(_) => {}
            SeriesFit::None(why) => {
                unfit.push(format!("{branch} belongs to no release series: {why}"));
            }
        }
    }
    Ok((members, unfit))
}

/// Every position the trunk is known at: the upstream view first, then our
/// fork's, then the local bookmark. Deduplicated, in that order.
///
/// One trunk set for every rule that asks "does the trunk already have this":
/// a member landed upstream, a merge the branch pulled from the trunk, a
/// history measured past the trunk. Measuring past one view alone charged a
/// branch with upstream's own merges whenever the local view of upstream was
/// behind the branch's base, and left the plan and `advance` disagreeing about
/// a parent only the local trunk reached.
pub fn trunk_positions(repo: &Repo, entry: &RepoEntry) -> Result<Vec<CommitId>, jj::JjError> {
    Ok(trunk_positions_in(&repo.bookmark_tips()?, entry))
}

/// [`trunk_positions`], read from `tips`, every bookmark the caller already
/// listed.
pub fn trunk_positions_in(tips: &BookmarkTips, entry: &RepoEntry) -> Vec<CommitId> {
    let trunk = BranchName::new(entry.trunk());
    let views = [
        BookmarkRef::Remote {
            branch: trunk.clone(),
            remote: RemoteName::new(Role::Upstream.to_string()),
        },
        BookmarkRef::Remote {
            branch: trunk.clone(),
            remote: RemoteName::new(Role::Origin.to_string()),
        },
        BookmarkRef::Local(trunk),
    ];
    let mut positions: Vec<CommitId> = Vec::with_capacity(views.len());
    for commit in views.iter().filter_map(|view| tips.get(view)) {
        if !positions.contains(commit) {
            positions.push(commit.clone());
        }
    }
    positions
}

/// The newest release under the configured scheme and publish remote.
///
/// A dated series reads [`ReleaseScheme::cut_key`], the one order of its
/// cuts: a name the series owns but the order cannot read, such as
/// `release/9.2/foo`, has no key and is never the newest.
pub fn newest_release(
    tips: &BookmarkTips,
    scheme: &ReleaseScheme,
    publish_remote: &str,
) -> Option<(BookmarkRef, CommitId)> {
    newest_release_but(tips, (scheme, publish_remote), None)
}

/// [`newest_release`] among every release but `except`.
fn newest_release_but(
    tips: &BookmarkTips,
    (scheme, publish_remote): (&ReleaseScheme, &str),
    except: Option<&str>,
) -> Option<(BookmarkRef, CommitId)> {
    let ours = |reference: &BookmarkRef| {
        except != Some(reference.branch().as_str())
            && is_our_release(reference, scheme, publish_remote)
    };
    match scheme {
        ReleaseScheme::Dated | ReleaseScheme::Series(_) => tips
            .iter()
            .filter(|(reference, _)| ours(reference))
            .filter_map(|(reference, commit)| {
                scheme
                    .cut_key(reference.branch().as_str())
                    .map(|key| (key, reference, commit))
            })
            .max_by_key(|(key, reference, _)| (*key, u8::from(reference.is_local())))
            .map(|(_, reference, commit)| (reference.clone(), commit.clone())),
        ReleaseScheme::Fixed(_) => tips
            .iter()
            .filter(|(reference, _)| ours(reference))
            .max_by_key(|(reference, _)| u8::from(reference.is_local()))
            .map(|(reference, commit)| (reference.clone(), commit.clone())),
    }
}

/// Every commit one of our release refs names, with each ref naming it as a
/// line prints it (`release/2026-08-04@origin`).
///
/// Local refs and refs on the publish remote count; `origin` release-shaped
/// refs in a split-release repository and upstream's own cuts do not, the same
/// trust boundary [`is_our_release`] draws everywhere else.
pub fn release_refs_by_commit(
    tips: &BookmarkTips,
    scheme: &ReleaseScheme,
    publish_remote: &str,
) -> BTreeMap<CommitId, Vec<String>> {
    let mut by_commit: BTreeMap<CommitId, Vec<String>> = BTreeMap::new();
    for (reference, commit) in tips {
        if is_our_release(reference, scheme, publish_remote) {
            by_commit
                .entry(commit.clone())
                .or_default()
                .push(reference.to_string());
        }
    }
    by_commit
}

/// Every commit a release of any series of `entry` names, with the names a
/// finding prints.
///
/// Each series' release refs name their commits ([`release_refs_by_commit`]
/// of its scheme and publish remote).
pub fn releases_of_every_series(
    tips: &BookmarkTips,
    entry: &RepoEntry,
) -> BTreeMap<CommitId, Vec<String>> {
    let mut by_commit: BTreeMap<CommitId, Vec<String>> = BTreeMap::new();
    for series in entry.all_series() {
        let scheme = series.release_scheme();
        for (commit, names) in release_refs_by_commit(tips, &scheme, series.publish_remote()) {
            by_commit.entry(commit).or_default().extend(names);
        }
    }
    by_commit
}

/// What every stacked-history check in one run shares: the repository, the
/// trunk positions to measure past, which commits a release names, and what
/// the release already carries.
#[derive(Clone, Copy)]
pub struct StackedHistoryContext<'a> {
    pub repo: &'a Repo,
    /// Every known trunk position ([`trunk_positions`]): a merge counts only
    /// when it joins lines none of them reaches.
    pub trunks: &'a [CommitId],
    /// Which commits a release names, with the names a finding prints: our
    /// release refs ([`release_refs_by_commit`]), or those of every series
    /// ([`releases_of_every_series`]).
    pub releases: &'a BTreeMap<CommitId, Vec<String>>,
    /// Commits whose history the release already carries: for an edit and
    /// the plan's note on a local branch, every member of the release in
    /// hand ([`read_release_in_hand`]), its member parents and the members
    /// its record keeps through its carrier, less any the branch replaces;
    /// the other members for a member of it. Empty where a branch stands
    /// alone (a first cut, a pull request).
    pub carried: &'a [CommitId],
    /// Change ids of the commits the ledger records knives writing under a
    /// release name ([`recorded_release_changes`]): an earlier write no ref
    /// names any more is still a release cut. Read only with `carried`.
    pub written: &'a BTreeSet<crate::ids::ChangeId>,
    /// The member the branch would replace, left out of `carried` for the
    /// merge measure and counted when the commits the branch brings are
    /// listed, so the list holds only what the release would gain.
    pub replaced: Option<&'a CommitId>,
    /// The release in hand, for an edit and the plan's note on a local
    /// branch: an `advance` of one of its members to a tip built on that
    /// member is read past what this commit holds ([`carries_member_line`]).
    /// `None` where a branch stands alone.
    pub release: Option<&'a CommitId>,
}

/// Change ids of every commit the ledger records knives writing under one of
/// `scheme`'s release names (cut and edit events), as far as this repository
/// holds them; a rewrite keeps its change id.
pub fn recorded_release_changes(
    repo: &Repo,
    entries: &[Entry],
    scheme: &ReleaseScheme,
) -> BTreeSet<crate::ids::ChangeId> {
    recorded_release_names(entries, scheme)
        .into_iter()
        .flat_map(|name| recorded_writes(entries, name))
        .filter_map(|write| repo.change_id_of(write.commit.as_str()).ok())
        .collect()
}

/// Every release name of `scheme` that the ledger records a cut or edit of,
/// read in one pass over `entries`.
pub fn recorded_release_names<'a>(
    entries: &'a [Entry],
    scheme: &ReleaseScheme,
) -> BTreeSet<&'a str> {
    entries
        .iter()
        .filter_map(|event| {
            let subject = event
                .subject
                .as_deref()
                .filter(|subject| scheme.owns(subject))?;
            recorded_write_events(std::slice::from_ref(event), subject)
                .next()
                .map(|_| subject)
        })
        .collect()
}

impl std::fmt::Debug for StackedHistoryContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StackedHistoryContext")
            .field("trunks", &self.trunks)
            .field("releases", &self.releases.len())
            .field("carried", &self.carried)
            .finish_non_exhaustive()
    }
}

/// How a branch's history past the trunk stands for membership.
#[derive(Debug)]
pub enum MemberHistory {
    /// No merge past the trunk.
    Linear,
    /// Merges past the trunk, none of them a release cut, each joining only
    /// lines `carried` already has: everything the branch brings is a single
    /// line of its own. The merges, and how many commits the branch brings.
    CarriedMerges { merges: Vec<CommitId>, own: usize },
    /// Release cuts past the trunk, each of which `carried` already has, and
    /// past what `carried` has no merge that joins two lines: the branch
    /// landed its own line on releases the release is built on. How many
    /// release cuts its history holds, and how many commits the branch brings.
    Landed { releases: usize, own: usize },
    /// Merges that carry more than the branch's own work.
    Stacked(Finding),
}

/// Whether a branch's history past the upstream trunk carries merge commits.
///
/// A member of a flat release is a feature branch: forked from the trunk,
/// linear past it. A merge in that range — a release cut, most often — means the
/// branch carries every parent of that merge as its own content. A cut built
/// from such a member is not flat however many direct parents it has, and a
/// pull request opened from it asks the maintainer to review the whole fork,
/// which is how one branch became an upstream pull request carrying a previous
/// cut's whole composition.
///
/// `None` when the history is linear, when every merge joins only lines the
/// release already carries, or when the branch lands on release cuts the
/// release already carries ([`member_history`]). The finding names the merges
/// and, for each that a release names ([`StackedHistoryContext::releases`]),
/// which release it is. A merge no release names may be upstream's own,
/// visible only because every local view of the trunk is behind the branch's
/// base; the finding says so, since the local repository cannot exclude it
/// without fetching.
pub fn stacked_history(
    context: StackedHistoryContext<'_>,
    branch: &str,
    tip: &CommitId,
) -> Result<Option<Finding>, jj::JjError> {
    Ok(match member_history(context, branch, tip)? {
        MemberHistory::Stacked(finding) => Some(finding),
        MemberHistory::Linear
        | MemberHistory::CarriedMerges { .. }
        | MemberHistory::Landed { .. } => None,
    })
}

/// How `tip`'s history past the trunk stands against what the release carries.
///
/// A merge whose side parents (every parent after the first) the release
/// already carries — a branch built on members of the release, one that
/// merged them to integrate — brings no content but the branch's own line:
/// `git rev-list <tip> ^<release>` lists that line alone. That is
/// [`MemberHistory::CarriedMerges`]. A merge one of our release refs names, or
/// one the ledger records knives writing, is a release cut, never a member's
/// own merge. A branch landed on a release holds that release's cut in its
/// history by construction, so where the release's other members carry each
/// release cut the branch holds, it is measured past what they carry
/// ([`landed_history`]); a branch whose tip is a release cut is never
/// measured so. A release cut no other member carries, and a merge
/// whose side parent the release lacks, carry those lines in: both are
/// [`MemberHistory::Stacked`], and when the release carries anything the
/// finding lists every commit the branch would bring.
pub fn member_history(
    context: StackedHistoryContext<'_>,
    branch: &str,
    tip: &CommitId,
) -> Result<MemberHistory, jj::JjError> {
    let merge_commits = context.repo.merge_commits_between(context.trunks, tip)?;
    let merges: Vec<CommitId> = merge_commits
        .iter()
        .filter(|(_, joins)| *joins)
        .map(|(merge, _)| merge.clone())
        .collect();
    if merges.is_empty() {
        return Ok(MemberHistory::Linear);
    }
    // Release cuts among every merge past the trunk, a cut that upstream has
    // taken a member of among them; the finding names those of `merges`.
    let mut releases: Vec<&CommitId> = Vec::new();
    let mut named: Vec<String> = Vec::new();
    for (merge, joins) in &merge_commits {
        if let Some(names) = context.releases.get(merge) {
            releases.push(merge);
            if *joins {
                named.push(format!("{} ({})", names.join(", "), merge.short()));
            }
        }
    }
    if !context.carried.is_empty() {
        for (merge, joins) in merge_commits
            .iter()
            .filter(|(merge, _)| !context.releases.contains_key(merge))
        {
            if context
                .written
                .contains(&context.repo.change_id_of(merge.as_str())?)
            {
                releases.push(merge);
                if *joins {
                    named.push(format!(
                        "an earlier release write the ledger records ({})",
                        merge.short()
                    ));
                }
            }
        }
    }
    let mut bases: Vec<CommitId> = context.trunks.to_vec();
    bases.extend(context.carried.iter().cloned());
    // A branch whose tip is itself a release cut is never a landing: the
    // other members carrying it would vouch for the cut as the cut vouches
    // for them, and a release misread as a member would read flat.
    if !releases.is_empty()
        && !context.carried.is_empty()
        && !releases.contains(&tip)
        && let Some(landed) = landed_history(context, &bases, &releases, (branch, tip))?
    {
        return Ok(landed);
    }
    let (uncarried, brought) = if named.is_empty() && !context.carried.is_empty() {
        let uncarried = context.repo.merges_with_side_lines(&bases, tip)?;
        let mut brought_bases = bases.clone();
        brought_bases.extend(context.replaced.cloned());
        let brought = context.repo.commit_ids_between(&brought_bases, tip)?;
        if uncarried.is_empty() {
            return Ok(MemberHistory::CarriedMerges {
                merges,
                own: brought.len(),
            });
        }
        (uncarried, Some(brought))
    } else {
        (merges, None)
    };
    let releases_text = if named.is_empty() {
        "; if the branch forked from a newer upstream than the local trunk views, those \
         are upstream's own merges and `knives sync` fetches them"
            .to_owned()
    } else {
        format!("; releases in that history: {}", named.join("; "))
    };
    let brought_text = brought.map_or_else(String::new, |brought| {
        let listed: Vec<&str> = brought.iter().map(CommitId::short).collect();
        format!(
            "; it brings {} commit(s) the release does not carry: {}",
            brought.len(),
            listed.join(", ")
        )
    });
    Ok(MemberHistory::Stacked(Finding::new(
        FindingKind::StackedHistory,
        Subject::Branch(BranchName::new(branch)),
        format!(
            "branch {branch}'s history past the trunk carries {} merge commit(s), \
             so it carries everything those merges carried{releases_text}{brought_text}",
            uncarried.len()
        ),
    )))
}

/// [`member_history`] of a branch whose history holds the release cuts
/// `releases`, measured past `bases` (the trunk positions and `carried`);
/// `None` where one of those cuts lies past them, which `carried` lacks.
///
/// A fork lands a branch on its release as one merge of the release and the
/// branch's own line, so a release built of landings holds the cut each one
/// lands on through the others. Such a member brings nothing of the cut, nor
/// of anything else the other members carry: what it brings lies past them.
/// There a merge with one parent past them lands that one line on what they
/// carry, whichever parent it is, and on whatever commit they carry, the
/// release cut or a later one: [`MemberHistory::Landed`]. A merge that joins
/// two or more lines past them, as a member built on another member's
/// landing that the release does not carry, carries a line none of them
/// has: [`MemberHistory::Stacked`], naming those merges and listing every
/// commit the branch would bring.
fn landed_history(
    context: StackedHistoryContext<'_>,
    bases: &[CommitId],
    releases: &[&CommitId],
    (branch, tip): (&str, &CommitId),
) -> Result<Option<MemberHistory>, jj::JjError> {
    let repo = context.repo;
    let past = repo.commit_ids_between(bases, tip)?;
    let lies_past = {
        let past_set: HashSet<&CommitId> = past.iter().collect();
        releases.iter().any(|release| past_set.contains(release))
    };
    if lies_past {
        return Ok(None);
    }
    let joins = repo.merges_between(bases, tip)?;
    let brought = match context.replaced {
        Some(replaced) => {
            let mut brought_bases = bases.to_vec();
            brought_bases.push(replaced.clone());
            repo.commit_ids_between(&brought_bases, tip)?
        }
        None => past,
    };
    if joins.is_empty() {
        return Ok(Some(MemberHistory::Landed {
            releases: releases.len(),
            own: brought.len(),
        }));
    }
    let merges: Vec<&str> = joins.iter().map(CommitId::short).collect();
    let listed: Vec<&str> = brought.iter().map(CommitId::short).collect();
    Ok(Some(MemberHistory::Stacked(Finding::new(
        FindingKind::StackedHistory,
        Subject::Branch(BranchName::new(branch)),
        format!(
            "branch {branch}'s history holds {} release cut(s) the other members already \
             carry, and past them {} merge commit(s) joining lines none of them has ({}), so \
             it carries everything those merges carried; it brings {} commit(s) the release \
             does not carry: {}",
            releases.len(),
            joins.len(),
            merges.join(", "),
            listed.len(),
            listed.join(", ")
        ),
    ))))
}

/// How a branch tip stands to one released parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    /// The parent is the tip: the member is at its branch tip.
    AtTip,
    /// The tip is a later state of the member: the parent is in its history, or
    /// the parent's change is on the branch under a new commit id.
    Succeeds,
    /// The trunk already reaches the parent. Either the member landed upstream
    /// by merge commit or a legacy cut carried the base as a parent; every
    /// branch forked from the trunk since descends from it, so ancestry says
    /// nothing about which branch was the member. Only the record can.
    Landed,
    Unrelated,
}

/// Whether any trunk position already reaches `commit`.
///
/// One answer for every verb: a commit the trunk reaches is a base, never a
/// member. Taken as a parent — by `include`, or by `advance` moving a member
/// onto a tip the trunk has — it makes the shape a legacy cut has, and
/// [`shared_base`](crate::commands::release::shared_base) then measures every
/// other member from it; the next rebase retires it as redundant. A rebase onto
/// a trunk that has it is the way in.
pub fn trunk_reaches(
    repo: &Repo,
    trunks: &[CommitId],
    commit: &CommitId,
) -> Result<bool, jj::JjError> {
    repo.reached_by(commit, trunks)
}

/// A branch tip's own changes, computed once so every released parent can be
/// tested against it without walking the branch again.
///
/// Two ways for a tip to be a later state of a member. Ancestry: the branch
/// grew and the parent is still in its history. Change identity: the branch
/// was rebased — onto a newer upstream trunk, typically, because a maintainer
/// asked — so the parent commit is hidden and no longer an ancestor, but the
/// change it carried is still on the branch under a new commit id. Ancestry
/// alone called every rebased branch a stranger to its own release: `advance`
/// refused it, `include` would have carried it twice, and agents answered by
/// keeping a second copy of every pull request branch on the old base for the
/// release to carry. One branch is the member and the pull request; this is
/// what lets it move.
#[derive(Debug)]
pub struct MemberSuccession<'a> {
    repo: &'a Repo,
    trunks: &'a [CommitId],
    tip: &'a CommitId,
    /// The tip's change ids past each trunk position: commits the trunk already
    /// has are not the branch's own.
    own_changes: Vec<BTreeSet<crate::ids::ChangeId>>,
}

impl<'a> MemberSuccession<'a> {
    pub fn of(
        repo: &'a Repo,
        trunks: &'a [CommitId],
        tip: &'a CommitId,
    ) -> Result<Self, jj::JjError> {
        let own_changes = trunks
            .iter()
            .map(|trunk| repo.change_ids_between(trunk, tip))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            repo,
            trunks,
            tip,
            own_changes,
        })
    }

    /// How the tip stands to the member whose released parent is `parent`.
    ///
    /// The trunk is asked first: a parent it reaches is [`Relation::Landed`]
    /// whatever the tip's ancestry says, because every branch forked from the
    /// trunk since descends from it. `knives release rebase` is what retires a
    /// landed member; a landed branch that kept growing is found through the
    /// record the cut or edit wrote under its name.
    pub fn relation(&self, parent: &CommitId) -> Result<Relation, jj::JjError> {
        if parent == self.tip {
            return Ok(Relation::AtTip);
        }
        if trunk_reaches(self.repo, self.trunks, parent)? {
            return Ok(Relation::Landed);
        }
        if self.repo.is_ancestor(parent, self.tip)? {
            return Ok(Relation::Succeeds);
        }
        if self.own_changes.is_empty() {
            return Ok(Relation::Unrelated);
        }
        let parent_change = self.repo.change_id_of(parent.as_str())?;
        Ok(
            if self
                .own_changes
                .iter()
                .any(|changes| changes.contains(&parent_change))
            {
                Relation::Succeeds
            } else {
                Relation::Unrelated
            },
        )
    }

    /// Whether the trunk already has the tip itself: the whole branch, merged by
    /// merge commit. A release cut on an older base does not have it, and no
    /// verb should take it as a member — see [`trunk_reaches`].
    pub fn tip_landed(&self) -> Result<bool, jj::JjError> {
        trunk_reaches(self.repo, self.trunks, self.tip)
    }

    /// Whether the tip is a later state of the member whose released parent is
    /// `parent`.
    pub fn succeeds(&self, parent: &CommitId) -> Result<bool, jj::JjError> {
        Ok(self.relation(parent)? == Relation::Succeeds)
    }

    /// Those of `parents` the tip succeeds, in the order given. Several means the
    /// branch's history joins several members' — ambiguous for any verb that
    /// moves one.
    pub fn succeeded_among<'p>(
        &self,
        parents: impl IntoIterator<Item = &'p CommitId>,
    ) -> Result<Vec<CommitId>, jj::JjError> {
        let mut succeeded = Vec::new();
        for parent in parents {
            if self.succeeds(parent)? {
                succeeded.push(parent.clone());
            }
        }
        Ok(succeeded)
    }
}

/// What ties a branch to the release parents it continues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberEvidence {
    /// Ancestry or change id: the branch grew, or was rebased by jj.
    Succession,
    /// Only the cut or edit record that named the branch at that parent: it was
    /// rebased outside jj, and nothing in the repository ties them.
    Record,
    /// The record names the branch at a parent the trunk now reaches: the member
    /// landed upstream, and the branch kept going.
    LandedRecord,
}

/// Which of a release's parents a branch continues, and by what evidence.
/// `parents` empty means the branch is not a member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberLookup {
    pub parents: Vec<CommitId>,
    pub evidence: MemberEvidence,
}

impl MemberLookup {
    pub const fn is_member(&self) -> bool {
        !self.parents.is_empty()
    }
}

/// The release parents `branch`, at `succession`'s tip, continues among `parents`.
///
/// Succession answers first; the last recorded parent set answers for a branch
/// rebased outside jj or landed upstream, where the repository itself no longer
/// can.
pub fn member_parents(
    succession: &MemberSuccession<'_>,
    parents: &[CommitId],
    recorded: &[RecordedParent],
    branch: &str,
) -> Result<MemberLookup, jj::JjError> {
    let succeeded = succession.succeeded_among(parents)?;
    if !succeeded.is_empty() {
        return Ok(MemberLookup {
            parents: succeeded,
            evidence: MemberEvidence::Succession,
        });
    }
    let named = recorded
        .iter()
        .filter(|parent| parent.branches.iter().any(|name| name == branch))
        .find_map(|parent| {
            parents
                .iter()
                .find(|current| current.as_str() == parent.commit)
        });
    let Some(named) = named else {
        return Ok(MemberLookup {
            parents: Vec::new(),
            evidence: MemberEvidence::Record,
        });
    };
    let evidence = if succession.relation(named)? == Relation::Landed {
        MemberEvidence::LandedRecord
    } else {
        MemberEvidence::Record
    };
    Ok(MemberLookup {
        parents: vec![named.clone()],
        evidence,
    })
}

/// Every maintained branch's succession, computed once so each released parent
/// can be asked where its branch has gone without walking the branches again.
///
/// "Carries no bookmark" is a poor report of a stale parent. The useful answer
/// is which branch that commit belonged to and where it moved, and after a
/// `jj rebase` only the change id still says so. Release names and the trunk
/// are not candidates; `branches` is the caller's list of maintained branches.
#[derive(Debug)]
pub struct BranchSuccessions<'a> {
    branches: Vec<(&'a str, &'a CommitId, MemberSuccession<'a>)>,
}

impl<'a> BranchSuccessions<'a> {
    pub fn of(
        repo: &'a Repo,
        trunks: &'a [CommitId],
        branches: &'a [(String, CommitId)],
    ) -> Result<Self, jj::JjError> {
        let branches = branches
            .iter()
            .map(|(branch, tip)| {
                MemberSuccession::of(repo, trunks, tip)
                    .map(|succession| (branch.as_str(), tip, succession))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { branches })
    }

    /// The branches whose tip is a later state of the member released as
    /// `parent`.
    pub fn successors_of(&self, parent: &CommitId) -> Result<Vec<(String, CommitId)>, jj::JjError> {
        let mut found = Vec::new();
        for (branch, tip, succession) in &self.branches {
            if succession.succeeds(parent)? {
                found.push(((*branch).to_owned(), (*tip).clone()));
            }
        }
        Ok(found)
    }
}

/// Detect release names that refer to different trees in trusted refs.
pub fn double_cut_findings(
    repo_path: &Path,
    tips: &BookmarkTips,
    scheme: &ReleaseScheme,
    publish_remote: &str,
) -> anyhow::Result<(Vec<Finding>, Vec<String>)> {
    let disagreements =
        crate::detect::double_cut::same_name_disagreements(tips, scheme, publish_remote);
    if disagreements.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let mut findings = Vec::new();
    let mut notes = Vec::new();
    for (name, references) in disagreements {
        let mut commits: BTreeSet<CommitId> =
            references.into_iter().map(|(_, commit)| commit).collect();
        let Some(first) = commits.pop_first() else {
            anyhow::bail!("double-cut disagreement for {name} named no commits");
        };
        let mut changed = BTreeSet::new();
        let mut different = None;
        for other in commits {
            let files = jj::changed_files_between(repo_path, first.as_str(), other.as_str())?;
            if !files.is_empty() && different.is_none() {
                different = Some(other);
            }
            changed.extend(files);
        }
        if changed.is_empty() {
            notes.push(format!(
                "{name} names two commits with identical trees (a rebuilt cut)"
            ));
        } else if let Some(different) = different {
            findings.push(Finding::new(
                FindingKind::DoubleCut,
                Subject::Branch(name.clone()),
                format!(
                    "{name} names both {} and {}, and their trees differ ({} files)",
                    first.short(),
                    different.short(),
                    changed.len()
                ),
            ));
        } else {
            anyhow::bail!("double-cut disagreement for {name} had no tree comparison");
        }
    }
    Ok((findings, notes))
}

/// The composition a recorded write's ledger event recorded: the previous
/// cut's ([`last_recorded_cut`]), or the newest write of the series' newest
/// recorded release ([`CompositionBaseline::newest_write`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedCut {
    /// Whether the event records a cut or an edit.
    pub kind: RecordedWriteKind,
    pub name: String,
    /// The commit the write created, stored as the first evidence item.
    pub commit: CommitId,
    pub members: Vec<CommitId>,
    /// The parent list the event records, a carrier among them
    /// ([`recorded_write_parents`]): no member that it keeps without merging
    /// it as a parent.
    pub parents: Vec<CommitId>,
    /// Inherited history of a Historical record, distinct from Git parents.
    pub predecessor: Option<CommitId>,
}

impl RecordedCut {
    /// The write's kind and commit, without its composition or release name.
    pub fn as_write(&self) -> RecordedWrite {
        RecordedWrite {
            kind: self.kind,
            commit: self.commit.clone(),
        }
    }

    /// The member parents the event records: each of [`Self::parents`] that
    /// it records as a member too ([`Self::members`]). A parent that the
    /// event labels as a carrier ([`carrier_label`]) is none of them; one it
    /// records with no carrier label is one, though it is an earlier write
    /// of the release, as an older knives recorded the write it composed on.
    /// Whether the write left a member out is read from these
    /// ([`CompositionBaseline::left_out`]).
    pub fn member_parents(&self) -> impl Iterator<Item = &CommitId> {
        self.parents
            .iter()
            .filter(|parent| self.members.contains(parent))
    }

    /// Whether the write lists `member`, a commit this repository holds, as
    /// a recorded member by the rule of the members of a release
    /// ([`read_release_in_hand`]): a member parent of it, or a member that
    /// its record keeps without merging it, which one of its carriers (each
    /// parent it records as no member) holds and `base`, the base of the
    /// release being read, does not ([`holds_kept_member`]). A kept member
    /// that a member parent of the write rewrites is read as that parent, so
    /// the write lists it.
    pub fn lists(
        &self,
        repo: &Repo,
        base: Option<&CommitId>,
        member: &CommitId,
    ) -> Result<bool, jj::JjError> {
        write_lists(
            repo,
            (&self.members, &self.parents, self.predecessor.as_ref()),
            base,
            member,
        )
    }
}

/// Whether a write whose event records `members`, the parent list `parents`
/// and the inherited `predecessor` ([`inherited_predecessor`]) lists
/// `member`, a commit this repository holds ([`RecordedCut::lists`]).
fn write_lists(
    repo: &Repo,
    (members, parents, predecessor): (&[CommitId], &[CommitId], Option<&CommitId>),
    base: Option<&CommitId>,
    member: &CommitId,
) -> Result<bool, jj::JjError> {
    if !members.contains(member) {
        return Ok(false);
    }
    if parents.contains(member) {
        return Ok(true);
    }
    let carriers = parents
        .iter()
        .filter(|parent| !members.contains(parent))
        .chain(predecessor);
    holds_kept_member(repo, carriers, base, member)
}

/// The parent set a cut or edit records: each parent with every carried branch
/// at its commit when the record was written.
///
/// Every name is kept, not the first. A parent's branch may share its tip with
/// an anchor bookmark another agent set (`keep/…`, `anchor/…`), and a record
/// that named only the alphabetically first of them would fail to recognise
/// the member once its own bookmark moved on - the exact case this record
/// exists for.
pub fn parents_with_branches(
    tips: &BookmarkTips,
    trunk: &str,
    scheme: &ReleaseScheme,
    parents: &[CommitId],
) -> Vec<RecordedParent> {
    let carried = carried_from_tips(tips, trunk, scheme);
    parents
        .iter()
        .map(|commit| RecordedParent {
            commit: commit.as_str().to_owned(),
            branches: carried
                .iter()
                .filter(|(_, tip)| tip == commit)
                .map(|(branch, _)| branch.clone())
                .collect(),
        })
        .collect()
}

/// `feat/alpha@0123456789ab, fix/beta@…`: the parent list a cut or edit event's
/// text shows a reader. Prose only; the record is [`Entry::parents`].
pub fn members_event_text(members: &[(String, CommitId)]) -> String {
    members
        .iter()
        .map(|(source, commit)| format!("{source}@{}", commit.short()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The newest parent set recorded for `release`: the last cut, include, drop,
/// advance or rebase event that wrote one, a withdrawn write's aside
/// ([`Withdrawn`]). Empty when nothing was recorded.
pub fn last_recorded_parents<'a>(entries: &'a [Entry], release: &str) -> &'a [RecordedParent] {
    let withdrawn = Withdrawn::read(entries);
    entries
        .iter()
        .rev()
        .filter(|entry| entry.kind.is_event() && entry.subject.as_deref() == Some(release))
        .filter(|entry| {
            entry
                .evidence
                .first()
                .is_none_or(|write| !withdrawn.withdraws(release, &CommitId::new(write.as_str())))
        })
        .map(|entry| entry.parents.as_slice())
        .find(|parents| !parents.is_empty())
        .unwrap_or_default()
}

/// The member a successor of `branch`, at `tip`, replaces, or `None`.
///
/// The one member `lookup` found, or, among several, the one the last event
/// recorded under this branch's own name (`recorded`), else, where it
/// recorded none of them so, the one the branch is built on
/// ([`built_on_member`]). `None` when there is none, or the members are
/// ambiguous.
pub fn replaced_member<'a>(
    context: StackedHistoryContext<'_>,
    recorded: &[RecordedParent],
    lookup: &'a MemberLookup,
    (branch, tip): (&str, &CommitId),
) -> Result<Option<&'a CommitId>, jj::JjError> {
    Ok(match lookup.parents.as_slice() {
        [] => None,
        [member] => Some(member),
        many => {
            let mut own = many
                .iter()
                .filter(|member| recorded_under(recorded, member, branch));
            match (own.next(), own.next()) {
                (Some(member), None) => Some(member),
                (None, _) => built_on_member(context, recorded, lookup, (branch, tip))?,
                (Some(_), Some(_)) => None,
            }
        }
    })
}

/// Among the several members `lookup` found by succession, none of which the
/// last event recorded under this branch's own name, the one that succeeds
/// every other one, where `tip` is its new tip, built on it
/// ([`release_holding`]), or `None`.
///
/// A member built on earlier writes of the release holds the members those
/// writes merged, or an earlier commit of their change, so a later state of
/// it succeeds them too: the branch continues that one member, the old tip,
/// and the others come with it. The record of a release of plain commits
/// names no member under a branch, and a write names a member parent whose
/// bookmark had moved on under none.
fn built_on_member<'a>(
    context: StackedHistoryContext<'_>,
    recorded: &[RecordedParent],
    lookup: &'a MemberLookup,
    (branch, tip): (&str, &CommitId),
) -> Result<Option<&'a CommitId>, jj::JjError> {
    let repo = context.repo;
    if lookup.evidence != MemberEvidence::Succession {
        return Ok(None);
    }
    // The old tip is the found member in `tip`'s history that no other one
    // there descends from; this pass ends at it, whatever the order.
    let mut newest: Option<&CommitId> = None;
    for member in &lookup.parents {
        if !repo.is_ancestor(member, tip)? {
            continue;
        }
        newest = match newest {
            Some(held) if !repo.is_ancestor(held, member)? => Some(held),
            _ => Some(member),
        };
    }
    let Some(newest) = newest else {
        return Ok(None);
    };
    let succession = MemberSuccession::of(repo, context.trunks, newest)?;
    for other in lookup.parents.iter().filter(|other| *other != newest) {
        if !succession.succeeds(other)? {
            return Ok(None);
        }
    }
    Ok(release_holding(context, recorded, newest, (branch, tip))?.map(|_| newest))
}

/// The release in hand ([`StackedHistoryContext::release`]) and the commits
/// `tip` brings past it, where `tip` is the new tip of `member`, one of its
/// members (`context.carried`) that it holds, built on it: the release holds
/// none of the commits `tip` has past `member`, and each of them has
/// `member` in its history. A tip built on a later commit the release holds,
/// such as a member a later write dropped that its carrier still holds, a
/// branch rebuilt on the trunk that merges `member` back, and one with a
/// trunk line of its own that merges it are not built on it. Where the last
/// event recorded `member` under a branch, only a branch of that name is its
/// new tip. `None` otherwise.
fn release_holding<'a>(
    context: StackedHistoryContext<'a>,
    recorded: &[RecordedParent],
    member: &CommitId,
    (branch, tip): (&str, &CommitId),
) -> Result<Option<(&'a CommitId, HashSet<CommitId>)>, jj::JjError> {
    let repo = context.repo;
    let Some(release) = context.release else {
        return Ok(None);
    };
    let names = || {
        recorded
            .iter()
            .filter(|parent| parent.commit == member.as_str())
            .flat_map(|parent| &parent.branches)
    };
    if !context.carried.contains(member)
        || (names().next().is_some() && !names().any(|name| name == branch))
        || !repo.is_ancestor(member, release)?
        || !repo.is_ancestor(member, tip)?
    {
        return Ok(None);
    }
    let past: HashSet<CommitId> = repo
        .commit_ids_between(std::slice::from_ref(release), tip)?
        .into_iter()
        .collect();
    for commit in repo.commit_ids_between(std::slice::from_ref(member), tip)? {
        if !past.contains(&commit) || !repo.is_ancestor(member, &commit)? {
            return Ok(None);
        }
    }
    Ok(Some((release, past)))
}

/// Whether the last event recorded `member` under the bookmark `branch`.
fn recorded_under(recorded: &[RecordedParent], member: &CommitId, branch: &str) -> bool {
    recorded.iter().any(|parent| {
        parent.commit == member.as_str() && parent.branches.iter().any(|name| name == branch)
    })
}

/// Whether a merge branch builds on the members it descends from, and so
/// joins beside them through `include`, rather than continuing one of them.
///
/// The branch's history carries merges the release already carries (release
/// cuts it lands on among them), and `lookup` found its members by
/// succession. A branch one of whose members the last event recorded under
/// its own name continues that member, however many others it merged:
/// `advance` replaces that one and measures it against the rest. Otherwise,
/// several members: it merges them, unless one of them is the member it is
/// built on ([`built_on_member`]), which counts as the one member below.
/// One: it merges that member when, measured against the other members, its
/// history carries that member's line ([`MemberHistory::Stacked`]).
pub fn integrates(
    context: StackedHistoryContext<'_>,
    recorded: &[RecordedParent],
    lookup: &MemberLookup,
    (branch, tip): (&str, &CommitId),
) -> Result<bool, jj::JjError> {
    if lookup.evidence != MemberEvidence::Succession
        || lookup
            .parents
            .iter()
            .any(|member| recorded_under(recorded, member, branch))
        || !matches!(
            member_history(context, branch, tip)?,
            MemberHistory::CarriedMerges { .. } | MemberHistory::Landed { .. }
        )
    {
        return Ok(false);
    }
    let member = match lookup.parents.as_slice() {
        [] => return Ok(false),
        [member] => member,
        _ => match built_on_member(context, recorded, lookup, (branch, tip))? {
            Some(member) => member,
            None => return Ok(true),
        },
    };
    Ok(matches!(
        carries_member_line(context, recorded, member, (branch, tip))?,
        MemberHistory::Stacked(_)
    ))
}

/// `tip`'s history measured against the members other than `member`, as an
/// `advance` that replaces `member` measures it.
///
/// Where `tip` is the new tip of `member`, built on it, which the release in
/// hand holds ([`release_holding`], `recorded` being the last event's parent
/// set), the release already holds every merge under that old tip, so the
/// branch is read past what the release holds first ([`past_the_release`]);
/// a branch that is not admitted there is measured as every other.
pub fn carries_member_line(
    context: StackedHistoryContext<'_>,
    recorded: &[RecordedParent],
    member: &CommitId,
    (branch, tip): (&str, &CommitId),
) -> Result<MemberHistory, jj::JjError> {
    let others: Vec<CommitId> = context
        .carried
        .iter()
        .filter(|parent| *parent != member)
        .cloned()
        .collect();
    let measured = StackedHistoryContext {
        carried: &others,
        replaced: Some(member),
        ..context
    };
    if let Some(held) = release_holding(context, recorded, member, (branch, tip))?
        && let Some(history) = past_the_release(measured, held, tip)?
    {
        return Ok(history);
    }
    member_history(measured, branch, tip)
}

/// [`carries_member_line`] of a branch built on the old tip it replaces
/// (`context.replaced`), where `release`, the release in hand, holds that old
/// tip and `past` is what the branch brings past `release`
/// ([`release_holding`]): each merge the release's history holds is
/// carried. `Some` where, past `release`, the branch has no release cut and
/// no merge whose side line lies past the trunk and the other members: it
/// brings only its own commits past the release, landed on the release cuts
/// the release holds ([`MemberHistory::Landed`]) or on its merges
/// ([`MemberHistory::CarriedMerges`]). `None` where its history past the
/// trunk has no merge, and where something past the release counts.
fn past_the_release(
    context: StackedHistoryContext<'_>,
    (release, past): (&CommitId, HashSet<CommitId>),
    tip: &CommitId,
) -> Result<Option<MemberHistory>, jj::JjError> {
    let repo = context.repo;
    let merge_commits = repo.merge_commits_between(context.trunks, tip)?;
    let merges: Vec<CommitId> = merge_commits
        .iter()
        .filter(|(_, joins)| *joins)
        .map(|(merge, _)| merge.clone())
        .collect();
    if merges.is_empty() {
        return Ok(None);
    }
    let mut releases = 0;
    for (merge, _) in &merge_commits {
        if context.releases.contains_key(merge)
            || context
                .written
                .contains(&repo.change_id_of(merge.as_str())?)
        {
            if past.contains(merge) {
                return Ok(None);
            }
            releases += 1;
        }
    }
    let mut bases = context.trunks.to_vec();
    bases.extend(context.carried.iter().cloned());
    if repo
        .merges_with_side_lines(&bases, tip)?
        .iter()
        .any(|merge| past.contains(merge))
    {
        return Ok(None);
    }
    let mut held = bases;
    held.push(release.clone());
    let own = repo.commit_ids_between(&held, tip)?.len();
    Ok(Some(if releases == 0 {
        MemberHistory::CarriedMerges { merges, own }
    } else {
        MemberHistory::Landed { releases, own }
    }))
}

/// The newest structural cut event, optionally scoped to a release name.
///
/// It is the newest cut event ([`cut_record`]) whose write no event
/// withdraws ([`Withdrawn`]), last in the order of `entries`, which for a
/// fixed branch is the order of its writes' history
/// ([`order_writes_by_history`]).
pub fn last_recorded_cut(entries: &[Entry], subject: Option<&str>) -> Option<RecordedCut> {
    let withdrawn = Withdrawn::read(entries);
    entries
        .iter()
        .rev()
        .filter(|entry| subject.is_none_or(|subject| entry.subject.as_deref() == Some(subject)))
        .filter_map(cut_record)
        .find(|cut| !withdrawn.withdraws(&cut.name, &cut.commit))
}

/// The cut `entry` records, read from it alone: an event whose text begins
/// `cut <subject> as `, its evidence the commit and then its parents. The
/// members are the parents less each one that its parent set labels as a
/// carrier ([`carrier_label`]): the published commit of a fixed branch that a
/// cut records may have the release it followed as a parent, and that is an
/// earlier write, never a member. `None` for any other entry, and for a cut
/// event with no member, except the record of a release of plain commits on
/// a recorded write ([`plain_commits_carrier`]), which merges no member, and
/// whose members are those its evidence keeps of that write's.
fn cut_record(entry: &Entry) -> Option<RecordedCut> {
    let subject = entry.subject.as_deref()?;
    if !entry.kind.is_event() || !entry.text.starts_with(&format!("cut {subject} as ")) {
        return None;
    }
    let commit = entry.evidence.first()?;
    let carrier = carrier_label(subject);
    let members = event_members(entry, |parent| parent.branches.contains(&carrier));
    if members.is_empty() && plain_commits_carrier(entry, subject).is_none() {
        return None;
    }
    Some(RecordedCut {
        kind: RecordedWriteKind::Cut,
        name: subject.to_owned(),
        commit: CommitId::new(commit.as_str()),
        members,
        parents: recorded_write_parents(entry),
        predecessor: inherited_predecessor(entry),
    })
}

/// Explicit inherited history, separate from the real Git parents. Ordinary
/// adopts and cuts keep it after a Historical record without becoming one.
pub fn inherited_predecessor(event: &Entry) -> Option<CommitId> {
    match event.kind {
        Kind::Historical => event
            .historical
            .as_ref()
            .map(|historical| CommitId::new(historical.predecessor.as_str())),
        Kind::Event => event.inherited_predecessor.as_deref().map(CommitId::new),
        Kind::Note | Kind::Unknown => None,
    }
}

/// The carrier of the record of a release of plain commits, whose tree its
/// fix by hand is measured against.
///
/// `entry` is such a record where it is a cut event of `release` whose one
/// recorded parent is that carrier, under the carrier label
/// ([`carrier_label`]), and no member parent: the shape that `knives release
/// cut` writes for it, and no other cut event has. Every reader of the
/// record reads it by this one test, never by its text, which says `plain
/// commit(s) on <carrier>` or, where a merge is among the commits, `commits,
/// merges among them, on <carrier>`: [`cut_record`], which reads it as a cut
/// with no member parent, [`EarlierWrites::read`], which keeps its commit,
/// its carrier and its members for the release in hand at it
/// ([`read_release_in_hand`]), and the readers of its fix by hand. A drop
/// is read from its members as from any record's ([`RecordedCut::lists`]).
///
/// `knives release cut` records a published release of a fixed branch, a
/// commit of one parent whose history reaches a recorded write through
/// commits that no event records, of one parent each or with merges among
/// them, as such an event: one cut event at the release, with that write as
/// its carrier, that write's recorded members as its members, and the change
/// of those commits, the write's tree to the release's, file by file, as its
/// fix by hand, in the list an `adopt` event keeps ([`Entry::fix_files`],
/// [`adopted_fix_text`]). No merge among them is recorded as a release of
/// its own. Every later cut holds that fix file by file, as it holds an
/// adopt's ([`crate::commands::release::adopted_fixes`]). Commits that
/// change no file of the write in sum list no file: such a record holds no
/// fix, and is read as the record all the same. `None` for every other
/// event.
pub fn plain_commits_carrier(entry: &Entry, release: &str) -> Option<CommitId> {
    if entry.kind != Kind::Event
        || entry.subject.as_deref() != Some(release)
        || !entry.text.starts_with(&format!("cut {release} as "))
    {
        return None;
    }
    let [parent] = entry.parents.as_slice() else {
        return None;
    };
    parent
        .branches
        .contains(&carrier_label(release))
        .then(|| CommitId::new(parent.commit.as_str()))
}

/// What the text of an event that withdraws a recorded write begins with,
/// after `withdrew ` and the release ([`withdrawal_text`]).
const WITHDREW: &str = "'s recorded write ";

/// The text of the event that withdraws a recorded write of `release`.
///
/// `write`, of `kind`, is one that `remote`, the publish remote, never
/// held: `withdrew <release>'s recorded write (a cut) <commit>: …`, naming
/// `published`, the commit that `cut --corrects` records in its place. The
/// event's evidence is the write, then `published` ([`withdrawn_write`]).
pub fn withdrawal_text(
    release: &str,
    (kind, write): (RecordedWriteKind, &CommitId),
    (remote, published): (&str, &CommitId),
) -> String {
    let kind = match kind {
        RecordedWriteKind::Cut => "a cut",
        RecordedWriteKind::Edit => "an edit",
    };
    format!(
        "withdrew {release}{WITHDREW}({kind}) {}: {release}@{remote} never held it, and the cut \
         of {} records the published commit in its place",
        write.short(),
        published.short()
    )
}

/// The recorded write of `release` that `entry` withdraws.
///
/// It is the entry's first evidence, where it is an event of `release`
/// whose text begins `withdrew <release>'s recorded write `
/// ([`withdrawal_text`]). `None` for any other entry.
pub fn withdrawn_write(entry: &Entry, release: &str) -> Option<CommitId> {
    if entry.kind != Kind::Event || entry.subject.as_deref() != Some(release) {
        return None;
    }
    entry
        .text
        .strip_prefix("withdrew ")?
        .strip_prefix(release)?
        .strip_prefix(WITHDREW)?;
    entry
        .evidence
        .first()
        .map(|write| CommitId::new(write.as_str()))
}

/// Every recorded write that an event of `entries` withdraws, each with its
/// release ([`withdrawn_write`]).
///
/// A write of a fixed branch that the publish remote never held is withdrawn
/// by the cut that records the branch's published commit in its place
/// (`cut --corrects`). Every reader of the release's writes then reads it as
/// never written: it is no previous cut, no newest write, no earlier write and
/// no reference of a fix by hand ([`recorded_write_events`],
/// [`last_recorded_cut`], [`last_series_cut`], [`last_recorded_parents`]).
#[derive(Debug, Default)]
pub struct Withdrawn<'a>(Vec<(&'a str, CommitId)>);

impl<'a> Withdrawn<'a> {
    pub fn read(entries: &'a [Entry]) -> Self {
        Self(
            entries
                .iter()
                .filter_map(|entry| {
                    let release = entry.subject.as_deref()?;
                    withdrawn_write(entry, release).map(|write| (release, write))
                })
                .collect(),
        )
    }

    /// Whether `commit`, a recorded write of `release`, is withdrawn. A
    /// ledger may give either commit short, so one names the other where it
    /// begins with it and gives at least as much of it as a short commit
    /// does, 12 characters: a shorter id, as a peer's ledger can carry, would
    /// withdraw every write whose commit begins with it.
    pub fn withdraws(&self, release: &str, commit: &CommitId) -> bool {
        let commit = commit.as_str();
        self.0.iter().any(|(from, withdrawn)| {
            let (shorter, longer) = if commit.len() <= withdrawn.as_str().len() {
                (commit, withdrawn.as_str())
            } else {
                (withdrawn.as_str(), commit)
            };
            *from == release
                && !shorter.is_empty()
                && shorter.len() >= longer.len().min(12)
                && longer.starts_with(shorter)
        })
    }
}

/// The members a cut or edit event records: its evidence after the commit,
/// less each commit that its parent set records under a parent `skip`
/// takes, such as a carrier's.
fn event_members(event: &Entry, skip: impl Fn(&RecordedParent) -> bool) -> Vec<CommitId> {
    event
        .evidence
        .iter()
        .skip(1)
        .filter(|commit| {
            !event
                .parents
                .iter()
                .any(|parent| parent.commit == **commit && skip(parent))
        })
        .map(|commit| CommitId::new(commit.as_str()))
        .collect()
}

/// Which of knives' own writes a ledger event records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedWriteKind {
    Cut,
    Edit,
}

impl std::fmt::Display for RecordedWriteKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Cut => "cut",
            Self::Edit => "edit",
        })
    }
}

/// The commit a cut or edit event says knives wrote under a release name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedWrite {
    pub kind: RecordedWriteKind,
    pub commit: CommitId,
}

/// Every commit knives itself put under `release`, newest first.
///
/// That is what each cut event or edit event (`include`, `drop`, `advance`,
/// `rebase`, and `adopt`, which takes a release finished by hand in as
/// knives' own with an edit event) records first in its evidence.
///
/// Newest is last in the order `entries` hold the events. Every command that
/// reads a fixed release branch's writes puts them in the order of their
/// history first ([`order_writes_by_history`]), so the record of a release
/// that a newer write descends from, written after that write, reads as
/// older than it here and in every reader built on this one.
///
/// An edit writes a new commit under the same name, so a release that equals
/// its last edit is knives' own work, not drift, and a publish remote at an
/// earlier write is knives' own work an edit has not been pushed over. A
/// cut's composition gate reads the newest write of the series' newest
/// release ([`CompositionBaseline::newest_write`]) beside the previous cut
/// ([`last_recorded_cut`]), so a member an edit dropped is still restated at
/// the next cut, and a member an edit added is held ([`CompositionBaseline`]).
pub fn recorded_writes<'a>(
    entries: &'a [Entry],
    release: &'a str,
) -> impl Iterator<Item = RecordedWrite> + 'a {
    recorded_write_events(entries, release).map(|(_, write)| write)
}

/// [`recorded_writes`], each beside the whole ledger event that records it.
///
/// A write that replaces the newest one copies its event's `parents`: each
/// member with the branch names it carried when it was written, which is what
/// `include` and `advance` match a member by once its bookmark has moved on.
pub fn recorded_write_events<'a>(
    entries: &'a [Entry],
    release: &'a str,
) -> impl Iterator<Item = (&'a Entry, RecordedWrite)> + 'a {
    let withdrawn = Withdrawn::read(entries);
    entries
        .iter()
        .rev()
        .filter_map(move |entry| recorded_write(entry, release).map(|write| (entry, write)))
        .filter(move |(_, write)| !withdrawn.withdraws(release, &write.commit))
}

/// The write `entry` records under `release`.
///
/// That is a cut event's commit ([`cut_record`]), or that of an edit event,
/// whose text begins `edited <release>` and whose evidence names the commit
/// first. `None` for every other entry. A withdrawn write ([`Withdrawn`]) is
/// still one here.
pub fn recorded_write(entry: &Entry, release: &str) -> Option<RecordedWrite> {
    if !entry.kind.is_event() || entry.subject.as_deref() != Some(release) {
        return None;
    }
    if let Some(cut) = cut_record(entry) {
        return Some(RecordedWrite {
            kind: RecordedWriteKind::Cut,
            commit: cut.commit,
        });
    }
    let rest = entry.text.strip_prefix("edited ")?.strip_prefix(release)?;
    if !(rest.starts_with(':') || rest.starts_with(' ')) {
        return None;
    }
    Some(RecordedWrite {
        kind: RecordedWriteKind::Edit,
        commit: CommitId::new(entry.evidence.first()?.as_str()),
    })
}

/// Each recorded write of `release` that no event withdraws, beside the
/// index of the event that records it in `entries`, in their order.
fn write_positions(entries: &[Entry], release: &str) -> Vec<(usize, RecordedWrite)> {
    let withdrawn = Withdrawn::read(entries);
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| recorded_write(entry, release).map(|write| (index, write)))
        .filter(|(_, write)| !withdrawn.withdraws(release, &write.commit))
        .collect()
}

/// Put the recorded writes of the fixed release branch that `scheme` names
/// in `entries` in the order of their history, in place. A dated series
/// names no such branch, and its writes keep the ledger's order.
///
/// Every write of a fixed branch records a commit of its one name, so which
/// of two writes is the newer is a fact of their history: a write whose
/// commit is in another write's history is the older, whichever the ledger
/// recorded first. The ledger's own order, the order the events were written
/// in, decides only where history cannot: where this repository does not
/// hold one of the two commits, or neither is in the other's history (an
/// edit composes its members afresh, so it holds no earlier write but a
/// recorded release of plain commits an `include` composes on,
/// [`read_release_in_hand`]). So the record of a release published under a
/// newer write and recorded after it, a release the ledger missed (`knives
/// release cut --at`), reads as older than that write to every reader of the
/// branch's writes: it is never the
/// newest write ([`recorded_writes`], [`CompositionBaseline::newest_write`]),
/// never the previous cut ([`last_series_cut`]), never the write an `adopt` replaces
/// ([`matched_write`]), never the parent set an edit matches a member by
/// ([`last_recorded_parents`]), and never the write `audit` holds the
/// branch's refs to.
///
/// Taken in the ledger's order, each write event moves to just before the
/// first write, in the order made so far, whose commit descends from its
/// own, and else stays last. The write events trade places only with each
/// other, so every other entry keeps its index, and a withdrawn write
/// ([`Withdrawn`]) keeps its own.
pub fn order_writes_by_history(
    repo: &Repo,
    scheme: &ReleaseScheme,
    entries: &mut [Entry],
) -> Result<(), jj::JjError> {
    let ReleaseScheme::Fixed(branch) = scheme else {
        return Ok(());
    };
    let moves = history_moves(repo, entries, branch.as_str())?;
    move_entries(entries, &moves);
    Ok(())
}

/// [`order_writes_by_history`] of a ledger its caller borrows, which is
/// copied only where a write moves.
pub fn in_history_order(
    repo: &Repo,
    scheme: &ReleaseScheme,
    entries: &mut std::borrow::Cow<'_, [Entry]>,
) -> Result<(), jj::JjError> {
    let ReleaseScheme::Fixed(branch) = scheme else {
        return Ok(());
    };
    let moves = history_moves(repo, entries, branch.as_str())?;
    if !moves.is_empty() {
        move_entries(entries.to_mut(), &moves);
    }
    Ok(())
}

/// The moves that put the recorded writes of `release` in `entries` in the
/// order of their history ([`order_writes_by_history`]): for each write
/// event that moves, the index it goes to, then the index it comes from.
/// Empty where `entries` hold them in that order already.
fn history_moves(
    repo: &Repo,
    entries: &[Entry],
    release: &str,
) -> Result<Vec<(usize, usize)>, jj::JjError> {
    // Each write's event index, with its commit where this repository holds
    // it, by the full id it resolves to, in the order of their history so
    // far. Held commits are compared by those ids, pair by pair.
    let mut order: Vec<(usize, Option<CommitId>)> = Vec::new();
    for (index, write) in write_positions(entries, release) {
        let held = repo.resolve_commit(write.commit.as_str()).ok();
        let mut at = order.len();
        if let Some(commit) = &held {
            for (place, (_, earlier)) in order.iter().enumerate() {
                if let Some(earlier) = earlier
                    && earlier != commit
                    && repo.is_resolved_ancestor(commit, earlier)?
                {
                    at = place;
                    break;
                }
            }
        }
        order.insert(at, (index, held));
    }
    // The write events keep the indices they hold between them, and each
    // index takes the event its place in `order` names.
    let mut slots: Vec<usize> = order.iter().map(|(index, _)| *index).collect();
    slots.sort_unstable();
    Ok(slots
        .into_iter()
        .zip(order)
        .filter(|(to, (from, _))| to != from)
        .map(|(to, (from, _))| (to, from))
        .collect())
}

/// Put each entry that `moves` names ([`history_moves`]) at its new index.
fn move_entries(entries: &mut [Entry], moves: &[(usize, usize)]) {
    let taken: Vec<(usize, Entry)> = moves
        .iter()
        .filter_map(|&(to, from)| entries.get(from).map(|entry| (to, entry.clone())))
        .collect();
    for (to, entry) in taken {
        if let Some(place) = entries.get_mut(to) {
            *place = entry;
        }
    }
}

/// The newest recorded write of `release` whose history holds `commit`.
///
/// It is the newest in `entries` that this repository holds, `commit` itself
/// aside: the write that makes `commit` older than a write the ledger
/// records. `None` where no such write is held here.
pub fn newest_write_after(
    repo: &Repo,
    (entries, release): (&[Entry], &str),
    commit: &CommitId,
) -> Result<Option<RecordedWrite>, jj::JjError> {
    for write in recorded_writes(entries, release) {
        let Ok(held) = repo.resolve_commit(write.commit.as_str()) else {
            continue;
        };
        if held != *commit && repo.is_ancestor(commit, &held)? {
            return Ok(Some(write));
        }
    }
    Ok(None)
}

/// The ledger as the record of `commit`, a release the ledger missed, reads
/// it, and the write that record follows.
///
/// Such a release is in the history of a newer recorded write of `release`
/// ([`newest_write_after`]), or its own record is an edit or an `adopt`.
/// That write is the newest recorded write in `commit`'s history, `commit`
/// itself aside, in the order of `entries` ([`order_writes_by_history`]).
/// Every recorded write of `release` that the order puts after it is set
/// aside from `entries`, an edit or an `adopt` at `commit` among them: the
/// record is read against the write it follows, never against its own edit
/// or a later write, so no such write's members, fixes by hand or absence
/// from this repository hold it. Every other entry stays. `None`, and
/// `entries` unchanged, where no recorded write is in `commit`'s history.
pub fn ledger_as_of(
    repo: &Repo,
    (entries, release): (&mut Vec<Entry>, &str),
    commit: &CommitId,
) -> Result<Option<RecordedWrite>, jj::JjError> {
    let writes = write_positions(entries, release);
    let mut followed = None;
    for (index, write) in writes.iter().rev() {
        let Ok(held) = repo.resolve_commit(write.commit.as_str()) else {
            continue;
        };
        if held != *commit && repo.is_ancestor(&held, commit)? {
            followed = Some((*index, write.clone()));
            break;
        }
    }
    let Some((last, write)) = followed else {
        return Ok(None);
    };
    let later: Vec<usize> = writes
        .into_iter()
        .map(|(index, _)| index)
        .filter(|index| *index > last)
        .collect();
    let mut index = 0;
    entries.retain(|_| {
        let keep = later.binary_search(&index).is_err();
        index += 1;
        keep
    });
    Ok(Some(write))
}

/// The members that `event`, a cut or edit event of `release`, records:
/// its evidence after the write ([`event_members`]), less each parent that
/// its parent set labels as a carrier ([`carrier_label`]).
pub fn recorded_write_members(event: &Entry, release: &str) -> Vec<CommitId> {
    let carrier = carrier_label(release);
    event_members(event, |parent| parent.branches.contains(&carrier))
}

/// The parent list that `event`, a cut or edit event, records.
///
/// It is its recorded parents ([`Entry::parents`]), a carrier among them
/// under its label. A member that it keeps without merging it, such as one
/// that a record's commit holds through its carrier, is in its evidence
/// alone ([`recorded_write_members`]), never in this list. An event that an
/// older knives wrote without its parents lists them in its evidence alone,
/// after the write.
pub fn recorded_write_parents(event: &Entry) -> Vec<CommitId> {
    if event.parents.is_empty() {
        return event
            .evidence
            .iter()
            .skip(1)
            .map(|commit| CommitId::new(commit.as_str()))
            .collect();
    }
    event
        .parents
        .iter()
        .map(|parent| CommitId::new(parent.commit.as_str()))
        .collect()
}

/// A recorded write of a series ([`series_writes`]): the release it wrote
/// and its commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesWrite<'a> {
    /// The release, a ledger entry's subject.
    pub name: &'a str,
    /// The write's commit.
    pub commit: CommitId,
}

/// Every write that `entries` record in the series `scheme`, `except`
/// aside, newest first, each with its release: what a fix by hand is held
/// against, file by file ([`crate::commands::release::adopted_fixes`]).
///
/// They are [`series_write_events`], so the first is the newest recorded
/// write ([`CompositionBaseline::newest_write`]), and each later one is older.
pub fn series_writes<'a>(
    entries: &'a [Entry],
    scheme: &ReleaseScheme,
    except: Option<&str>,
) -> Vec<SeriesWrite<'a>> {
    series_write_events(entries, scheme, except)
        .map(|(name, _, write)| SeriesWrite {
            name,
            commit: write.commit,
        })
        .collect()
}

/// The one order of a series' writes: every write that `entries` record in
/// the series `scheme`, `except` aside, newest first, each with its release
/// and its event.
///
/// The releases are the names that the ledger records a cut or edit of
/// ([`recorded_release_names`]), newest first in the series' one order
/// ([`ReleaseScheme::cut_key`]); under a fixed scheme there is one, the
/// fixed branch. Each release's writes come newest first
/// ([`recorded_write_events`]), a fixed branch's in the order of their
/// history ([`order_writes_by_history`]).
fn series_write_events<'a>(
    entries: &'a [Entry],
    scheme: &ReleaseScheme,
    except: Option<&str>,
) -> impl Iterator<Item = (&'a str, &'a Entry, RecordedWrite)> {
    let mut names: Vec<_> = recorded_release_names(entries, scheme)
        .into_iter()
        .filter(|name| Some(*name) != except)
        .filter_map(|name| match scheme {
            ReleaseScheme::Fixed(_) => Some((None, name)),
            ReleaseScheme::Dated | ReleaseScheme::Series(_) => {
                scheme.cut_key(name).map(|key| (Some(key), name))
            }
        })
        .collect();
    names.sort_unstable_by(|first, second| second.cmp(first));
    names.into_iter().flat_map(move |(_, name)| {
        recorded_write_events(entries, name).map(move |(event, write)| (name, event, write))
    })
}

/// What a cut or edit event's text puts before the mark of a write over a
/// release in hand knives could not check: `; unchecked: <reason>` closes the
/// text ([`unchecked_mark`]).
pub const UNCHECKED_DELIMITER: &str = "; unchecked: ";

/// The mark of a write whose matched recorded write this repository does
/// not hold.
pub const UNCHECKED_WRITE_ABSENT: &str = "W absent";

/// The mark of a write over a release whose members match no recorded write.
pub const UNCHECKED_NO_MATCH: &str = "no match";

/// The mark of a write over a release whose name the ledger records no write
/// of.
pub const UNCHECKED_NO_RECORD: &str = "no record";

/// Why knives could not check the release in hand a cut or edit event wrote
/// over.
///
/// It is the reason after the [`UNCHECKED_DELIMITER`] the text ends with,
/// after every part a reader parses, and only one of the three reasons a
/// write marks ([`UNCHECKED_WRITE_ABSENT`], [`UNCHECKED_NO_MATCH`],
/// [`UNCHECKED_NO_RECORD`]): a caller's reason inside the text that happens
/// to hold the delimiter is no mark. `None` for every other event.
pub fn unchecked_mark(entry: &Entry) -> Option<&'static str> {
    [
        UNCHECKED_WRITE_ABSENT,
        UNCHECKED_NO_MATCH,
        UNCHECKED_NO_RECORD,
    ]
    .into_iter()
    .find(|reason| {
        entry
            .text
            .strip_suffix(reason)
            .is_some_and(|rest| rest.ends_with(UNCHECKED_DELIMITER))
    })
}

/// What a cut or edit event's text puts before the release logs a write
/// unioned.
///
/// `; union: CHANGELOG.md, RELEASE_NOTES.md` closes the text of a write that
/// unioned any (`release_edit::union_event_text` writes it). The stand-in
/// reads it ([`CompositionBaseline::stand_in`]): a union changed the write's
/// tree.
pub const UNION_DELIMITER: &str = "; union: ";

/// What the event of a cut composed outside knives says after it restates
/// the records it was held against.
///
/// `cut NAME --at` recorded it, and knives wrote no commit
/// (`release_cut::cut_event` builds it for
/// `release_cut::record_hand_cut`). The stand-in reads it
/// ([`CompositionBaseline::stand_in`]): such a commit is no duplicate of a
/// write.
pub const RECORDED_OUTSIDE: &str = "; recorded: composed outside knives";

/// `the fix by hand of NAME's adopt COMMIT`, the adopt's release and commit
/// each given by `render`.
///
/// They are a ledger entry's subject and first evidence string, so a
/// message escapes them ([`crate::ledger::inline_human_text`]) and a cut
/// event keeps them raw (`release_cut::restated_delta` writes it in
/// `; without …` and `; unverified: …`). The stand-in reads the raw text
/// ([`CompositionBaseline::stand_in`]): a cut whose event names the fix of
/// the adopt that stands in went without it, or left it unread.
pub fn fix_title((name, commit): (&str, &CommitId), render: fn(&str) -> String) -> String {
    format!(
        "the fix by hand of {}'s adopt {}",
        render(name),
        render(commit.short())
    )
}

/// How a part of a cut event's text that names a record the cut was not
/// held against starts, after the `; ` that opens each part
/// ([`not_held_against_write`], [`not_held_against_adopts`]).
pub const NOT_HELD_AGAINST: &str = "not held against ";

/// What follows the count in the part of a cut event's text that names the
/// adopts the cut was not held against ([`not_held_against_adopts`]), before
/// their commits.
pub const ADOPTS_NOT_HELD: &str = " adopt(s) this repository does not hold: ";

/// `; not held against WRITE, which this repository does not hold`.
///
/// What a cut event says of the newest write, `write` as the event names
/// it, that `--allow-drop` let the cut go ahead without
/// (`release_cut::restated_delta`). The stand-in reads every such part
/// ([`CompositionBaseline::stand_in`]).
pub fn not_held_against_write(write: &str) -> String {
    format!("; {NOT_HELD_AGAINST}{write}, which this repository does not hold")
}

/// `; not held against N adopt(s) this repository does not hold: C, D`.
///
/// What a cut event says of the adopts, by `commits`, whose fixes held
/// nothing for it (`release_cut::restated_delta`). The stand-in reads the
/// commits of such a part ([`CompositionBaseline::stand_in`]).
pub fn not_held_against_adopts(commits: &[&str]) -> String {
    format!(
        "; {NOT_HELD_AGAINST}{}{ADOPTS_NOT_HELD}{}",
        commits.len(),
        commits.join(", ")
    )
}

/// Whether `text`, a cut event's text, has a part that starts as the parts
/// of [`not_held_against_write`] and [`not_held_against_adopts`] start
/// ([`NOT_HELD_AGAINST`]), other than one of the second kind whose commits
/// do not name `adopt`, by its full commit or a prefix of it. The stand-in
/// reads it ([`CompositionBaseline::stand_in`]): such a cut went ahead
/// without the newest write, or without the fix of `adopt`.
fn not_held_against(text: &str, adopt: &CommitId) -> bool {
    text.split("; ").any(|part| {
        let Some(rest) = part.strip_prefix(NOT_HELD_AGAINST) else {
            return false;
        };
        let Some((_, commits)) = rest.split_once(ADOPTS_NOT_HELD) else {
            return true;
        };
        commits
            .split(", ")
            .any(|commit| adopt.as_str().starts_with(commit) || commit.starts_with(adopt.short()))
    })
}

/// The change id a cut or edit event of `release` records for its commit.
///
/// Both texts carry it: `cut <release> as <commit> (change <id>) …` and
/// `edited <release> as <commit> (change <id>) …`, as the id's 12-character
/// prefix ([`crate::ids::short_id`]). `None` for an event an older knives
/// wrote without one.
fn recorded_change<'a>(entry: &'a Entry, release: &str) -> Option<&'a str> {
    let rest = entry
        .text
        .strip_prefix("cut ")
        .or_else(|| entry.text.strip_prefix("edited "))?;
    let (_, rest) = rest
        .strip_prefix(release)?
        .strip_prefix(" as ")?
        .split_once(' ')?;
    let (change, _) = rest.strip_prefix("(change ")?.split_once(')')?;
    (!change.is_empty()).then_some(change)
}

/// What the part of an `adopt` event that names the files resolved by hand
/// begins with.
pub const ADOPTED_RESOLVED: &str = "resolved by hand: ";

/// What the part of an `adopt` event that names the files changed beyond
/// the baseline's conflicts begins with.
pub const ADOPTED_BEYOND: &str = "changed beyond the baseline's conflicts: ";

/// The write that an `adopt` event of `release` replaced, when the adopt
/// recorded a fix by hand.
///
/// The write is its commit's 12-character prefix ([`crate::ids::short_id`]).
/// A fix by hand is a file resolved by hand or changed beyond the adopt's
/// baseline's conflicts. An adopt is an edit event whose delta begins
/// `adopted: replaces the recorded <kind> <commit>; measured against
/// <baseline>`. The parts that name files follow it, [`ADOPTED_RESOLVED`]
/// first, then [`ADOPTED_BEYOND`]. Knives wrote every word before them, so
/// the reason that a caller gives, which follows them, never reads as one.
/// `None` for every other event, and for an adopt that changed no file.
pub fn adopted_fix_replaces<'a>(entry: &'a Entry, release: &str) -> Option<&'a str> {
    adopted_fix_parts(entry, release).map(|(commit, _)| commit)
}

/// The write that an `adopt` event of `release` replaced, whether or not the
/// adopt recorded a fix by hand ([`adopted_fix_replaces`]).
///
/// The write is its commit's 12-character prefix ([`crate::ids::short_id`]):
/// what the event's delta says after `adopted: replaces the recorded <kind> `,
/// up to the `; ` that ends it. `cut --corrects` follows it from the adopt
/// it withdraws to the write that adopt replaced, and so on down the chain.
/// `None` for every other event, a cut and an edit by `include`, `drop`,
/// `advance` or `rebase` among them: below such an edit `cut --corrects`
/// steps to the next older recorded write instead, which it withdraws only
/// where this clone holds it and abandoned it ([`composes_afresh`]), or
/// where a later recorded write of `release`, held here and published
/// without holding it, supersedes it while this clone does not keep it
/// visible.
pub fn adopt_replaces<'a>(entry: &'a Entry, release: &str) -> Option<&'a str> {
    let replaced = adopt_replaced_text(entry, release)?;
    let (commit, _) = replaced.split_once("; ").unwrap_or((replaced, ""));
    Some(commit)
}

/// The files that an `adopt` event names as its fix by hand
/// ([`AdoptedFixText::files`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdoptedFixFiles {
    /// The files resolved by hand, then those changed beyond the baseline's
    /// conflicts, each path once. Read from the event's text, they are every
    /// path the text may name ([`text_paths`]).
    pub files: Vec<String>,
    /// Whether they were read from the event's text, as for an event without
    /// a `fix_files` list ([`Entry::fix_files`]), which an older knives
    /// writes. The text joins a list's files with `, ` and ends the list at
    /// `; ` or ` (why: `, so it cannot tell a path that holds one of those
    /// from two paths ([`adopted_fix_text`]). A reader holds only those of
    /// [`Self::files`] that the adopt's own tree holds, beside the files
    /// that its change changes.
    pub from_text: bool,
}

/// What an `adopt` event's text joins the files of a list with, or cuts
/// the list at, and so what a path that holds one reads back cut at.
const TEXT_SEPARATORS: [&str; 3] = [", ", "; ", " (why: "];

/// The most pieces that a path read from a list of an `adopt` event's text
/// joins ([`text_paths`]).
///
/// A path that holds up to 15 separators reads back whole; a path that
/// holds more is not read, as a path that a person names holds a few
/// separators at most, and the adopt's own change names its files. The cap
/// bounds the reading of a list of `n` pieces, which any peer's ledger may
/// carry, to at most `16 * n` paths of at most 16 pieces each: every run of
/// its pieces would be `n * (n + 1) / 2` paths, each up to the whole list
/// long.
pub const TEXT_PATH_PIECES: usize = 16;

/// Where each piece of `list`, one list of files in an `adopt` event's
/// text, begins and ends, in order: the text cuts it at each separator
/// ([`TEXT_SEPARATORS`]), the first one after each piece. Each separator
/// is searched for again only once the pieces have passed its last match,
/// so the list is read once for each separator.
fn text_pieces(list: &str) -> impl Iterator<Item = (usize, usize)> {
    let find = move |separator: &str, from: usize| {
        list.get(from..)
            .and_then(|rest| rest.find(separator))
            .map(|offset| from + offset)
    };
    let mut next = TEXT_SEPARATORS.map(|separator| find(separator, 0));
    let mut start = Some(0);
    std::iter::from_fn(move || {
        let from = start?;
        let Some((end, length)) = TEXT_SEPARATORS
            .iter()
            .zip(next)
            .filter_map(|(separator, at)| Some((at?, separator.len())))
            .min_by_key(|(at, _)| *at)
        else {
            start = None;
            return Some((from, list.len()));
        };
        let after = end + length;
        start = Some(after);
        for (found, separator) in next.iter_mut().zip(TEXT_SEPARATORS) {
            if found.is_some_and(|at| at < after) {
                *found = find(separator, after);
            }
        }
        Some((from, end))
    })
}

/// Every path that `lists`, the lists of files in an `adopt` event's text,
/// may name: each run of at most [`TEXT_PATH_PIECES`] pieces of a list
/// ([`text_pieces`]), joined back with the separators the text holds
/// between them. So `x, y.txt` gives `x`, `x, y.txt` and `y.txt`: two paths,
/// or one path that holds `, `. Each path once, in the order that the text
/// names them, as a slice of the text.
fn text_paths<'a>(lists: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let (mut paths, mut named) = (Vec::new(), HashSet::new());
    for list in lists {
        let pieces: Vec<(usize, usize)> = text_pieces(list).collect();
        for (piece, (start, _)) in pieces.iter().enumerate() {
            for (_, end) in pieces.iter().skip(piece).take(TEXT_PATH_PIECES) {
                if let Some(path) = list.get(*start..*end)
                    && !path.is_empty()
                    && named.insert(path)
                {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

/// Whether `raw`, the whole fix region of an `adopt` event's text
/// ([`FixNames::Text`]), names `path` whole: `path` occurs in it between two
/// of the separators the writer puts around a file, so a path of any width
/// matches, a separator in it too. The writer begins each list with `: ` and
/// joins its files with `, ` ([`adopted_text`]), and ends a list with `; `
/// or ` (`, so the run is bounded on the left by `: ` or `, ` and on the
/// right by `, `, `; `, ` (` or the end. The writer wrote each file of the
/// fix there, so every file matches; a part after the lists may hold a path
/// the fix did not change, which then matches too, so the match reads an
/// extra file where the text is ambiguous, never one less.
fn names_in_raw(raw: &str, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(rel) = raw[from..].find(path) {
        let at = from + rel;
        let before = &raw[..at];
        let after = &raw[at + path.len()..];
        let left = before.ends_with(": ") || before.ends_with(", ");
        let right = after.is_empty()
            || after.starts_with(", ")
            || after.starts_with("; ")
            || after.starts_with(" (");
        if left && right {
            return true;
        }
        // Advance past this occurrence's first character, to the next char
        // boundary, so an overlapping later occurrence is still found and a
        // multi-byte character is never split (`raw[from..]` would panic).
        from = at + raw[at..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// What an `adopt` event of `release`, or the cut event of a release of
/// plain commits ([`plain_commits_carrier`]), names as the files of its fix
/// by hand, read once ([`AdoptedFixText::files`]).
///
/// The files are those it resolved by hand ([`ADOPTED_RESOLVED`]), then
/// those it changed beyond the baseline's conflicts ([`ADOPTED_BEYOND`]), as
/// `adopt` measured them where it ran, or as the cut measured the plain
/// commits' change over their carrier. It names none for every other event
/// that [`adopted_fix_replaces`] reads as no fix.
///
/// The event's `fix_files` list holds each path whole
/// ([`Entry::fix_files`]), and a reader takes it first; the cut event of a
/// release of plain commits names its files there alone. An event without
/// the list, as an older knives writes one, names the files in its text
/// alone ([`AdoptedFixFiles::from_text`]): each list as its files joined by
/// `, `, then the event's other parts after `; `, in the order that `adopt`
/// writes them ([`RESOLVED_LIST_ENDS`]), and its parents last, after
/// `; parents: `. Every `adopt` event ends with its parents, which name
/// refs and commits, so the last `; parents: ` is the one that `adopt`
/// wrote. The resolved list ends where the other list begins, at the first
/// `; changed beyond the baseline's conflicts: `, or, where no other list
/// follows, at the first `; why: `, `; carriers: ` or
/// `; added lines absent: `. The other list ends where its reason begins,
/// at its last ` (why: `, or else at the next `; `, so it reads at least
/// whole. A path that holds a separator does not read back whole from a
/// list, so each list gives every path of at most [`TEXT_PATH_PIECES`]
/// pieces that it may name ([`text_paths`]).
pub fn adopted_fix_text<'a>(entry: &'a Entry, release: &str) -> AdoptedFixText<'a> {
    if plain_commits_carrier(entry, release).is_some() {
        return AdoptedFixText(FixNames::Listed(&entry.fix_files));
    }
    let Some((_, parts)) = adopted_fix_parts(entry, release) else {
        return AdoptedFixText(FixNames::Nothing);
    };
    if !entry.fix_files.is_empty() {
        return AdoptedFixText(FixNames::Listed(&entry.fix_files));
    }
    let parts = parts
        .rsplit_once("; parents: ")
        .map_or(parts, |(parts, _)| parts);
    let (resolved, beyond) = text_lists(parts);
    AdoptedFixText(FixNames::Text {
        raw: parts,
        resolved,
        beyond,
    })
}

/// What an `adopt` event names as the files of its fix by hand, read once
/// ([`adopted_fix_text`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdoptedFixText<'a>(FixNames<'a>);

/// Where an `adopt` event names the files of its fix ([`AdoptedFixText`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FixNames<'a> {
    /// Nowhere: the event records no fix by hand.
    Nothing,
    /// Its `fix_files` list ([`Entry::fix_files`]).
    Listed(&'a [FixFile]),
    /// Its text alone, as an older knives writes it: `raw` is the whole
    /// fix region of the event's text, the files resolved by hand and those
    /// changed beyond the baseline's conflicts and every part after them up
    /// to the parents ([`adopted_fix_parts`]); `resolved` and `beyond` are
    /// the two lists that region begins with ([`text_lists`]).
    Text {
        raw: &'a str,
        resolved: &'a str,
        beyond: Option<&'a str>,
    },
}

impl AdoptedFixText<'_> {
    /// The files of the fix, each path once: the `fix_files` list, or every
    /// path that the text's lists may name ([`text_paths`]), at most
    /// [`TEXT_PATH_PIECES`] for each piece of a list.
    pub fn files(&self) -> AdoptedFixFiles {
        match self.0 {
            FixNames::Nothing => AdoptedFixFiles::default(),
            FixNames::Listed(listed) => {
                let mut named = HashSet::new();
                AdoptedFixFiles {
                    files: listed
                        .iter()
                        .filter(|file| named.insert(file.path.as_str()))
                        .map(|file| file.path.clone())
                        .collect(),
                    from_text: false,
                }
            }
            FixNames::Text {
                resolved, beyond, ..
            } => AdoptedFixFiles {
                files: text_paths(std::iter::once(resolved).chain(beyond))
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                from_text: true,
            },
        }
    }

    /// Whether the event names `path`, a repository path, as a file of its
    /// fix by hand.
    ///
    /// A `fix_files` list names it where the list holds it. An older event
    /// names it in its text, which emits each path unescaped, so neither
    /// separator a path may hold is read back: a `, ` reads the path as
    /// pieces, and a list-ending ` ; why: ` and its kin
    /// ([`RESOLVED_LIST_ENDS`]) cut a list short. So the text does not read a
    /// path's pieces back as the path, and this reads `path` against the whole
    /// fix region whole ([`names_in_raw`]): the writer wrote each file of the
    /// fix there between its separators, so the region holds every file whole,
    /// a wide one too, and holds a file the fix did not change only where a
    /// part names it. A path that holds a separator may match a piece of
    /// another path, so the match reads an extra file where the text is
    /// ambiguous, never one less: a reader that holds a fix to its own files
    /// reads one more file there, never loses one.
    pub fn names(&self, path: &str) -> bool {
        match self.0 {
            FixNames::Nothing => false,
            FixNames::Listed(listed) => listed.iter().any(|file| file.path == path),
            FixNames::Text { raw, .. } => names_in_raw(raw, path),
        }
    }
}

/// The parts that `adopt` writes after an event's list of files resolved by
/// hand, each after `; `, in their order: the files changed beyond the
/// baseline's conflicts ([`ADOPTED_BEYOND`]), or else the reason, then the
/// carriers, then the added lines absent from the resolution.
const RESOLVED_LIST_ENDS: [&str; 4] = [
    "; changed beyond the baseline's conflicts: ",
    "; why: ",
    "; carriers: ",
    "; added lines absent: ",
];

/// The lists of files that `parts`, an `adopt` event's parts after its
/// baseline ([`adopted_fix_parts`]), up to its parents, name in its text:
/// the files resolved by hand, empty where it resolved none, then the files
/// changed beyond the baseline's conflicts, where it changed any. The
/// resolved list ends where the other list begins, at the first
/// `; changed beyond the baseline's conflicts: `, or, where no other list
/// follows, at the first of the other parts that `adopt` writes after it
/// ([`RESOLVED_LIST_ENDS`]). The other list ends where its reason begins,
/// at its last ` (why: `, or else at the next `; ` ([`adopted_fix_text`]).
fn text_lists(parts: &str) -> (&str, Option<&str>) {
    let [beyond_part, after @ ..] = RESOLVED_LIST_ENDS;
    let (resolved, beyond) = parts.strip_prefix(ADOPTED_RESOLVED).map_or_else(
        || ("", parts.strip_prefix(ADOPTED_BEYOND)),
        |resolved| {
            resolved.split_once(beyond_part).map_or_else(
                || {
                    let end = after.iter().filter_map(|part| resolved.find(part)).min();
                    (
                        end.and_then(|end| resolved.get(..end)).unwrap_or(resolved),
                        None,
                    )
                },
                |(list, beyond)| (list, Some(beyond)),
            )
        },
    );
    let beyond = beyond.map(|beyond| {
        beyond
            .rsplit_once(" (why: ")
            .or_else(|| beyond.split_once("; "))
            .map_or(beyond, |(list, _)| list)
    });
    (resolved, beyond)
}

/// What the text of an `adopt` event of `release` says after `adopted:
/// replaces the recorded <kind> `: the replaced write's commit prefix, then
/// the rest of the event. `None` for every other event.
fn adopt_replaced_text<'a>(entry: &'a Entry, release: &str) -> Option<&'a str> {
    let rest = entry
        .text
        .strip_prefix("edited ")?
        .strip_prefix(release)?
        .strip_prefix(" as ")?;
    let (_, delta) = rest.split_once(" parent(s): ")?;
    let replaced = delta.strip_prefix("adopted: replaces the recorded ")?;
    replaced
        .strip_prefix("cut ")
        .or_else(|| replaced.strip_prefix("edit "))
}

/// Whether `event`, the event of a recorded write, records an edit that
/// composes the release afresh from its members.
///
/// Such an edit is an `include`, a `drop` (`rebase`'s drop of landed members
/// among them), an `advance` or a `rebase`, whose delta begins `included `,
/// `dropped `, `advanced ` or `rebased `. A cut and an `adopt` compose
/// nothing afresh: a cut records its parents, and an `adopt` records a
/// commit finished by hand ([`CompositionBaseline::left_out`]).
pub fn composes_afresh(event: &Entry) -> bool {
    event
        .text
        .strip_prefix("edited ")
        .and_then(|rest| rest.split_once(" parent(s): "))
        .is_some_and(|(_, delta)| {
            ["included ", "dropped ", "advanced ", "rebased "]
                .iter()
                .any(|verb| delta.starts_with(verb))
        })
}

/// The replaced write's commit prefix and the parts after the baseline of
/// an `adopt` event of `release` that recorded a fix by hand
/// ([`adopted_fix_replaces`]).
fn adopted_fix_parts<'a>(entry: &'a Entry, release: &str) -> Option<(&'a str, &'a str)> {
    let replaced = adopt_replaced_text(entry, release)?;
    let (commit, measured) = replaced.split_once("; measured against ")?;
    let (_, parts) = measured.split_once("; ")?;
    (parts.starts_with(ADOPTED_RESOLVED) || parts.starts_with(ADOPTED_BEYOND))
        .then_some((commit, parts))
}

/// Every earlier write of one release name.
///
/// That is each commit the ledger records as a cut or an edit of the name
/// ([`recorded_writes`]), every visible rewrite of one
/// ([`Repo::rewrites_of`]), every visible commit whose change id a
/// recorded cut or edit event names, and every parent a recorded event lists
/// with the carrier label ([`carrier_label`]).
///
/// A `jj rebase` or `jj describe` that moves a recorded write leaves the
/// recorded id hidden and the commit that matters under a new id with the
/// same change id. A write pushed as a fast-forward copy keeps its change id
/// too, so a repository that holds none of the recorded commits, a fresh
/// clone of the fork, still reads the copies as earlier writes. A recorded
/// write is a release merge and a member is a feature branch, so the two
/// never share a change id, and neither test can take a member for a write.
/// A recorded write this repository does not hold is no commit here; its id
/// still marks it a write where a recorded parent set names it.
///
/// The publish remote's commit of the name is an earlier write only where an
/// event records it, as one of the above; where the ledger records no write
/// of the name at all, as for a fork whose ledger predates knives, so there
/// is no order of writes to break; or where it is a commit made on top of the
/// release: its every parent is one of the above, so it holds no member of
/// its own, and the `adopt` of the release made again on it records it
/// under the carrier label. A release published by hand that no event
/// records, over a name the ledger records writes of, is none: read as a
/// carrier, an `adopt` or an edit over it would leave it out of the parent
/// set it records, so the ledger would never hold that release, and the
/// order of its writes would break. Every edit and `adopt` of a fixed branch
/// refuses such a commit until a cut records it
/// ([`crate::commands::release::unrecorded_published_refusal`]), and so is
/// a commit of one parent made on top of a fixed branch's release that a tag
/// or a `record: published` note names ([`Self::published_on_top`]): a
/// release of plain commits, which a cut records. A released merge whose
/// every parent is an earlier write is an earlier write like any other
/// commit made on top of the release, and `adopt` reads it so.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EarlierWrites {
    /// The writes this repository holds, each once: recorded writes newest
    /// first ([`recorded_write_events`]), each followed by its rewrites, then
    /// the copies found by a recorded change id, then the publish remote's
    /// commit where it is one, with its rewrites.
    held: Vec<CommitId>,
    /// Every recorded write's commit, held here or not.
    recorded: Vec<CommitId>,
    /// Every change id a recorded event names, as the 12-character prefix.
    changes: Vec<String>,
    /// Every parent a recorded event lists with the carrier label
    /// ([`carrier_label`]): only a recorded write's own record of its
    /// fast-forward parent writes that label, so the commit is a carrier
    /// though no event records it as a write (a resolution pushed on top of
    /// a write, then a parent of the release made again on it).
    labelled: Vec<CommitId>,
    /// The publish remote's commit where it is held only as a commit of one
    /// parent made on top of the release, no event recording it
    /// ([`Self::push_published`]).
    on_top: Option<CommitId>,
    /// Every release that a recorded cut event records as a release of
    /// plain commits on a recorded write ([`plain_commits_carrier`]), with
    /// the members its record keeps: the release in hand at one of them
    /// reads as those members, and an `include` composes on it
    /// ([`read_release_in_hand`]).
    plain: Vec<PlainRecord>,
}

/// The record of a release of plain commits that [`EarlierWrites`] holds:
/// the release and its carrier, and the members its record keeps
/// ([`recorded_write_members`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PlainRecord {
    release: RecordedPlainRelease,
    members: Vec<CommitId>,
    inherited_predecessor: Option<CommitId>,
}

impl EarlierWrites {
    /// The earlier writes of `release`, `published` its publish remote's
    /// commit as the caller reads that ref.
    pub fn read(
        repo: &Repo,
        release: &str,
        entries: &[Entry],
        published: Option<&CommitId>,
    ) -> Result<Self, jj::JjError> {
        let mut writes = Self::default();
        let label = carrier_label(release);
        for (entry, write) in recorded_write_events(entries, release) {
            if let Some(change) = recorded_change(entry, release)
                && !writes.changes.iter().any(|known| known == change)
            {
                writes.changes.push(change.to_owned());
            }
            if let Some(carrier) = plain_commits_carrier(entry, release)
                && !writes
                    .plain
                    .iter()
                    .any(|plain| plain.release.commit == write.commit)
            {
                writes.plain.push(PlainRecord {
                    release: RecordedPlainRelease {
                        commit: write.commit.clone(),
                        carrier,
                    },
                    members: recorded_write_members(entry, release),
                    inherited_predecessor: inherited_predecessor(entry),
                });
            }
            if !writes.recorded.contains(&write.commit) {
                writes.recorded.push(write.commit);
            }
            for parent in &entry.parents {
                let commit = CommitId::new(parent.commit.as_str());
                if parent.branches.contains(&label) && !writes.labelled.contains(&commit) {
                    writes.labelled.push(commit);
                }
            }
        }
        for commit in writes.recorded.clone() {
            if writes.held.contains(&commit) || repo.resolve_commit(commit.as_str()).is_err() {
                continue;
            }
            let rewrites = repo.rewrites_of(commit.as_str())?;
            writes.held.push(commit);
            writes.push_held(rewrites);
        }
        for change in writes.changes.clone() {
            writes.push_held(repo.visible_commits_of_change(&change)?);
        }
        if let Some(published) = published {
            writes.push_published(repo, published)?;
        }
        Ok(writes)
    }

    /// Hold `published`, the publish remote's commit of the name, where no
    /// event records it, only where the ledger records no write of the name,
    /// or as a commit made on top of the release: every parent of it is
    /// already an earlier write. One of one parent is also kept as the
    /// commit on top ([`Self::published_on_top`]), which a tag or a `record:
    /// published` note makes a release of plain commits; a merge is not, so a
    /// released merge of earlier writes reads as any other earlier write.
    fn push_published(&mut self, repo: &Repo, published: &CommitId) -> Result<(), jj::JjError> {
        if self.contains(published) || repo.resolve_commit(published.as_str()).is_err() {
            return Ok(());
        }
        if !self.recorded.is_empty() {
            let parents = repo.parent_commits(published.as_str())?;
            if parents.is_empty() || !parents.iter().all(|parent| self.contains(parent)) {
                return Ok(());
            }
            if parents.len() == 1 {
                self.on_top = Some(published.clone());
            }
        }
        let rewrites = repo.rewrites_of(published.as_str())?;
        self.held.push(published.clone());
        self.push_held(rewrites);
        Ok(())
    }

    fn push_held(&mut self, commits: Vec<CommitId>) {
        for commit in commits {
            if !self.held.contains(&commit) {
                self.held.push(commit);
            }
        }
    }

    /// The publish remote's commit where it is an earlier write only as a
    /// commit of one parent made on top of the release, which no event
    /// records: its parent is an earlier write. On a fixed branch, such a
    /// commit that a tag or a `record: published` note names is a release of
    /// plain commits, which a cut records and every edit and `adopt` refuses
    /// until then ([`crate::commands::release::unrecorded_published_refusal`]).
    pub const fn published_on_top(&self) -> Option<&CommitId> {
        self.on_top.as_ref()
    }

    /// The earlier writes this repository holds.
    pub fn commits(&self) -> &[CommitId] {
        &self.held
    }

    /// Every earlier write this repository may hold, each once: the writes it
    /// holds ([`Self::commits`]), then each parent a recorded event lists
    /// with the carrier label that is not among them: each commit
    /// [`Self::contains`] names that a history here can hold.
    pub fn known(&self) -> impl Iterator<Item = &CommitId> {
        self.held.iter().chain(
            self.labelled
                .iter()
                .filter(|commit| !self.held.contains(commit)),
        )
    }

    pub fn contains(&self, commit: &CommitId) -> bool {
        self.held.contains(commit)
            || self.recorded.contains(commit)
            || self.labelled.contains(commit)
    }

    /// Which of a release's `parents` are fast-forward carriers: earlier
    /// writes of the same name, never members, in parent order.
    ///
    /// A parent of a visible release is visible, so a copy that keeps a
    /// recorded change id is among them.
    ///
    /// A push of a release that does not descend from its published position
    /// is made a fast-forward by giving it that position as one more parent,
    /// so the release then carries an older write of itself. Read as a
    /// member, the carrier accumulates: every later write would keep it, and
    /// each push would add one more. So every write that composes from a
    /// release's parents leaves its carriers out, and the plan and `members`
    /// label them. No other parent is a carrier, however it is named: a write
    /// recorded under another release name is that release's, and here it is
    /// a member like any other.
    pub fn carriers(&self, parents: &[CommitId]) -> Vec<CommitId> {
        parents
            .iter()
            .filter(|parent| self.contains(parent))
            .cloned()
            .collect()
    }

    /// A release's `parents` split into its carriers ([`Self::carriers`])
    /// and its members, the rest, each in parent order.
    pub fn partition(&self, parents: &[CommitId]) -> (Vec<CommitId>, Vec<CommitId>) {
        parents
            .iter()
            .cloned()
            .partition(|parent| self.contains(parent))
    }

    /// [`Self::carriers`] of a parent set a ledger event recorded, whose
    /// commits may since have been abandoned: a hidden commit this repository
    /// holds is a carrier when its change id is a recorded write's.
    pub fn recorded_carriers(
        &self,
        repo: &Repo,
        parents: &[CommitId],
    ) -> Result<Vec<CommitId>, jj::JjError> {
        let mut found = Vec::new();
        for parent in parents {
            let carrier = self.contains(parent)
                || (repo.resolve_commit(parent.as_str()).is_ok() && {
                    let change = repo.change_id_of(parent.as_str())?;
                    self.changes.iter().any(|known| known == change.short())
                });
            if carrier {
                found.push(parent.clone());
            }
        }
        Ok(found)
    }
}

/// The parent set a cut or edit event records for `write`.
///
/// That is its `parents`, or for an event an older knives wrote without them,
/// the write's own parents where this repository holds it and the event's
/// evidence after the write where it does not, with no branch recorded for
/// any.
fn recorded_parent_set(
    repo: &Repo,
    (event, write): (&Entry, &RecordedWrite),
) -> Result<Vec<RecordedParent>, jj::JjError> {
    if !event.parents.is_empty() {
        return Ok(event.parents.clone());
    }
    let commits = if repo.resolve_commit(write.commit.as_str()).is_ok() {
        repo.parent_commits(write.commit.as_str())?
    } else {
        event
            .evidence
            .iter()
            .skip(1)
            .map(|commit| CommitId::new(commit.as_str()))
            .collect()
    };
    Ok(commits
        .into_iter()
        .map(|commit| RecordedParent {
            commit: commit.as_str().to_owned(),
            branches: Vec::new(),
        })
        .collect())
}

/// A recorded write's members: its recorded parent set, carriers left out.
///
/// The set is [`recorded_parent_set`]'s, and a carrier is one
/// [`EarlierWrites::recorded_carriers`] finds or one recorded under the label
/// `adopt` gives a carrier ([`carrier_label`]).
pub fn recorded_members(
    repo: &Repo,
    (release, event, write): (&str, &Entry, &RecordedWrite),
    writes: &EarlierWrites,
) -> Result<Vec<RecordedParent>, jj::JjError> {
    let recorded = recorded_parent_set(repo, (event, write))?;
    let commits: Vec<CommitId> = recorded
        .iter()
        .map(|parent| CommitId::new(parent.commit.as_str()))
        .collect();
    let carriers = writes.recorded_carriers(repo, &commits)?;
    let label = carrier_label(release);
    Ok(recorded
        .into_iter()
        .filter(|parent| {
            !carriers.contains(&CommitId::new(parent.commit.as_str()))
                && !parent.branches.contains(&label)
        })
        .collect())
}

/// A recorded write of a release whose members match a release's
/// ([`matched_write`]).
#[derive(Debug)]
pub struct MatchedWrite<'a> {
    pub event: &'a Entry,
    pub write: RecordedWrite,
    /// The write's members ([`recorded_members`]).
    pub members: Vec<RecordedParent>,
}

/// The newest recorded write of `release` whose members match `members`,
/// newest in the order of `entries` ([`recorded_write_events`]).
///
/// `members` are a release's parents with its carriers left out, and the
/// write's are [`recorded_members`]'s ([`parents_match`]). `None` when no
/// write matches: the membership changed outside knives.
pub fn matched_write<'a>(
    repo: &Repo,
    (entries, release): (&'a [Entry], &'a str),
    writes: &EarlierWrites,
    members: &[CommitId],
) -> Result<Option<MatchedWrite<'a>>, jj::JjError> {
    for (event, write) in recorded_write_events(entries, release) {
        let recorded = recorded_members(repo, (release, event, &write), writes)?;
        if parents_match(repo, &recorded, members)? {
            return Ok(Some(MatchedWrite {
                event,
                write,
                members: recorded,
            }));
        }
    }
    Ok(None)
}

/// Whether the write's `recorded` members and `members` match one to one.
///
/// A recorded member matches the commit it names, or failing that a visible
/// rewrite of it with the same change id, which is what jj leaves when a
/// member is reworded or rebased in place. A recorded member this repository
/// does not hold matches by its id alone.
fn parents_match(
    repo: &Repo,
    recorded: &[RecordedParent],
    members: &[CommitId],
) -> Result<bool, jj::JjError> {
    if recorded.len() != members.len() {
        return Ok(false);
    }
    let mut open: Vec<&CommitId> = members.iter().collect();
    let mut rewritten = Vec::new();
    for parent in recorded {
        match open
            .iter()
            .position(|member| member.as_str() == parent.commit)
        {
            Some(at) => {
                open.swap_remove(at);
            }
            None => rewritten.push(parent),
        }
    }
    for parent in rewritten {
        if repo.resolve_commit(&parent.commit).is_err() {
            return Ok(false);
        }
        let change = repo.change_id_of(&parent.commit)?;
        let mut found = None;
        for (at, member) in open.iter().enumerate() {
            if repo.change_id_of(member.as_str())? == change {
                found = Some(at);
                break;
            }
        }
        let Some(at) = found else {
            return Ok(false);
        };
        open.swap_remove(at);
    }
    Ok(true)
}

/// The branch label a carrier of `release` ([`EarlierWrites::carriers`])
/// takes where a recorded parent set names it, so no reader takes it for a
/// member's branch.
pub fn carrier_label(release: &str) -> String {
    format!("{release} earlier write (carrier, not a member)")
}

/// The newest structural cut event of the series `entry` selects.
///
/// It is the previous cut that a cut of that series is held against
/// ([`CompositionBaseline`]). An entry without named series reads every cut
/// event, as it always has; with them, another series' cut never stands in
/// as this series' previous composition.
pub fn last_series_cut(entries: &[Entry], entry: &RepoEntry) -> Option<RecordedCut> {
    if entry.series.is_empty() {
        return last_recorded_cut(entries, None);
    }
    let scheme = entry.release_scheme();
    let withdrawn = Withdrawn::read(entries);
    entries
        .iter()
        .rev()
        .filter(|recorded| {
            recorded
                .subject
                .as_deref()
                .is_some_and(|subject| scheme.owns(subject))
        })
        .filter_map(cut_record)
        .find(|cut| !withdrawn.withdraws(&cut.name, &cut.commit))
}

/// What a cut's composition gate holds the cut subject against.
///
/// It is two records: the series' previous cut ([`last_series_cut`]), and
/// the newest recorded write of the newest release the ledger records in the
/// series ([`Self::newest_write`]). The cut's event restates a member that
/// a `drop` removed after that cut; the newest write holds a member that an
/// `include` added after it. Each member of either record is read against
/// the newest recorded write of the series that lists it
/// ([`Self::listing_write`]), from every write of the series
/// ([`Self::writes`]) that [`Self::read_against`] keeps. Whether a member is
/// a drop is read from the members of the release being checked and from
/// the write that left it out ([`Self::left_out`],
/// [`crate::commands::release::uncarried_recorded_members`]). Beside the two
/// records, the gate holds the subject to each member listed only by an
/// absent intermediate write that a later published write of its name
/// supersedes ([`Self::superseded_obligations`]).
#[derive(Debug)]
pub struct CompositionBaseline<'a> {
    pub previous_cut: Option<RecordedCut>,
    /// The newest recorded write of the newest release that the ledger
    /// records in the series, `except` aside: the first of [`Self::writes`].
    /// It is the newest release's cut, its newest edit or an `adopt`,
    /// whichever comes last in the order of the entries, which for a fixed
    /// branch is the order of the writes' history
    /// ([`order_writes_by_history`]). Under a fixed scheme the release is the
    /// fixed branch, the one name that the scheme owns. The members are that
    /// event's ([`event_members`]), less each parent that its parent set
    /// labels as a carrier ([`carrier_label`]). So a member that `include`
    /// added after the cut is held.
    pub newest_write: Option<RecordedCut>,
    /// Every recorded write of the series, `except` aside, newest first in
    /// the series' one order of writes ([`series_write_events`]), which for a
    /// fixed branch is the order of their history
    /// ([`order_writes_by_history`]); each with the members its event
    /// records ([`recorded_write_members`]), whether or not this repository
    /// holds its commit. The first is [`Self::newest_write`].
    pub writes: Vec<RecordedCut>,
    /// For each of [`Self::writes`], in its order, whether a member is read
    /// against it ([`Self::listing_write`]): `None` where every one is. The
    /// record of a release the ledger missed reads members only against the
    /// writes in that release's history ([`Self::read_against_history_of`]).
    pub read_against: Option<Vec<bool>>,
    /// For each of [`Self::writes`], in its order, whether it is an edit
    /// that composes the release afresh, read from its own event
    /// ([`composes_afresh`]): only such a write that left a member out makes
    /// it a drop ([`Self::left_out`]). A write past the end of the list
    /// composes nothing afresh.
    pub composes_afresh: Vec<bool>,
    /// The events of [`Self::writes`], in the same order, borrowed rather
    /// than copied: the stand-in rule reads their exact text and parent
    /// labels, including records made before loss references existed.
    /// Only [`Self::listing_write`] and [`Self::listing_write_before`] read
    /// their superseded tips ([`Entry::loss_references`]), never the members
    /// or drop rules.
    pub events: Vec<&'a Entry>,
    /// The selected release scheme: a fixed branch never has a stand-in.
    pub scheme: ReleaseScheme,
    /// Publication notes share this exact ledger horizon, never a global read.
    ledger: &'a [Entry],
    publish_remote: String,
    /// Owned note evidence for this immutable ledger alone, keeping the cache
    /// free of `'a` so [`CompositionBaseline`] stays covariant. Repository
    /// evidence is read again from the caller's snapshot on every fallback.
    publication_notes:
        std::cell::RefCell<BTreeMap<String, crate::commands::release::CachedPublishedNotes>>,
}

impl<'a> CompositionBaseline<'a> {
    /// The baseline of a cut of the series `entry` selects. `except` is the
    /// name that `cut NAME --at` records: no write of it is its own
    /// baseline.
    pub fn read(entries: &'a [Entry], entry: &RepoEntry, except: Option<&str>) -> Self {
        let scheme = entry.release_scheme();
        let mut writes = Vec::new();
        let mut afresh = Vec::new();
        let mut events = Vec::new();
        for (name, event, write) in series_write_events(entries, &scheme, except) {
            events.push(event);
            afresh.push(write.kind == RecordedWriteKind::Edit && composes_afresh(event));
            writes.push(RecordedCut {
                kind: write.kind,
                name: name.to_owned(),
                commit: write.commit,
                members: recorded_write_members(event, name),
                parents: recorded_write_parents(event),
                predecessor: inherited_predecessor(event),
            });
        }
        Self {
            previous_cut: last_series_cut(entries, entry),
            newest_write: writes.first().cloned(),
            writes,
            read_against: None,
            composes_afresh: afresh,
            events,
            scheme,
            ledger: entries,
            publish_remote: entry.publish_remote().to_owned(),
            publication_notes: std::cell::RefCell::default(),
        }
    }

    /// A check of one withdrawn write alone. No event supplies publication
    /// evidence, and no later write can supersede it.
    pub fn of_write(write: RecordedCut, scheme: ReleaseScheme) -> Self {
        Self {
            previous_cut: None,
            newest_write: Some(write.clone()),
            writes: vec![write],
            read_against: None,
            composes_afresh: Vec::new(),
            events: Vec::new(),
            scheme,
            ledger: &[],
            publish_remote: String::new(),
            publication_notes: std::cell::RefCell::default(),
        }
    }

    /// The full identity of an active recorded write. A ledger prefix uses
    /// the withdrawal convention (at least twelve hex digits), and must name
    /// exactly one active full identity or native ref target.
    pub fn write_identity(&self, repo: &Repo, write: &CommitId) -> Result<CommitId, jj::JjError> {
        repo.recorded_commit_id(write, self.writes.iter().map(|write| &write.commit))
    }

    /// Independent evidence that `write`, a full recorded identity of a
    /// write of `name`, was itself published: a tag names it, read by its
    /// identity so an object this repository does not hold is answered too
    /// ([`Repo::tags_naming`]), or a `record: published` note of `name` names
    /// it. The way it was published, for a refusal to name; `None` where
    /// neither does. Automatic supersession never crosses such a write, and
    /// a correction never withdraws one.
    pub fn independent_publication(
        &self,
        repo: &Repo,
        name: &str,
        write: &CommitId,
    ) -> Result<Option<String>, jj::JjError> {
        if let Some(tag) = repo.tags_naming(write)?.first() {
            return Ok(Some(format!("tag {tag} names it")));
        }
        Ok(self
            .with_notes(name, |notes| notes.note_publishes(write))
            .then(|| format!("a record: published note of {name} names it")))
    }

    /// Read `release`'s `record: published` notes from this baseline's own
    /// ledger horizon once, on the first supersession question about it.
    fn with_notes<T>(
        &self,
        release: &str,
        read: impl FnOnce(&crate::commands::release::CachedPublishedNotes) -> T,
    ) -> T {
        if let Some(notes) = self.publication_notes.borrow().get(release) {
            return read(notes);
        }
        read(
            self.publication_notes
                .borrow_mut()
                .entry(release.to_owned())
                .or_insert_with(|| {
                    crate::commands::release::CachedPublishedNotes::read(self.ledger, release)
                }),
        )
    }

    /// The one qualification rule for a recorded W and a later held,
    /// published P on exactly W's name. Callers preserve their ordinary held,
    /// newest and stand-in decisions before asking this fallback.
    pub fn supersession(
        &self,
        repo: &Repo,
        write: &RecordedCut,
    ) -> Result<Option<PublishedSupersession>, jj::JjError> {
        let Some(at) = self.writes.iter().position(|recorded| recorded == write) else {
            return Ok(None);
        };
        if at == 0 || self.events.get(at).is_none() {
            return Ok(None);
        }
        let identity = self.write_identity(repo, &write.commit)?;
        let held = repo.held_commit(identity.as_str())?;
        let published = repo.publish_ref(&write.name, &self.publish_remote)?;
        if published.as_ref() == Some(&identity)
            || self
                .independent_publication(repo, &write.name, &identity)?
                .is_some()
        {
            return Ok(None);
        }
        if let (Some(held), Some(published)) = (&held, &published)
            && published_holds(repo, held, published)?
        {
            return Ok(None);
        }
        for (newer_at, newer) in self.writes.iter().enumerate().take(at) {
            if newer.name != write.name
                || self
                    .read_against
                    .as_ref()
                    .is_some_and(|kept| kept.get(newer_at) != Some(&true))
            {
                continue;
            }
            let newer = self.write_identity(repo, &newer.commit)?;
            if newer == identity {
                continue;
            }
            let Some(newer) = repo.held_commit(newer.as_str())? else {
                continue;
            };
            if !crate::commands::release::publish_remote_holds(repo, &newer, published.as_ref())?
                && !self.with_notes(&write.name, |notes| {
                    notes.tag_or_note_publishes(repo, &newer)
                })?
            {
                continue;
            }
            if let Some(held) = &held
                && published_holds(repo, held, &newer)?
            {
                return Ok(None);
            }
            return Ok(Some(PublishedSupersession {
                release: write.name.clone(),
                write: identity,
                published: newer,
            }));
        }
        Ok(None)
    }

    /// Each member that either record holds, once: the previous cut's in its
    /// order, then each one that only the newest write holds.
    pub fn members(&self) -> impl Iterator<Item = &CommitId> {
        let cut = self
            .previous_cut
            .as_ref()
            .map_or(&[][..], |cut| cut.members.as_slice());
        cut.iter().chain(
            self.newest_write
                .iter()
                .flat_map(|write| &write.members)
                .filter(move |member| !cut.contains(member)),
        )
    }

    /// The obligations of each qualified intermediate write: the members a
    /// write after the previous cut and before the newest write lists, where
    /// this repository does not hold that write and a later published write
    /// of its name supersedes it ([`Self::supersession`]), that neither
    /// record lists ([`Self::members`]), beside each such qualification for
    /// the caller's report. With no previous cut, scan older writes in this
    /// scoped baseline; a previous cut outside its writes keeps the empty
    /// horizon. A qualified write never silently erases an obligation: each
    /// is held to the subject by the gate's ordinary succession and allowance
    /// rules. A recorded write is never a member, and a write this repository
    /// holds adds nothing new here.
    pub fn superseded_obligations(
        &self,
        repo: &Repo,
        needed: impl Fn(&CommitId) -> Result<bool, jj::JjError>,
    ) -> Result<(Vec<CommitId>, Vec<PublishedSupersession>), jj::JjError> {
        let end = match self.previous_cut.as_ref().map(|cut| {
            self.writes
                .iter()
                .position(|write| write.commit == cut.commit)
        }) {
            None => self.writes.len(),
            Some(Some(end)) => end,
            Some(None) => return Ok((Vec::new(), Vec::new())),
        };
        if end <= 1 {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut obligations: Vec<CommitId> = Vec::new();
        let mut qualified: Vec<PublishedSupersession> = Vec::new();
        for (at, write) in self.writes.iter().enumerate().take(end).skip(1) {
            if self
                .read_against
                .as_ref()
                .is_some_and(|kept| kept.get(at) != Some(&true))
            {
                continue;
            }
            let mut supplied = false;
            for member in &write.members {
                if self.members().any(|recorded| recorded == member)
                    || obligations.contains(member)
                    || self.writes.iter().any(|write| write.commit == *member)
                    || !needed(member)?
                {
                    continue;
                }
                if !supplied {
                    let Err(error) = repo.resolve_commit(write.commit.as_str()) else {
                        break;
                    };
                    let identity = self.write_identity(repo, &write.commit)?;
                    if repo.held_commit(identity.as_str())?.is_some() {
                        return Err(error);
                    }
                    let Some(proof) = self.supersession(repo, write)? else {
                        break;
                    };
                    if !qualified
                        .iter()
                        .any(|seen| seen.release == proof.release && seen.write == proof.write)
                    {
                        qualified.push(proof);
                    }
                    supplied = true;
                }
                obligations.push(member.clone());
            }
        }
        Ok((obligations, qualified))
    }

    /// The newest recorded write that lists `member`: the first of
    /// [`Self::writes`] that [`Self::read_against`] keeps whose event
    /// records it as a member, or keeps it as a loss reference
    /// ([`Entry::loss_references`]), whether or not this repository holds its
    /// commit. It is what the member is read against: a line of it that this
    /// write already lacked is that write's, carried forward, and never
    /// charged to a later release again, and a line it held is still the
    /// member's. So an edit that stopped listing the member, as an edit event
    /// lists only its parents, does not make the member's older losses new
    /// ones, and a write that recorded the lines of a superseded tip as lost
    /// is not charged for them again. `None` where no such write lists it.
    pub fn listing_write(&self, member: &CommitId) -> Option<&RecordedCut> {
        self.writes
            .iter()
            .enumerate()
            .find(|(at, _)| self.lists_at(*at, member))
            .map(|(_, write)| write)
    }

    /// The newest recorded write older than `write`, a write of
    /// [`Self::writes`] by its commit, that lists `member` as
    /// [`Self::listing_write`] reads a write that lists it, whether or not
    /// this repository holds its commit. `adopt` reads the superseded tip of
    /// the write it replaces against it at a path that write leaves
    /// conflicted. `None` where no older write lists it, or where `write`
    /// is none of [`Self::writes`].
    pub fn listing_write_before(
        &self,
        member: &CommitId,
        write: &CommitId,
    ) -> Option<&RecordedCut> {
        let newer = self
            .writes
            .iter()
            .position(|recorded| recorded.commit == *write)?;
        self.older_listing(member, newer)
    }

    /// The next older listing of `member` than the write at `at` of
    /// [`Self::writes`], by position, so duplicate events and short/full
    /// aliases cannot restart a reference walk.
    pub(crate) fn older_listing(&self, member: &CommitId, at: usize) -> Option<&RecordedCut> {
        self.writes
            .iter()
            .enumerate()
            .skip(at + 1)
            .find(|(at, _)| self.lists_at(*at, member))
            .map(|(_, write)| write)
    }

    /// Whether the write at `at` of [`Self::writes`], which
    /// [`Self::read_against`] keeps, records `member` as a member or keeps
    /// it as a loss reference ([`Entry::loss_references`]).
    fn lists_at(&self, at: usize, member: &CommitId) -> bool {
        let listed = self
            .writes
            .get(at)
            .is_some_and(|write| write.members.contains(member))
            || self.events.get(at).is_some_and(|event| {
                event
                    .loss_references
                    .iter()
                    .any(|tip| tip == member.as_str())
            });
        listed
            && self
                .read_against
                .as_ref()
                .is_none_or(|kept| kept.get(at) == Some(&true))
    }

    /// The held write that proves the absent cut `listing`'s composition,
    /// only when all seven stand-in conditions hold.
    ///
    /// The ledger must identify a clean cut on a dated or named series,
    /// with at least one unbookmarked parent (not a first cut), and the
    /// immediately preceding write of an older release must be held with
    /// exactly those parents in order. Any other exact-parent write must be
    /// the write that this adopt both replaces and measures its fix against;
    /// the cut must have been held to that recorded fix. Every other older
    /// write must be ruled out as a rebased release by the same unordered
    /// member matching as [`parents_match`]. Missing or ambiguous evidence
    /// proves nothing. This is the one stand-in decision for all readers.
    #[allow(
        clippy::too_many_lines,
        reason = "one function must decide all seven stand-in conditions together"
    )]
    pub fn stand_in<'b>(
        &'b self,
        repo: &Repo,
        listing: &'b RecordedCut,
    ) -> Result<Option<StandIn<'b>>, jj::JjError> {
        if matches!(self.scheme, ReleaseScheme::Fixed(_)) {
            return Ok(None);
        }
        let Some(at) = self.writes.iter().position(|write| write == listing) else {
            return Ok(None);
        };
        let Some(event) = self.events.get(at) else {
            return Ok(None);
        };
        // A carrier parent, of any release's label, is a parent the event
        // records as no member: W must record none. Each mark is the one
        // its writer writes, read without a space it ends with.
        if listing.kind != RecordedWriteKind::Cut
            || event.parents.is_empty()
            || listing.member_parents().count() != listing.parents.len()
            || event.parents.len() != listing.parents.len()
            || [UNCHECKED_DELIMITER, UNION_DELIMITER, RECORDED_OUTSIDE]
                .iter()
                .any(|mark| event.text.contains(mark.trim_end()))
            || !event
                .parents
                .iter()
                .any(|parent| parent.branches.is_empty())
        {
            return Ok(None);
        }
        let Some(held) = self.writes.get(at + 1) else {
            return Ok(None);
        };
        let older = self
            .scheme
            .cut_key(&held.name)
            .zip(self.scheme.cut_key(&listing.name))
            .is_some_and(|(held, listing)| held < listing);
        if !older {
            return Ok(None);
        }
        // Only a commit this repository does not hold proves nothing; every
        // other error of the store is the caller's.
        let parents = match repo.parent_commits(held.commit.as_str()) {
            Ok(parents) => parents,
            Err(jj::JjError::Revision { .. }) => return Ok(None),
            Err(error) => return Err(error),
        };
        if parents != listing.parents {
            return Ok(None);
        }
        let Some(adopt) = self.events.get(at + 1) else {
            return Ok(None);
        };
        let mut fix_checked = false;
        let mut changes = Vec::new();
        for other in self.writes.iter().skip(at + 2) {
            if other.parents == listing.parents {
                let Some(replaced) = adopt_replaced_text(adopt, &held.name) else {
                    return Ok(None);
                };
                let Some((replaced, measured)) = replaced.split_once("; measured against ") else {
                    return Ok(None);
                };
                let expected = format!("the recorded {} {}", other.kind, other.commit.short());
                if replaced != other.commit.short()
                    || !measured
                        .strip_prefix(&expected)
                        .is_some_and(|rest| rest.starts_with("; "))
                    || adopt.fix_files.is_empty()
                {
                    return Ok(None);
                }
                let fix = fix_title((&held.name, &held.commit), str::to_owned);
                if event.text.contains(&fix) || not_held_against(&event.text, &held.commit) {
                    return Ok(None);
                }
                fix_checked = true;
                continue;
            }
            if other.member_parents().count() != parents.len() {
                continue;
            }
            // Like parents_match, compare change ids without regard to
            // order. Unlike its ordinary reading, absent parents prove
            // nothing: only a held foreign change rules this write out.
            if changes.is_empty() {
                for parent in &parents {
                    let change = match repo.change_id_of(parent.as_str()) {
                        Ok(change) => change,
                        Err(jj::JjError::Revision { .. }) => return Ok(None),
                        Err(error) => return Err(error),
                    };
                    changes.push(change);
                }
            }
            let mut foreign = false;
            for parent in other.member_parents() {
                let change = match repo.change_id_of(parent.as_str()) {
                    Ok(change) => change,
                    Err(jj::JjError::Revision { .. }) => continue,
                    Err(error) => return Err(error),
                };
                if !changes.contains(&change) {
                    foreign = true;
                    break;
                }
            }
            if !foreign {
                return Ok(None);
            }
        }
        Ok(Some(StandIn {
            listing,
            held,
            fix_checked,
        }))
    }

    /// The write that left `member`, a commit this repository holds, out of
    /// the series' writes ([`LeftOut`]): the first of [`Self::writes`] after
    /// the newest that lists it ([`RecordedCut::lists`], read at `base`, the
    /// base of the release being checked), in the series' one order of
    /// writes, that neither lists it nor has a member parent that holds it in
    /// its Git history, such as a branch built on it. Its member parents are
    /// read from its own event ([`RecordedCut::member_parents`]), so a parent
    /// that the event records with no carrier label is one. Every write is
    /// read, whatever [`Self::read_against`] keeps: on the record of a
    /// release the ledger missed, they are the writes recorded before that
    /// release, so a drop edit that the release's history does not hold, as
    /// after the fast-forward recipe, still left the member out. Each history
    /// is read in this repository. Where it does not hold a member parent of
    /// a write, and no member parent of that write that it holds holds the
    /// member, that parent's history is needed, and whether that write left
    /// the member out is unknown. This is the one selection of that write,
    /// for the drop rule and for every message that names it
    /// ([`crate::commands::release::uncarried_recorded_members`]).
    pub fn left_out(
        &self,
        repo: &Repo,
        member: (&CommitId, Option<&CommitId>),
    ) -> Result<LeftOut<'_>, jj::JjError> {
        self.left_out_with_evidence(repo, member)
            .map(|(left_out, _)| left_out)
    }

    /// [`Self::left_out`] with each qualification used to reconstruct an
    /// absent native Cut's history, for the caller's report and confirming pass.
    pub fn left_out_with_evidence(
        &self,
        repo: &Repo,
        (member, base): (&CommitId, Option<&CommitId>),
    ) -> Result<(LeftOut<'_>, Vec<PublishedSupersession>), jj::JjError> {
        let mut evidence = Vec::new();
        let mut listed = None;
        for (at, write) in self.writes.iter().enumerate() {
            if write.lists(repo, base, member)? {
                listed = Some(at);
                break;
            }
        }
        let Some(listed) = listed else {
            return Ok((LeftOut::Kept, evidence));
        };
        for (at, write) in self.writes.iter().enumerate().take(listed).rev() {
            let mut absent = None;
            let mut holds = false;
            for parent in write.member_parents() {
                let history = if repo.resolve_commit(parent.as_str()).is_ok() {
                    Some(repo.is_ancestor(member, parent)?)
                } else {
                    self.reconstructed_history(
                        repo,
                        (member, parent),
                        (&mut Vec::new(), &mut evidence),
                    )?
                };
                match history {
                    Some(true) => {
                        holds = true;
                        break;
                    }
                    Some(false) => {}
                    None => {
                        absent.get_or_insert(parent);
                    }
                }
            }
            if !holds {
                let left_out = absent.map_or_else(
                    || LeftOut::By {
                        write,
                        afresh: self.composes_afresh.get(at) == Some(&true),
                    },
                    |parent| LeftOut::Unknown { write, parent },
                );
                return Ok((left_out, evidence));
            }
        }
        Ok((LeftOut::Kept, evidence))
    }

    /// History of an absent member parent is known only through a qualified
    /// ordinary native Cut with its explicit actual parents. An adopt's
    /// copied parent list, or a legacy evidence fallback, proves no ancestry.
    fn reconstructed_history(
        &self,
        repo: &Repo,
        (member, parent): (&CommitId, &CommitId),
        (visited, evidence): (&mut Vec<CommitId>, &mut Vec<PublishedSupersession>),
    ) -> Result<Option<bool>, jj::JjError> {
        if !repo.is_full_commit_id(parent.as_str()) || visited.contains(parent) {
            return Ok(None);
        }
        if repo.held_commit(parent.as_str())?.is_some() {
            return Ok(Some(repo.is_ancestor(member, parent)?));
        }
        let Some((at, write)) = self
            .writes
            .iter()
            .enumerate()
            .find(|(_, write)| write.commit == *parent)
        else {
            return Ok(None);
        };
        let Some(event) = self.events.get(at) else {
            return Ok(None);
        };
        if !native_cut(repo, write, event) {
            return Ok(None);
        }
        let Some(qualified) = self.supersession(repo, write)? else {
            return Ok(None);
        };
        if !evidence
            .iter()
            .any(|seen| seen.release == qualified.release && seen.write == qualified.write)
        {
            evidence.push(qualified);
        }
        visited.push(parent.clone());
        let mut unknown = false;
        for parent in &event.parents {
            let parent = CommitId::new(parent.commit.as_str());
            match self.reconstructed_history(repo, (member, &parent), (visited, evidence))? {
                Some(true) => return Ok(Some(true)),
                Some(false) => {}
                None => unknown = true,
            }
        }
        visited.pop();
        Ok((!unknown).then_some(false))
    }
}

/// Whether `event`, the event of `write`, is a proven native Cut: an ordinary
/// Event recognized as a Cut of its exact release with no outside-composition
/// mark, no plain record, no Historical or inherited-history field, and an
/// explicit nonempty parent list of full commit ids with no carrier label.
/// `cut_event` stores exactly the commit's actual parents in that shape; every
/// other shape, an adopt's copied parents among them, proves no ancestry.
fn native_cut(repo: &Repo, write: &RecordedCut, event: &Entry) -> bool {
    let carrier = carrier_label(&write.name);
    event.kind == Kind::Event
        && write.kind == RecordedWriteKind::Cut
        && cut_record(event).is_some_and(|cut| cut == *write)
        && !event.text.contains(RECORDED_OUTSIDE)
        && plain_commits_carrier(event, &write.name).is_none()
        && event.historical.is_none()
        && event.inherited_predecessor.is_none()
        && !event.parents.is_empty()
        && event.parents.iter().all(|parent| {
            repo.is_full_commit_id(&parent.commit) && !parent.branches.contains(&carrier)
        })
}

impl CompositionBaseline<'_> {
    /// Read each member against the writes in `commit`'s history alone
    /// ([`Self::read_against`]), so that the record of `commit`, a release
    /// the ledger missed that a newer recorded write descends from or whose
    /// own record is an edit or an `adopt`, reads each member against a
    /// write that release descends from, never against its own edit or a
    /// later one ([`Self::listing_write`]). A write this repository does not
    /// hold is in no history it can read, so no member
    /// is read against it either. Which write left a member out is still
    /// read from every write ([`Self::left_out`]): the ledger is already as
    /// of the write that release follows ([`ledger_as_of`]), so they are the
    /// writes recorded before it, and one that left a member out left it out
    /// for that release too, though its history does not hold that write.
    /// One read of `commit`'s history answers for every write
    /// ([`Repo::in_history_of`]).
    pub fn read_against_history_of(
        &mut self,
        repo: &Repo,
        commit: &CommitId,
    ) -> Result<(), jj::JjError> {
        let commits: Vec<&CommitId> = self.writes.iter().map(|write| &write.commit).collect();
        self.read_against = Some(repo.in_history_of(&commits, commit)?);
        Ok(())
    }
}

/// The two writes and the fix evidence proved by
/// [`CompositionBaseline::stand_in`]; never a waiver of a member's lines.
#[derive(Debug, Clone, Copy)]
pub struct StandIn<'a> {
    /// The absent listing cut whose event supplies the ordered parents.
    pub listing: &'a RecordedCut,
    /// The held write with those same parents and the proven composition.
    pub held: &'a RecordedCut,
    /// Whether another exact-parent write required the recorded fix check.
    pub fix_checked: bool,
}

/// A later active recorded write, held and published on exactly the same
/// release name, which supersedes an independently unpublished earlier write.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PublishedSupersession {
    pub release: String,
    pub write: CommitId,
    pub published: CommitId,
}

/// Whether a published commit holds a held write, a descendant, the same
/// change, or a standing rewrite of that write. Corrections and automatic
/// qualification share this publication protection.
pub fn published_holds(
    repo: &Repo,
    write: &CommitId,
    published: &CommitId,
) -> Result<bool, jj::JjError> {
    if repo.is_ancestor(write, published)?
        || repo.change_id_of(write.as_str())? == repo.change_id_of(published.as_str())?
    {
        return Ok(true);
    }
    for rewrite in repo.standing_rewrites_of(write)? {
        if repo.is_ancestor(&rewrite, published)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Which recorded write left a recorded member out of the writes of a series
/// ([`CompositionBaseline::left_out`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOut<'a> {
    /// No write left it out: no write lists it, or every write after the
    /// newest that lists it has a member parent that holds it in its
    /// history.
    Kept,
    /// `write` left it out. `afresh` where `write` is an edit that composes
    /// the release afresh ([`CompositionBaseline::composes_afresh`]); a cut
    /// or an `adopt` composes nothing afresh.
    By {
        write: &'a RecordedCut,
        afresh: bool,
    },
    /// Whether `write`, the first write after the newest that lists it that
    /// no member parent this repository holds shows kept it, left it out
    /// needs the history of `parent`, a member parent of `write` that this
    /// repository does not hold.
    Unknown {
        write: &'a RecordedCut,
        parent: &'a CommitId,
    },
}

/// The superseded tips among `read`, the recorded members a write reads
/// against itself.
///
/// A cut reads each member whose lines it records as lost; an `advance`
/// reads each old tip its new tip holds, whether or not the advance records
/// a lost line of it.
///
/// Each is a member that is no member parent of the write, of `parents`,
/// and that one of `parents` holds in its history, each once, in the order
/// of `read`. The write keeps each as a loss reference
/// ([`Entry::loss_references`]), never as a member: a later write's reading
/// of the tip is then read against this write
/// ([`CompositionBaseline::listing_write`]), which lacks the lines it
/// recorded lost. A member that a member parent is, or that no member
/// parent holds, is no superseded tip. Each commit is one this repository
/// holds.
pub fn superseded_tips<'c>(
    repo: &Repo,
    read: impl IntoIterator<Item = &'c CommitId>,
    parents: &[CommitId],
) -> Result<Vec<CommitId>, jj::JjError> {
    let mut tips: Vec<CommitId> = Vec::new();
    for member in read {
        if parents.contains(member) || tips.contains(member) {
            continue;
        }
        if repo.reached_by(member, parents)? {
            tips.push(member.clone());
        }
    }
    Ok(tips)
}

/// How one release reads: its members and its carriers ([`read_release`]).
///
/// Read in hand, it also holds the members its record keeps through its
/// carrier and the recorded release of plain commits an `include` composes
/// on ([`read_release_in_hand`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseReading {
    /// Each member: the member parents, in the order a flat cut of them
    /// lists its parents, then, read in hand, each member that the record of
    /// the release keeps through its carrier without merging it
    /// ([`Self::unmerged`]); for a recorded release of plain commits, the
    /// members its record keeps. A kept member is one only by the rule of
    /// [`read_release_in_hand`].
    pub members: Vec<CommitId>,
    /// How many of [`Self::members`], from the first, the release merges as
    /// parents: every one, but for the members its record keeps through its
    /// carrier; none for a recorded release of plain commits.
    pub merged: usize,
    /// The parents that are earlier writes of the release's own name
    /// ([`EarlierWrites::carriers`]): never a member.
    pub carriers: Vec<CommitId>,
    /// The release itself, with its carrier, where [`read_release_in_hand`]
    /// reads it as a recorded release of plain commits: the earlier write an
    /// edit that changes none of its members, an `include`, keeps as its
    /// first parent. `None` for every other reading.
    pub kept: Option<RecordedPlainRelease>,
    /// The explicit Historical predecessor kept by this record, never a parent.
    pub inherited_predecessor: Option<CommitId>,
}

impl ReleaseReading {
    /// The members the release holds without merging them as parents, after
    /// its member parents in [`Self::members`]: for a release that merges a
    /// member onto its carrier, the members its record keeps through that
    /// carrier; for a recorded release of plain commits, every member. Empty
    /// for every other release.
    pub fn unmerged(&self) -> &[CommitId] {
        self.members.get(self.merged..).unwrap_or_default()
    }

    /// Whether a write that composes the release reads it from its members
    /// rather than its parents: a recorded release of plain commits merges
    /// none of its members, and a release whose record keeps members through
    /// its carrier merges only some ([`Self::unmerged`]). Such a write
    /// composes every member afresh, measured against them
    /// ([`Self::measured`]).
    pub fn composes_from_members(&self) -> bool {
        self.kept.is_some() || !self.unmerged().is_empty()
    }

    /// What a write that composes the release from [`Self::members`]
    /// measures the release's own change against ([`jj::Measured`]): its
    /// parents less its carriers, or, where it holds members it does not
    /// merge ([`Self::composes_from_members`]), every member, so that the
    /// write keeps the release's own change over them: for a recorded
    /// release of plain commits, the plain commits' change over the carrier,
    /// as it keeps a fix by hand over a carrier, with no plain commit among
    /// its parents; for a release that merges a member onto its carrier,
    /// what it resolved over the members, the ones the carrier holds among
    /// them.
    pub fn measured(&self) -> jj::Measured<'_> {
        if self.composes_from_members() {
            jj::Measured::Against(&self.members)
        } else {
            jj::Measured::WithoutCarriers(&self.carriers)
        }
    }
}

/// A recorded release of plain commits on a recorded write
/// ([`plain_commits_carrier`]), as [`read_release_in_hand`] reads the
/// release in hand at it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedPlainRelease {
    /// The release: the commit its record records, the last of its plain
    /// commits.
    pub commit: CommitId,
    /// The recorded write the plain commits are on, its record's carrier:
    /// every plain commit descends from it.
    pub carrier: CommitId,
}

/// What `commit` reads as: its parents, the carriers among them left out
/// ([`EarlierWrites::partition`]). `writes` are the earlier writes of the
/// commit's own name.
pub fn read_release(
    repo: &Repo,
    (writes, commit): (&EarlierWrites, &CommitId),
) -> Result<ReleaseReading, jj::JjError> {
    let (carriers, members) = writes.partition(&repo.parent_commits(commit.as_str())?);
    Ok(ReleaseReading {
        merged: members.len(),
        members,
        carriers,
        kept: None,
        inherited_predecessor: None,
    })
}

/// The members of the release in hand at `commit`, for a write over it, the
/// plan and the drop rule: every member it holds, by one rule.
///
/// It reads as [`read_release`] reads it, its member parents first, then
/// each member that the newest recorded write of `release` at `commit`
/// keeps without merging it as a parent ([`recorded_write_events`] and
/// [`recorded_write_members`]), as the
/// record of a release that merges one member onto its carrier keeps the
/// carrier's recorded members, which the release holds through that
/// carrier ([`ReleaseReading::unmerged`]); except where `commit` is a
/// recorded release of plain commits on a recorded write
/// ([`plain_commits_carrier`]), below. A kept member is a member only where
/// a carrier of the release holds it in its history (for the record of a
/// release of plain commits, its carrier), the release's base does not hold
/// it ([`holds_kept_member`]), and no member parent of the release stands
/// for it as a rewrite ([`Repo::standing_rewrites_of`]): one that the base
/// holds has landed and is no member, one that upstream merged after the
/// base stays a member until a rebase moves the base past it, as a member
/// parent does, and one that a member parent rewrites is read as that
/// parent, so it is no member of its own. A kept member this repository
/// does not hold is left out, but for the record of a release of plain
/// commits, which keeps it. `ledger` is this repository's ledger, `writes`
/// are the earlier writes of the commit's own name, and `base` is the
/// release's base, the trunk commit its members are read from: the one
/// base that every reader of the members reads, the composition gate's
/// among them ([`crate::commands::release::members_base`]), `None` where
/// the trunk does not resolve, which holds no member.
///
/// A member that the record keeps through its carrier is a member as a
/// member parent is: every edit, the rebase and the plan read it, and a
/// write over the release composes every member afresh, the kept ones
/// among its parents, and keeps the release's own change over them, what
/// it resolved over its members ([`ReleaseReading::measured`]). A release
/// whose record keeps no member beyond its parents reads as
/// [`read_release`] reads it.
///
/// A release that no event records yet, such as one published by hand as a
/// merge of one member onto its carrier, has no record that keeps members.
/// Its candidates are instead the members that each of its carriers' writes
/// lists and that are not still removed ([`listed_by_carriers`]): each is a
/// kept member of the release by the same tests, no member parent and not
/// merged as one, so one that the base holds is no member and one that a
/// member parent of the release rewrites is read as that parent. Such a
/// release whose carriers list none, as one with no carrier, reads as
/// [`read_release`] reads it.
///
/// A recorded release of plain commits merges no member. Its parents are
/// plain commits, which no knives write composed and its record lists as no
/// member; its members are its carrier's recorded members that its record
/// keeps, which it holds through its own history. So it reads as those
/// members, no carrier, and the release itself, kept
/// ([`ReleaseReading::kept`]). An edit that changes none of them, an
/// `include`, composes on the release, first, labelled as a carrier, as a
/// cut and an `adopt` label an earlier write, and so descends from the
/// commit the publish remote holds and keeps every plain commit's change.
/// An edit that drops, advances or rebases one of them composes them afresh
/// with that change, as an edit over any write does, and keeps the plain
/// commits' change over the carrier, as it keeps an `adopt`'s fix by hand
/// ([`ReleaseReading::measured`]); it does not descend from the release, so
/// its push takes the fast-forward recipe. Read as a member, the first
/// plain commit would be moved, dropped or named stale, and a composition
/// on it would leave out each plain commit between it and the release; no
/// plain commit is ever a member or a parent of such a write.
pub fn read_release_in_hand(
    repo: &Repo,
    (ledger, release): (&[Entry], &str),
    (writes, commit): (&EarlierWrites, &CommitId),
    base: Option<&CommitId>,
) -> Result<ReleaseReading, jj::JjError> {
    let plain_records = writes.plain.iter().map(|plain| {
        (
            plain,
            &plain.release.commit,
            plain.inherited_predecessor.is_some(),
        )
    });
    if let Some(plain) = record_in_hand(repo, commit, plain_records)? {
        let members = plain_members(repo, (ledger, release), (writes, plain), base)?;
        return Ok(ReleaseReading {
            members,
            merged: 0,
            carriers: Vec::new(),
            kept: Some(RecordedPlainRelease {
                commit: commit.clone(),
                carrier: plain.release.carrier.clone(),
            }),
            inherited_predecessor: plain.inherited_predecessor.clone(),
        });
    }
    let mut reading = read_release(repo, (writes, commit))?;
    let events: Vec<(&Entry, RecordedWrite)> = recorded_write_events(ledger, release).collect();
    let own = record_in_hand(
        repo,
        commit,
        events.iter().map(|(event, write)| {
            (
                *event,
                &write.commit,
                inherited_predecessor(event).is_some(),
            )
        }),
    )?;
    let mut predecessor = own.and_then(inherited_predecessor);
    if own.is_none() && predecessor.is_none() {
        predecessor = events
            .iter()
            .filter(|(_, write)| reading.carriers.contains(&write.commit))
            .find_map(|(event, _)| inherited_predecessor(event));
    }
    if let Some(predecessor) = &predecessor {
        repo.resolve_commit(predecessor.as_str())?;
    }
    let candidates = match own {
        Some(event) => recorded_write_members(event, release),
        None => listed_by_carriers(repo, (ledger, release), &reading.carriers, base)?,
    };
    // A rewrite preserves the written carrier's declared membership. This is
    // a listing reference, not an invented parent of the rewritten commit.
    let recorded_carriers: Vec<_> = own
        .filter(|_| predecessor.is_some())
        .into_iter()
        .flat_map(recorded_write_parents)
        .filter(|parent| !candidates.contains(parent))
        .collect();
    let mut kept: Vec<CommitId> = Vec::new();
    for member in candidates {
        if reading.members.contains(&member)
            || reading.carriers.contains(&member)
            || kept.contains(&member)
        {
            continue;
        }
        if let Err(error) = repo.resolve_commit(member.as_str()) {
            if predecessor.is_some() {
                return Err(error);
            }
            continue;
        }
        if holds_kept_member(
            repo,
            reading
                .carriers
                .iter()
                .chain(&recorded_carriers)
                .chain(predecessor.as_ref()),
            base,
            &member,
        )? && !repo
            .standing_rewrites_of(&member)?
            .iter()
            .any(|rewrite| reading.members.contains(rewrite))
        {
            kept.push(member);
        }
    }
    reading.members.extend(kept);
    reading.inherited_predecessor = predecessor;
    Ok(reading)
}

/// The record of the release in hand at `commit` among `records`, each a
/// record beside the commit it records and whether it keeps an inherited
/// predecessor ([`inherited_predecessor`]): the first at `commit`; else the
/// first that keeps one, whose commit this repository holds and that
/// `commit` stands for as a rewrite ([`Repo::standing_rewrites_of`]), as a
/// member rewrite after a Historical record moves the release
/// ([`read_release_in_hand`]). `None` where no record is either.
fn record_in_hand<'c, T>(
    repo: &Repo,
    commit: &CommitId,
    records: impl Iterator<Item = (T, &'c CommitId, bool)> + Clone,
) -> Result<Option<T>, jj::JjError> {
    if let Some((record, _, _)) = records.clone().find(|(_, at, _)| *at == commit) {
        return Ok(Some(record));
    }
    for (record, at, inherited) in records {
        if inherited
            && repo.resolve_commit(at.as_str()).is_ok()
            && repo.standing_rewrites_of(at)?.contains(commit)
        {
            return Ok(Some(record));
        }
    }
    Ok(None)
}

/// Editable members of a recorded release of plain commits
/// ([`read_release_in_hand`]).
///
/// An inherited plain record continues its carrier's current members that
/// its evidence keeps. Where the carrier and members are held, separate
/// listing obligations are not editable members. Unheld evidence retains the
/// ordinary reading, including unread IDs.
fn plain_members(
    repo: &Repo,
    (ledger, release): (&[Entry], &str),
    (writes, plain): (&EarlierWrites, &PlainRecord),
    base: Option<&CommitId>,
) -> Result<Vec<CommitId>, jj::JjError> {
    if let Some(predecessor) = &plain.inherited_predecessor {
        repo.resolve_commit(predecessor.as_str())?;
        let carrier = &plain.release.carrier;
        if carrier != &plain.release.commit
            && repo.resolve_commit(carrier.as_str()).is_ok()
            && plain
                .members
                .iter()
                .all(|member| repo.resolve_commit(member.as_str()).is_ok())
            && repo.is_ancestor(carrier, &plain.release.commit)?
        {
            let mut reading =
                read_release_in_hand(repo, (ledger, release), (writes, carrier), base)?;
            reading
                .members
                .retain(|member| plain.members.contains(member));
            return Ok(reading.members);
        }
    }
    let mut members = Vec::with_capacity(plain.members.len());
    for member in &plain.members {
        if repo.resolve_commit(member.as_str()).is_err()
            || holds_kept_member(repo, [&plain.release.carrier], base, member)?
        {
            members.push(member.clone());
        }
    }
    Ok(members)
}

/// The members that the writes of `carriers`, the carriers of a release
/// that no event records yet, list ([`RecordedCut::lists`]) and that are not
/// still removed: the newest recorded write of `release` is that carrier's
/// write, or lists the member too. They are the candidate kept members of
/// that release ([`read_release_in_hand`]). A member that a write after the
/// carrier's removed, and no later write lists again, is still removed, so
/// it brings no dropped member back; a carrier that no event records lists
/// none, and so does each member this repository does not hold. `base` is
/// the release's base, which [`RecordedCut::lists`] reads.
fn listed_by_carriers(
    repo: &Repo,
    (ledger, release): (&[Entry], &str),
    carriers: &[CommitId],
    base: Option<&CommitId>,
) -> Result<Vec<CommitId>, jj::JjError> {
    let Some((newest_event, newest)) = recorded_write_events(ledger, release).next() else {
        return Ok(Vec::new());
    };
    let newest_members = recorded_write_members(newest_event, release);
    let newest_parents = recorded_write_parents(newest_event);
    let newest_predecessor = inherited_predecessor(newest_event);
    let mut listed: Vec<CommitId> = Vec::new();
    for carrier in carriers {
        let found =
            recorded_write_events(ledger, release).find(|(_, write)| write.commit == *carrier);
        let Some((event, _)) = found else { continue };
        let members = recorded_write_members(event, release);
        let parents = recorded_write_parents(event);
        let predecessor = inherited_predecessor(event);
        for member in &members {
            if listed.contains(member) || repo.resolve_commit(member.as_str()).is_err() {
                continue;
            }
            if !write_lists(
                repo,
                (&members, &parents, predecessor.as_ref()),
                base,
                member,
            )? {
                continue;
            }
            if newest.commit == *carrier
                || write_lists(
                    repo,
                    (
                        &newest_members,
                        &newest_parents,
                        newest_predecessor.as_ref(),
                    ),
                    base,
                    member,
                )?
            {
                listed.push(member.clone());
            }
        }
    }
    Ok(listed)
}

/// Whether a release holds `member`, a member its record keeps without
/// merging it as a parent, as a member ([`read_release_in_hand`]).
///
/// It does where one of `carriers`, the release's carriers (for the record
/// of a release of plain commits, its carrier), holds it in its history,
/// and `base`, the release's base ([`read_release_in_hand`]), does not hold
/// it: a kept member the base holds has landed, and one that upstream
/// merged after the base is still a member, as a member parent is, until a
/// rebase moves the base past it. No base, where the trunk does not
/// resolve, holds none. A carrier this repository does not hold is read as
/// holding it: nothing here reads its history. `member` is a commit this
/// repository holds.
pub fn holds_kept_member<'c>(
    repo: &Repo,
    carriers: impl IntoIterator<Item = &'c CommitId>,
    base: Option<&CommitId>,
    member: &CommitId,
) -> Result<bool, jj::JjError> {
    for carrier in carriers {
        if repo.resolve_commit(carrier.as_str()).is_err() || repo.is_ancestor(member, carrier)? {
            let landed = base
                .map(|base| repo.is_ancestor(member, base))
                .transpose()?;
            return Ok(!landed.unwrap_or(false));
        }
    }
    Ok(false)
}

#[cfg(test)]
mod carrier_tests {
    use std::path::{Path, PathBuf};

    use super::{CommitId, EarlierWrites, Entry, Kind, RecordedParent, carrier_label};
    use crate::config::test_support::run_jj;
    use crate::jj::Repo;

    const RELEASE: &str = "integration";

    /// A cut or edit event of `subject` that names `commit` first in its
    /// evidence, as both writers record it.
    pub(super) fn event(subject: &str, text: String, commit: &CommitId) -> Entry {
        Entry {
            ts: "2026-11-15T00:00:00Z".to_owned(),
            owner: "test".to_owned(),
            email: None,
            subject: Some(subject.to_owned()),
            kind: Kind::Event,
            disposition: None,
            statement: None,
            text,
            evidence: vec![commit.as_str().to_owned(), "member0000000".to_owned()],
            anchor: None,
            anchor_ref: None,
            pr: None,
            parents: vec![RecordedParent {
                commit: "member0000000".to_owned(),
                branches: vec!["feat/member".to_owned()],
            }],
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

    /// A repository holding one commit on the root per name, each bookmarked
    /// by its name, with the working copy moved off them.
    fn repository(directory: &Path, names: &[&str]) -> PathBuf {
        let path = directory.join("repo");
        run_jj(
            directory,
            &["git", "init", path.to_str().expect("utf-8 path")],
        );
        for name in names {
            run_jj(&path, &["new", "-r", "root()", "-m", name]);
            run_jj(&path, &["bookmark", "create", name, "-r", "@"]);
        }
        run_jj(&path, &["new", "-r", "root()"]);
        path
    }

    pub(super) fn at(path: &Path, revision: &str) -> CommitId {
        Repo::open(path)
            .expect("open test repository")
            .resolve_commit(revision)
            .expect("resolve a fixture commit")
    }

    #[test]
    fn earlier_writes_and_a_rewrite_are_carriers_and_an_unrecorded_published_commit_is_not() {
        // Given: a recorded cut and two recorded edits of the release, the
        // second edit since reworded (its recorded id hidden, its rewrite
        // visible), and the publish remote at a fourth commit no event names.
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test directory");
        let path = repository(
            directory.path(),
            &["member", "cut", "edit", "published", "reworded"],
        );
        let (member, cut, edit) = (at(&path, "member"), at(&path, "cut"), at(&path, "edit"));
        let (published, recorded) = (at(&path, "published"), at(&path, "reworded"));
        let entries = [
            event(
                RELEASE,
                format!(
                    "cut {RELEASE} as {} with 1 parent(s): feat/member",
                    cut.short()
                ),
                &cut,
            ),
            event(
                RELEASE,
                format!(
                    "edited {RELEASE} as {} with 1 parent(s): included x",
                    edit.short()
                ),
                &edit,
            ),
            event(
                RELEASE,
                format!(
                    "edited {RELEASE} as {} with 1 parent(s): included y",
                    recorded.short()
                ),
                &recorded,
            ),
        ];
        run_jj(
            &path,
            &["describe", "-r", "reworded", "-m", "reworded again"],
        );
        let rewrite = at(&path, "reworded");
        assert_ne!(rewrite, recorded, "the describe rewrote the recorded edit");
        let parents = [
            member,
            cut.clone(),
            edit.clone(),
            published.clone(),
            rewrite.clone(),
        ];
        let opened = Repo::open(&path).expect("open test repository");

        // When: the release's parents are read for carriers.
        let found = EarlierWrites::read(&opened, RELEASE, &entries, Some(&published))
            .expect("read earlier writes")
            .carriers(&parents);

        // Then: the cut, the edit and the rewrite of the reworded edit are
        // each one, in the release's parent order; the member is not, and
        // nor is the published commit, a release on its own parents that no
        // event records.
        assert_eq!(found, [cut, edit, rewrite]);
    }

    #[test]
    fn a_published_commit_no_event_records_is_a_carrier_only_over_earlier_writes_or_no_record() {
        // Given: a recorded cut; a release published by hand on its own
        // parents, which no event records; and a resolution made on top of
        // the cut, which no event records either.
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test directory");
        let path = repository(directory.path(), &["member", "cut", "published"]);
        run_jj(&path, &["new", "-r", "cut", "-m", "a resolution on top"]);
        run_jj(&path, &["bookmark", "create", "resolution", "-r", "@"]);
        run_jj(&path, &["new", "-r", "root()"]);
        let (cut, published) = (at(&path, "cut"), at(&path, "published"));
        let resolution = at(&path, "resolution");
        let entries = [event(
            RELEASE,
            format!(
                "cut {RELEASE} as {} with 1 parent(s): feat/member",
                cut.short()
            ),
            &cut,
        )];
        let parents = [at(&path, "member"), published.clone(), resolution.clone()];
        let opened = Repo::open(&path).expect("open test repository");

        // When: the release's parents are read for carriers with the publish
        // remote at the release published by hand, then at the resolution;
        // then at the release published by hand with no event of the name.
        let carriers = |entries: &[Entry], remote: &CommitId| {
            EarlierWrites::read(&opened, RELEASE, entries, Some(remote))
                .expect("read earlier writes")
                .carriers(&parents)
        };

        // Then: the release published by hand is no carrier; the resolution,
        // whose every parent is the recorded cut, is one; and where the
        // ledger records no write of the name, the publish remote's commit
        // is one.
        assert_eq!(carriers(&entries, &published), Vec::<CommitId>::new());
        assert_eq!(carriers(&entries, &resolution), [resolution]);
        assert_eq!(carriers(&[], &published), [published]);
    }

    #[test]
    fn a_copy_that_keeps_a_recorded_change_id_is_a_carrier_where_the_write_is_absent() {
        // Given: a cut this repository never held, recorded with the change
        // id of a commit it does hold (a fast-forward copy of the cut, pushed
        // from another clone), and a member no event names.
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test directory");
        let path = repository(directory.path(), &["member", "copy"]);
        let (member, copy) = (at(&path, "member"), at(&path, "copy"));
        let opened = Repo::open(&path).expect("open test repository");
        let change = opened.change_id_of(copy.as_str()).expect("read change id");
        let absent = CommitId::new("f".repeat(40));
        assert!(opened.resolve_commit(absent.as_str()).is_err());
        let entries = [event(
            RELEASE,
            format!(
                "cut {RELEASE} as {} (change {}) with 1 parent(s): feat/member",
                absent.short(),
                change.short()
            ),
            &absent,
        )];

        // When: the release's parents are read for carriers, the publish
        // remote holding no ref of the name.
        let found = EarlierWrites::read(&opened, RELEASE, &entries, None)
            .expect("read earlier writes")
            .carriers(&[member, copy.clone()]);

        // Then: the copy is a carrier by its change id; the member is not.
        assert_eq!(found, [copy]);
    }

    #[test]
    fn a_member_a_bare_commit_and_another_releases_write_are_not_carriers() {
        // Given: a write recorded under another release name, and a member
        // and a bare commit no event names as a write.
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test directory");
        let path = repository(directory.path(), &["feat/member", "bare", "other"]);
        let (member, bare, other) = (
            at(&path, "feat/member"),
            at(&path, "bare"),
            at(&path, "other"),
        );
        run_jj(&path, &["bookmark", "delete", "bare"]);
        let entries = [event(
            "release/2026-08-04",
            format!(
                "cut release/2026-08-04 as {} with 1 parent(s): feat/member",
                other.short()
            ),
            &other,
        )];
        let parents = [member, bare, other];
        let opened = Repo::open(&path).expect("open test repository");

        // When: the release's parents are read for carriers, its publish
        // remote holding no ref of the name.
        let found = EarlierWrites::read(&opened, RELEASE, &entries, None)
            .expect("read earlier writes")
            .carriers(&parents);

        // Then: none of them is a carrier.
        assert_eq!(found, Vec::<CommitId>::new());
    }

    #[test]
    fn a_carrier_is_labelled_as_an_earlier_write_of_its_release() {
        assert_eq!(
            carrier_label(RELEASE),
            "integration earlier write (carrier, not a member)"
        );
    }

    #[test]
    fn a_parent_recorded_with_the_carrier_label_is_a_carrier_and_one_recorded_as_a_member_is_not() {
        // Given: an adopt event of the release whose parent set lists a
        // pushed resolution with the carrier label, and no event recording
        // that resolution as a write.
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test directory");
        let path = repository(directory.path(), &["member", "adopted", "pushed"]);
        let (member, adopted, pushed) = (
            at(&path, "member"),
            at(&path, "adopted"),
            at(&path, "pushed"),
        );
        let mut adopt = event(
            RELEASE,
            format!(
                "edited {RELEASE} as {} with 2 parent(s): adopted: a resolution",
                adopted.short()
            ),
            &adopted,
        );
        adopt.parents = vec![
            RecordedParent {
                commit: member.as_str().to_owned(),
                branches: vec!["feat/member".to_owned()],
            },
            RecordedParent {
                commit: pushed.as_str().to_owned(),
                branches: vec![carrier_label(RELEASE)],
            },
        ];
        let opened = Repo::open(&path).expect("open test repository");
        let parents = [member, pushed.clone()];

        // When: the release's parents are read for carriers.
        let found = EarlierWrites::read(&opened, RELEASE, std::slice::from_ref(&adopt), None)
            .expect("read earlier writes")
            .carriers(&parents);

        // Then: the labelled parent is a carrier.
        assert_eq!(found, vec![pushed]);

        // When (control): the same parent is recorded under a member's branch.
        if let Some(labelled) = adopt.parents.get_mut(1) {
            labelled.branches = vec!["feat/pushed".to_owned()];
        }
        let found = EarlierWrites::read(&opened, RELEASE, std::slice::from_ref(&adopt), None)
            .expect("read earlier writes")
            .carriers(&parents);

        // Then: it is a member.
        assert_eq!(found, Vec::<CommitId>::new());
    }
}

#[cfg(test)]
mod unchecked_mark_tests {
    use super::{
        CommitId, RecordedWrite, RecordedWriteKind, carrier_tests::event, recorded_write_events,
        unchecked_mark,
    };
    use crate::commands::release::{InHandWrite, NoMatch, Unchecked, unchecked_suffix};

    /// An edit event of `integration` whose text says `delta`, then its
    /// parents, then `suffix`, as an edit event (`edit_event`) holds one.
    fn edited(delta: &str, suffix: &str) -> crate::ledger::Entry {
        let commit = CommitId::new("a".repeat(40));
        event(
            "integration",
            format!(
                "edited integration as {} (change kkkkkkkkkkkk) with 1 parent(s): {delta}; \
                 parents: feat/x@bbbbbbbbbbbb{suffix}",
                commit.short()
            ),
            &commit,
        )
    }

    #[test]
    fn a_reason_holding_the_delimiter_is_no_mark_and_a_written_mark_is() {
        // Given: an include and an adopt whose caller's reason holds the
        // delimiter, with a reason a write marks and with one it does not,
        // and an event that ends with the delimiter and no written reason.
        let unmarked = [
            edited("included feat/x (x; unchecked: y)", ""),
            edited("included feat/x (renumber; unchecked: W absent)", ""),
            edited("included feat/x (renumber; unchecked: no record)", ""),
            edited(
                "adopted: replaces the recorded cut 0123456789ab; why: renumber; unchecked: \
                 no match",
                "",
            ),
            edited("included feat/x", "; unchecked: y"),
            // An `--allow-loss` reason sits after the delta, before the
            // parents, so one that ends with a mark is no mark.
            edited(
                "dropped feat/d: x; lost: CHANGELOG.md (feat/a: 1 line(s)); why lost: r; \
                 unchecked: no record",
                "",
            ),
        ];

        // Then: none reads as marked.
        for entry in &unmarked {
            assert_eq!(unchecked_mark(entry), None, "{}", entry.text);
        }

        // Given: the same include written over each release knives could not
        // check, a name the ledger records no write of included, its mark
        // written as every write writes it.
        let write = RecordedWrite {
            kind: RecordedWriteKind::Cut,
            commit: CommitId::new("c".repeat(40)),
        };
        let cases = [
            (
                InHandWrite::Unchecked(Unchecked::WriteAbsent(write.clone())),
                "W absent",
            ),
            (
                InHandWrite::Unchecked(Unchecked::NoMatch(NoMatch::Members)),
                "no match",
            ),
            (InHandWrite::NoRecord, "no record"),
            (
                InHandWrite::Unchecked(Unchecked::Inherited {
                    write: write.clone(),
                    reason: "no match".to_owned(),
                }),
                "no match",
            ),
            (
                InHandWrite::Unchecked(Unchecked::Inherited {
                    write,
                    reason: "no record".to_owned(),
                }),
                "no record",
            ),
        ];
        for (standing, reason) in cases {
            let suffix = unchecked_suffix(&standing);
            let marked = edited("included feat/x (x; unchecked: y)", &suffix);

            // Then: it reads as marked, with the reason written.
            assert_eq!(unchecked_mark(&marked), Some(reason), "{}", marked.text);
        }

        // And: a write over a release knives checked carries no mark.
        let checked = edited("included feat/x", &unchecked_suffix(&InHandWrite::Recorded));
        assert_eq!(unchecked_mark(&checked), None, "{}", checked.text);

        // And: an `--allow-loss` reason that holds `; parents: x` leaves
        // knives' own parents the last `; parents: `, which every reader of
        // the text takes; the event still reads as an edit of its commit.
        let loss = edited(
            "dropped feat/d: x; lost: CHANGELOG.md (feat/a: 1 line(s)); why lost: see; parents: x",
            "",
        );
        assert_eq!(
            loss.text
                .rsplit_once("; parents: ")
                .map(|(_, parents)| parents),
            Some("feat/x@bbbbbbbbbbbb")
        );
        assert_eq!(unchecked_mark(&loss), None, "{}", loss.text);
        let write = recorded_write_events(std::slice::from_ref(&loss), "integration")
            .map(|(_, write)| write)
            .next();
        assert_eq!(
            write,
            Some(RecordedWrite {
                kind: RecordedWriteKind::Edit,
                commit: CommitId::new("a".repeat(40)),
            })
        );
    }
}

#[cfg(test)]
mod withdrawn_tests {
    use super::{
        CommitId, Entry, RecordedParent, RecordedWriteKind, Withdrawn, carrier_label,
        carrier_tests::event, last_recorded_cut, last_recorded_parents, recorded_writes,
        withdrawal_text,
    };

    const RELEASE: &str = "integration";

    fn commit(digit: char) -> CommitId {
        CommitId::new(digit.to_string().repeat(40))
    }

    /// A cut of [`RELEASE`] at `created`, whose parents are `member0000000`
    /// and, where given, `carrier`, labelled as a carrier.
    fn cut(created: &CommitId, carrier: Option<&CommitId>) -> Entry {
        let mut entry = event(
            RELEASE,
            format!(
                "cut {RELEASE} as {} with 1 parent(s): feat/member",
                created.short()
            ),
            created,
        );
        if let Some(carrier) = carrier {
            entry.evidence.push(carrier.as_str().to_owned());
            entry.parents.push(RecordedParent {
                commit: carrier.as_str().to_owned(),
                branches: vec![carrier_label(RELEASE)],
            });
        }
        entry
    }

    /// The withdrawal of `w`, a cut of [`RELEASE`], that names `p`, the
    /// published commit, with `id` as the withdrawn write's commit.
    fn withdrawal(w: &CommitId, id: &str, p: &CommitId) -> Entry {
        let mut entry = event(
            RELEASE,
            withdrawal_text(RELEASE, (RecordedWriteKind::Cut, w), ("origin", p)),
            w,
        );
        entry.evidence = vec![id.to_owned(), p.as_str().to_owned()];
        entry.parents.clear();
        entry
    }

    #[test]
    fn a_withdrawn_write_is_never_written_and_a_labelled_carrier_is_no_member() {
        // Given: a cut A, a cut W, and a withdrawal of W that names P, the
        // published commit; then a cut of P with A as a labelled carrier.
        let (a, w, p) = (commit('a'), commit('b'), commit('c'));
        let before = [cut(&a, None), cut(&w, None), withdrawal(&w, w.as_str(), &p)];

        // Then: W is no write and no previous cut; A is.
        assert_eq!(
            recorded_writes(&before, RELEASE)
                .map(|write| write.commit)
                .collect::<Vec<_>>(),
            std::slice::from_ref(&a)
        );
        assert_eq!(
            last_recorded_cut(&before, Some(RELEASE)).map(|cut| cut.commit),
            Some(a.clone())
        );
        assert_eq!(
            last_recorded_parents(&before, RELEASE),
            cut(&a, None).parents.as_slice()
        );

        // And: once P is cut with A as its carrier, P is the previous cut,
        // and its members leave A out.
        let mut after = before.to_vec();
        after.push(cut(&p, Some(&a)));
        let recorded = last_recorded_cut(&after, None).expect("a recorded cut");
        assert_eq!(recorded.commit, p);
        assert_eq!(recorded.members, [CommitId::new("member0000000")]);

        // And (control): without the withdrawal, W is the newest write.
        let unwithdrawn = [cut(&a, None), cut(&w, None)];
        assert_eq!(
            recorded_writes(&unwithdrawn, RELEASE)
                .next()
                .map(|write| write.commit),
            Some(w.clone())
        );

        // And: a withdrawal whose id is shorter than a short commit
        // withdraws nothing; one of 12 characters withdraws its write.
        for (length, withdrawn) in [(11, false), (12, true)] {
            let id = w.as_str().get(..length).expect("a short id");
            let entries = [cut(&a, None), cut(&w, None), withdrawal(&w, id, &p)];
            assert_eq!(
                Withdrawn::read(&entries).withdraws(RELEASE, &w),
                withdrawn,
                "{id}"
            );
        }
    }
}

#[cfg(test)]
mod adopted_fix_tests {
    use std::collections::HashSet;

    use super::{
        AdoptedFixFiles, CommitId, TEXT_PATH_PIECES, adopt_replaces, adopted_fix_replaces,
        adopted_fix_text, carrier_tests::event,
    };
    use crate::ledger::{Entry, FixChange, FixFile};

    /// The files that `entry` names as its fix by hand, as an `adopt` event
    /// of `release` ([`adopted_fix_text`]).
    fn named_files(entry: &Entry, release: &str) -> AdoptedFixFiles {
        adopted_fix_text(entry, release).files()
    }

    /// An `adopt` event of `integration` whose delta after its baseline says
    /// `parts`, as `adopt` writes one.
    fn adopted(parts: &str) -> Entry {
        let commit = CommitId::new("a".repeat(40));
        event(
            "integration",
            format!(
                "edited integration as {} (change kkkkkkkkkkkk) with 2 parent(s): adopted: \
                 replaces the recorded cut 0123456789ab; measured against the recorded cut \
                 0123456789ab; {parts}; parents: feat/x@bbbbbbbbbbbb, feat/y@cccccccccccc",
                commit.short()
            ),
            &commit,
        )
    }

    #[test]
    fn an_adopt_event_names_the_files_of_its_fix_and_no_other_event_does() {
        // Given: adopts that resolved files by hand, changed files beyond the
        // baseline's conflicts with a reason that holds both separators, or
        // with no reason, or both; and an adopt that changed no file.
        let cases = [
            (
                "resolved by hand: a.txt, dir/b.txt",
                vec!["a.txt", "a.txt, dir/b.txt", "dir/b.txt"],
            ),
            (
                "changed beyond the baseline's conflicts: fix.txt (why: a fix, by hand; again)",
                vec!["fix.txt"],
            ),
            (
                "resolved by hand: a.txt; changed beyond the baseline's conflicts: c.txt, d.txt \
                 (why: both); carriers: 0123456789ab",
                vec!["a.txt", "c.txt", "c.txt, d.txt", "d.txt"],
            ),
            (
                "changed beyond the baseline's conflicts: e.txt; carriers: 0123456789ab",
                vec!["e.txt"],
            ),
            (
                "resolved by hand: f.txt; why: a fix, g.txt; carriers: 0123456789ab",
                vec!["f.txt"],
            ),
            ("why: nothing changed", Vec::new()),
        ];

        for (parts, files) in cases {
            let entry = adopted(parts);

            // Then: each names every path that its text may name as a file
            // of its fix, as two files joined by `, ` may be one path that
            // holds it, and never a word of its reason, its carriers or its
            // parents; and it names the write it replaced exactly when it
            // names a file.
            let named = named_files(&entry, "integration");
            assert_eq!(named.files, files, "{parts}");
            assert_eq!(named.from_text, !files.is_empty(), "{parts}");
            assert_eq!(
                adopted_fix_replaces(&entry, "integration").is_some(),
                !files.is_empty(),
                "{parts}"
            );
            // And: another release's name reads no fix in it.
            assert_eq!(
                named_files(&entry, "release/2026-08-04"),
                AdoptedFixFiles::default()
            );
        }
    }

    #[test]
    fn an_adopt_event_names_the_write_it_replaced_whether_or_not_it_recorded_a_fix() {
        // Given: an adopt that resolved a file by hand; one that changed no
        // file, as a fast-forward onto a published commit is adopted; one an
        // older knives wrote with no baseline; and an `include`.
        let commit = CommitId::new("a".repeat(40));
        let edited = |delta: &str| {
            event(
                "integration",
                format!(
                    "edited integration as {} (change kkkkkkkkkkkk) with 1 parent(s): {delta}; \
                     parents: feat/x@bbbbbbbbbbbb",
                    commit.short()
                ),
                &commit,
            )
        };
        let cases = [
            (adopted("resolved by hand: a.txt"), Some("0123456789ab")),
            (
                adopted("why: onto the published head; carriers: cccccccccccc"),
                Some("0123456789ab"),
            ),
            (
                edited("adopted: replaces the recorded edit 1123456789ab; why: renumber"),
                Some("1123456789ab"),
            ),
            (edited("included feat/x (replaces the cut)"), None),
        ];

        for (entry, replaced) in cases {
            // Then: each adopt names the write it replaced, and the include
            // names none; another release's name reads none in any.
            assert_eq!(
                adopt_replaces(&entry, "integration"),
                replaced,
                "{}",
                entry.text
            );
            assert_eq!(adopt_replaces(&entry, "release/2026-08-04"), None);
        }
    }

    #[test]
    fn an_adopt_events_list_names_each_path_whole_where_its_text_names_pieces() {
        // Given: an adopt that resolved `x, y.txt` by hand and changed
        // `x (why: y.txt` beyond its baseline's conflicts, whose text names
        // both; once with its `fix_files` list, and once without it, as a
        // knives from before the list writes the event.
        let older = adopted(
            "resolved by hand: x, y.txt; changed beyond the baseline's conflicts: x (why: y.txt \
             (why: a fix)",
        );
        let listed = Entry {
            fix_files: vec![
                FixFile {
                    path: "x, y.txt".to_owned(),
                    change: FixChange::Resolved,
                },
                FixFile {
                    path: "x (why: y.txt".to_owned(),
                    change: FixChange::Beyond,
                },
            ],
            ..older.clone()
        };

        // When: each event's files are read.
        let whole = named_files(&listed, "integration");
        let pieces = named_files(&older, "integration");

        // Then: the list gives each path whole; the text gives every path
        // that it may name, each whole path among them, and says that it
        // read them from the text.
        assert_eq!(whole.files, ["x, y.txt", "x (why: y.txt"]);
        assert!(!whole.from_text);
        assert_eq!(pieces.files, ["x", "x, y.txt", "y.txt", "x (why: y.txt"]);
        assert!(pieces.from_text);
        assert_eq!(
            adopted_fix_replaces(&listed, "integration"),
            adopted_fix_replaces(&older, "integration")
        );
    }

    #[test]
    fn an_older_adopt_events_long_list_reads_at_most_sixteen_paths_for_each_of_its_pieces() {
        // Given: an adopt of 3,000 files, of a path that joins 16 pieces with
        // `, ` and of one that joins 17, whose text names them in one list,
        // as a knives from before the `fix_files` list writes it.
        let many: Vec<String> = (0..3000).map(|file| format!("f{file:04}.txt")).collect();
        let joined = |prefix: char, pieces: usize| {
            (1..=pieces)
                .map(|piece| format!("{prefix}{piece:02}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (sixteen, seventeen) = (joined('p', 16), joined('q', 17));
        let entry = adopted(&format!(
            "changed beyond the baseline's conflicts: {}, {sixteen}, {seventeen} (why: a fix)",
            many.join(", ")
        ));
        let pieces = many.len() + 16 + 17;

        // When: its files are read.
        let named = named_files(&entry, "integration");

        // Then: they are at most 16 paths for each piece of the list, each
        // once, and they hold each file that joins 16 pieces or fewer, but
        // not the path that joins 17.
        assert!(named.from_text);
        assert!(
            named.files.len() <= pieces * TEXT_PATH_PIECES,
            "{} paths",
            named.files.len()
        );
        let read: HashSet<&str> = named.files.iter().map(String::as_str).collect();
        assert_eq!(read.len(), named.files.len());
        for file in many.iter().chain(std::iter::once(&sixteen)) {
            assert!(read.contains(file.as_str()), "{file}");
        }
        assert!(!read.contains(seventeen.as_str()));
    }

    #[test]
    fn an_older_adopt_events_lists_end_at_its_last_parents_and_its_last_reason() {
        // Given: a resolved list that no other part follows, a path that
        // holds `; parents: ` among its files, as every event ends at its
        // last `; parents: `; and a text with no resolved list, whose list
        // changed beyond the baseline's conflicts reads up to its last
        // ` (why: `, a path that holds `; why: ` among its files.
        for (parts, path) in [
            ("resolved by hand: notes/a, b.txt", "notes/a, b.txt"),
            (
                "resolved by hand: notes/a; parents: b.md",
                "notes/a; parents: b.md",
            ),
            (
                "changed beyond the baseline's conflicts: notes/a; why: b.md (why: kept the fix); \
                 carriers: 0123456789ab",
                "notes/a; why: b.md",
            ),
        ] {
            // When: its files are read.
            let entry = adopted(parts);

            // Then: the path is among them.
            assert!(
                named_files(&entry, "integration")
                    .files
                    .iter()
                    .any(|file| file == path),
                "{parts}"
            );
        }
    }

    #[test]
    fn names_reads_a_text_adopts_own_file_whole_and_no_embedded_other() {
        // Given: a text adopt that resolved a file by hand whose name holds a
        // list-ending marker, and one changed beyond the conflicts whose name
        // holds a multi-byte character.
        let entry = adopted(
            "resolved by hand: repair; why: keep.txt; changed beyond the baseline's conflicts: \
             café.txt (why: a repair)",
        );
        let fix = adopted_fix_text(&entry, "integration");

        // Then: it names each own file whole, from the resolved list and the
        // beyond list alike, a marker-bearing and a multi-byte name included.
        assert!(fix.names("repair; why: keep.txt"), "resolved marker name");
        assert!(fix.names("café.txt"), "beyond multi-byte name");

        // And: it does not name a file it did not change where the name is a
        // substring at no separator boundary. The check for a path embedded
        // inside a multi-byte character must not panic.
        assert!(
            !fix.names("é.txt"),
            "embedded in café.txt, no left boundary"
        );
        assert!(!fix.names("other.txt"), "absent");
        // The marker in `repair; why: keep.txt` reads as a separator, so the
        // match reads `keep.txt` as named too: an extra file where the text is
        // ambiguous, which a stand-in clone charges and refuses over, never
        // one less.
        assert!(fix.names("keep.txt"), "over-read at the `why: ` boundary");
    }

    #[test]
    fn names_does_not_split_a_multi_byte_character_when_a_match_is_rejected() {
        // Given: a text adopt that resolved `pré.txt` by hand, which holds the
        // inherited path `é.txt` as a substring starting inside `pr`.
        let entry = adopted("resolved by hand: pré.txt");
        let fix = adopted_fix_text(&entry, "integration");

        // Then: the inherited `é.txt` is not named, and the search past its
        // rejected occurrence advances over the whole `é` without panicking.
        assert!(!fix.names("é.txt"), "{entry:?}");
        assert!(fix.names("pré.txt"), "{entry:?}");
    }

    #[test]
    fn names_reads_a_resolved_only_marker_name_the_parsed_list_would_cut_short() {
        // Given: a text adopt whose only list is the files resolved by hand,
        // one file whose name holds `; why: `, which the event's parsed list
        // ends at ([`RESOLVED_LIST_ENDS`]), with no beyond list after it. A
        // reader of the parsed list would read `repair` and miss the file.
        let entry = adopted("resolved by hand: repair; why: keep.txt; why: a repair");
        let fix = adopted_fix_text(&entry, "integration");

        // Then: the whole-text match reads the file whole, so a stand-in clone
        // holds the fix to it and does not drop it.
        assert!(fix.names("repair; why: keep.txt"), "{entry:?}");
    }
}

#[cfg(test)]
mod reading_tests {
    use std::path::{Path, PathBuf};

    use super::{CommitId, EarlierWrites, ReleaseReading, carrier_tests::at, read_release};
    use crate::config::test_support::run_jj;
    use crate::jj::Repo;

    /// The first cut of series `old`: the release that the chain the test
    /// reads is made on.
    const PREVIOUS: &str = "release/old/2026-08-04";

    /// A commit on `parents`, described and bookmarked as `name`.
    fn commit(path: &Path, parents: &[&str], name: &str) {
        let mut args = vec!["new"];
        for parent in parents {
            args.extend(["-r", *parent]);
        }
        args.extend(["-m", name]);
        run_jj(path, &args);
        run_jj(path, &["bookmark", "create", name, "-r", "@"]);
    }

    /// A repository with the series base `old`, two branches on it, their
    /// flat first cut [`PREVIOUS`], three branches on that cut (`del`, `m6`
    /// and `m5`), and the chain `chain` made from them by hand, which is
    /// `merge(merge(merge(PREVIOUS, del), m6), m5)` through `inner1` and
    /// `inner2`.
    fn repository(directory: &Path) -> PathBuf {
        let path = directory.join("repo");
        run_jj(
            directory,
            &["git", "init", path.to_str().expect("utf-8 path")],
        );
        commit(&path, &["root()"], "old");
        commit(&path, &["old"], "fix/a");
        commit(&path, &["old"], "fix/b");
        commit(&path, &["fix/a", "fix/b"], PREVIOUS);
        for branch in ["del", "m6", "m5"] {
            commit(&path, &[PREVIOUS], branch);
        }
        commit(&path, &[PREVIOUS, "del"], "inner1");
        commit(&path, &["inner1", "m6"], "inner2");
        commit(&path, &["inner2", "m5"], "chain");
        run_jj(&path, &["new", "-r", "root()"]);
        path
    }

    fn commits(path: &Path, revisions: &[&str]) -> Vec<CommitId> {
        revisions
            .iter()
            .map(|revision| at(path, revision))
            .collect()
    }

    /// `revision` as it reads with no ledger.
    fn read(path: &Path, revision: &str) -> ReleaseReading {
        let repo = Repo::open(path).expect("open test repository");
        let writes = EarlierWrites::read(&repo, revision, &[], None).expect("read earlier writes");
        read_release(&repo, (&writes, &at(path, revision))).expect("read the release")
    }

    #[test]
    fn outside_a_stacked_series_a_release_reads_its_own_parents() {
        // Given: the chain.
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test directory");
        let path = repository(directory.path());

        // When: it is read.
        let reading = read(&path, "chain");

        // Then: its own parents are its members.
        assert_eq!(
            reading,
            ReleaseReading {
                members: commits(&path, &["inner2", "m5"]),
                merged: 2,
                carriers: Vec::new(),
                kept: None,
                inherited_predecessor: None,
            }
        );
    }
}

#[cfg(test)]
mod history_order_tests {
    use std::path::{Path, PathBuf};

    use super::{
        CommitId, Entry, ReleaseScheme, carrier_tests::at, carrier_tests::event, last_recorded_cut,
        ledger_as_of, newest_write_after, order_writes_by_history, recorded_writes,
    };
    use crate::config::test_support::run_jj;
    use crate::ids::BranchName;
    use crate::jj::Repo;

    const RELEASE: &str = "integration";

    /// A repository holding `a`, `b` on `a` and `c` on `b`, and `d` on the
    /// root, each described and bookmarked by its name.
    fn repository(directory: &Path) -> PathBuf {
        let path = directory.join("repo");
        run_jj(
            directory,
            &["git", "init", path.to_str().expect("utf-8 path")],
        );
        for (name, parent) in [("a", "root()"), ("b", "a"), ("c", "b"), ("d", "root()")] {
            run_jj(&path, &["new", "-r", parent, "-m", name]);
            run_jj(&path, &["bookmark", "create", name, "-r", "@"]);
        }
        run_jj(&path, &["new", "-r", "root()"]);
        path
    }

    /// A cut event of the release at `commit`.
    fn cut(commit: &CommitId) -> Entry {
        event(
            RELEASE,
            format!(
                "cut {RELEASE} as {} with 1 parent(s): feat/member",
                commit.short()
            ),
            commit,
        )
    }

    /// An edit event of the release at `commit`.
    fn edit(commit: &CommitId) -> Entry {
        event(
            RELEASE,
            format!(
                "edited {RELEASE} as {} with 1 parent(s): included x",
                commit.short()
            ),
            commit,
        )
    }

    #[test]
    fn a_write_recorded_after_a_newer_write_that_descends_from_it_reads_as_older() {
        // Given: the release's writes recorded as a cut of `a`, an edit of
        // `c`, another subject's event, an edit this repository does not
        // hold, a cut of `b` (in `c`'s history, recorded after it) and an
        // edit of `d`, in no other write's history.
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test directory");
        let path = repository(directory.path());
        let (a, b, c) = (at(&path, "a"), at(&path, "b"), at(&path, "c"));
        let apart = at(&path, "d");
        let absent = CommitId::new("f".repeat(40));
        let other = event("feat/other", "started".to_owned(), &apart);
        let ledger = vec![
            cut(&a),
            edit(&c),
            other.clone(),
            edit(&absent),
            cut(&b),
            edit(&apart),
        ];
        let opened = Repo::open(&path).expect("open test repository");

        // When: the fixed branch's writes are put in the order of their
        // history, and those of a dated series.
        let mut fixed = ledger.clone();
        order_writes_by_history(
            &opened,
            &ReleaseScheme::Fixed(BranchName::new(RELEASE)),
            &mut fixed,
        )
        .expect("order the fixed branch's writes");
        let mut dated = ledger.clone();
        order_writes_by_history(&opened, &ReleaseScheme::Dated, &mut dated)
            .expect("order a dated series' writes");

        // Then: the cut of `b` moves to just before the edit of `c`, which
        // descends from it, so `c` is newer than it and `b` is the previous
        // cut; the writes history cannot order keep the ledger's order after
        // them; the other subject's event keeps its index; a dated series'
        // writes keep the ledger's order.
        let newest_first: Vec<CommitId> = recorded_writes(&fixed, RELEASE)
            .map(|write| write.commit)
            .collect();
        assert_eq!(newest_first, [apart, absent, c, b.clone(), a]);
        assert_eq!(
            last_recorded_cut(&fixed, Some(RELEASE)).map(|recorded| recorded.commit),
            Some(b)
        );
        assert_eq!(fixed.get(2), Some(&other));
        assert_eq!(dated, ledger);
    }

    #[test]
    fn a_release_in_a_newer_writes_history_reads_the_ledger_as_of_the_write_it_follows() {
        // Given: a cut of `a`, another subject's event, an edit of `c` and an
        // edit this repository does not hold; `b`, between `a` and `c`, is
        // recorded by no event.
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test directory");
        let path = repository(directory.path());
        let (a, b, c) = (at(&path, "a"), at(&path, "b"), at(&path, "c"));
        let apart = at(&path, "d");
        let absent = CommitId::new("f".repeat(40));
        let other = event("feat/other", "started".to_owned(), &apart);
        let mut ledger = vec![cut(&a), other.clone(), edit(&c), edit(&absent)];
        let opened = Repo::open(&path).expect("open test repository");

        // When: `b`'s newer write and the ledger as of `b` are read.
        let newer = newest_write_after(&opened, (&ledger, RELEASE), &b).expect("read newer write");
        let follows = ledger_as_of(&opened, (&mut ledger, RELEASE), &b).expect("read the ledger");

        // Then: `c` is the newer write; `b` follows `a`; the writes after `a`
        // are set aside, held or not, and the other subject's event stays.
        assert_eq!(newer.map(|write| write.commit), Some(c));
        assert_eq!(follows.map(|write| write.commit), Some(a.clone()));
        assert_eq!(ledger, [cut(&a), other]);

        // When/Then: `d`, in no recorded write's history and with no
        // recorded write in its own, has no newer write and follows none, and
        // the ledger stays as it is.
        let before = ledger.clone();
        assert_eq!(
            newest_write_after(&opened, (&ledger, RELEASE), &apart).expect("read newer write"),
            None
        );
        assert_eq!(
            ledger_as_of(&opened, (&mut ledger, RELEASE), &apart).expect("read the ledger"),
            None
        );
        assert_eq!(ledger, before);
    }
}
