//! `knives release`: plan, cut, edit or repair a release.
//!
//! Everything here is a check, never a prompt. A CLI in a non-interactive agent
//! session has nobody to ask, so it decides from evidence and says what it
//! decided. Planning is the default because everything else here writes: a cut
//! names a composition, `include`, `drop`, `advance` and `rebase` change one,
//! and `adopt` records a release finished by hand as the name's newest write.
//! Every write leaves a conflict of only added release-log sections resolved
//! as their union, and refuses while the release in hand carries a change
//! knives did not write or adopt, printing the steps that record it. Every one
//! of them writes the release locally only, and none of them pushes it.
// allow: SIZE_OK: 5774 lines - the release lifecycle's plan, members, cut, edit, adopt refusals and remedies, audit, reap, and rebase operations, and the pull every one of them plans from, are one domain seam.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::bind::Fork;
use crate::cli::Exit;
use crate::config::{Registry, RepoEntry};
use crate::consumer_pins::{
    ConsumerHeadMemo, ConsumerPinSource, scan_consumer_for, scan_consumer_slug_with_heads,
};
use crate::detect::{
    BookmarkTips, Finding, FindingKind, RebaseOutcome, ReleaseParent, Subject, release_parents,
    stale_parents,
};
use crate::ids::{
    BookmarkRef, BranchName, CommitId, ReleaseScheme, RemoteName, RepoName, is_our_dated_cut,
    is_our_release, is_release_name,
};
use crate::jj::{self, Repo};
use crate::ledger::{Entry, Kind, Ledger, RecordedParent, inline_human_text};
use crate::own_lines::{Lost, LostKind, MemberLines, Reading, SkippedRange};
use crate::pins::{Pin, PinKind};
use crate::release_model::{
    BranchSuccessions, CompositionBaseline, ConsumerScan, EarlierWrites, LeftOut, MemberEvidence,
    MemberHistory, MemberSuccession, RecordedCut, RecordedWrite, SeriesWrite,
    StackedHistoryContext, carried_from_tips, double_cut_findings, last_recorded_parents,
    matched_write, member_history, member_parents, newest_release, read_release,
    read_release_in_hand, recorded_release_changes, release_refs_by_commit, repo_slug,
    trunk_positions,
};

/// Registered forge consumers and explicitly requested local checkout scans.
pub struct ConsumerInputs<'a> {
    pub slugs: &'a [String],
    pub locals: &'a [PathBuf],
    pub forge: &'a dyn ConsumerPinSource,
    pub cache_root: Option<&'a Path>,
    pub heads: &'a ConsumerHeadMemo,
}

impl std::fmt::Debug for ConsumerInputs<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConsumerInputs")
            .field("slugs", &self.slugs)
            .field("locals", &self.locals)
            .field("forge", &"<Forge>")
            .field("cache_root", &self.cache_root)
            .field("heads", self.heads)
            .finish()
    }
}

/// `fork`'s ledger entries, read after pulling them from every destination
/// `registry` gives the fork.
///
/// With them, the pull's problems and each entry or statement the read could
/// not fully read: what a release command decides from, so a write from it
/// refuses on any of them.
pub fn pulled_ledger(
    fork: &Fork<'_>,
    registry: &Registry,
) -> anyhow::Result<(Vec<Entry>, Vec<String>)> {
    let pulled = crate::ledger_sweep::pull(registry, &[&fork.upstream]);
    let read = Ledger::for_fork(fork).read()?;
    let mut problems = pulled.problems_for(&fork.upstream);
    problems.extend(read.problems);
    Ok((read.entries, problems))
}

/// What a release command asks the network for: the fork's ledger, pulled,
/// and each registered consumer's pins, read from the forge ([`fetch`]).
///
/// A release write asks for these before it takes its fork's lock, and reads
/// the rest under it ([`Fetched::plan`]), so a pull or a forge call that
/// stalls keeps no other writer of the fork waiting. Neither answer is the
/// fork's lock's to guard: another machine's entries come in by a pull
/// whichever lock is held here, and a consumer's pins are the consumer's.
/// Every recording command (a cut, `cut --at`, a fixed branch's record,
/// `cut --corrects`, `adopt`, the membership edits, and `release rebase` with
/// its drop of landed members) also releases that lock for the write's ref
/// push, then calls [`Fetched::plan`] again under it. Both plans reuse these
/// network answers.
#[derive(Debug)]
pub struct Fetched {
    /// What the pull could not bring.
    pulled: Vec<String>,
    /// Each registered consumer's scan, in the registry's order.
    scans: Vec<ConsumerScan>,
}

/// Every network call a release plan makes ([`Fetched`]).
///
/// It pulls `fork`'s ledger from every destination `registry` gives it, and
/// scans each consumer `consumers` registers on the forge. A pull that fails,
/// and a consumer that could not be read, are problems of the plan.
pub fn fetch(fork: &Fork<'_>, registry: &Registry, consumers: &ConsumerInputs<'_>) -> Fetched {
    let pulled =
        crate::ledger_sweep::pull(registry, &[&fork.upstream]).problems_for(&fork.upstream);
    Fetched {
        pulled,
        scans: scan_consumers(fork, consumers),
    }
}

impl Fetched {
    /// The release plan for `fork`, from its ledger and repository as they
    /// are now, with the consumer pins [`fetch`] read, and the ledger it was
    /// read from, with the writes of each fixed release branch in the order
    /// of their history ([`crate::release_model::order_writes_by_history`]).
    ///
    /// It is what a release command decides from; a writer reads it under its
    /// fork's lock, after the network, and decides from that ledger too:
    /// nothing writes the ledger before the writer's own event.
    ///
    /// A pull that failed is one of the plan's problems, and so is each entry
    /// or statement the ledger read could not fully read. The plan still
    /// answers from the entries this machine has, and a command that would
    /// write from it refuses, exactly as it does when a consumer could not be
    /// consulted: the drop guard checks a member against the newest recorded
    /// cut, and a stale ledger would check it against the wrong one.
    pub fn plan(
        &self,
        fork: &Fork<'_>,
        consumers: &ConsumerInputs<'_>,
    ) -> anyhow::Result<(Plan, Vec<Entry>)> {
        let read = Ledger::for_fork(fork).read()?;
        let repo = Repo::open(&fork.checkout.path)?;
        let mut ledger = read.entries;
        // A fixed branch's writes are read in the order of their history, so
        // the record of a release that a newer write descends from is never
        // the parent set a member is matched by, nor a writer's newest write
        // or previous cut.
        crate::release_model::order_writes_by_history(
            &repo,
            &fork.entry.release_scheme(),
            &mut ledger,
        )?;
        let mut plan = plan_scanned(fork, consumers, (&repo, &ledger), Some(self.scans.clone()))?;
        plan.problems.extend(self.pulled.iter().cloned());
        plan.problems.extend(read.problems);
        Ok((plan, ledger))
    }
}

/// Each consumer `consumers` registers on the forge, scanned for `fork`'s
/// release pins, in the registry's order.
fn scan_consumers(fork: &Fork<'_>, consumers: &ConsumerInputs<'_>) -> Vec<ConsumerScan> {
    let scheme = fork.entry.release_scheme();
    let slug = repo_slug(fork.entry);
    consumers
        .slugs
        .iter()
        .map(|consumer| {
            scan_consumer_slug_with_heads(
                consumers.forge,
                consumers.cache_root,
                &fork.checkout.path,
                consumer,
                slug.as_deref(),
                &scheme,
                consumers.heads,
            )
        })
        .collect()
}

/// What repairing this release would actually reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairEffect {
    /// At least one consumer follows the branch, so repairing in place reaches
    /// them and a new dated name is not required. A needless dated name burns
    /// the name and forces a re-pin nobody wanted.
    RepairInPlace,
    /// Every pin is frozen, so the next cut has to take a new dated suffix.
    NewDatedName,
    /// Nothing pins it, so either is safe.
    Unpinned,
}

/// What moving or editing `release` would reach, judged by the pins of that
/// release alone.
///
/// A pin is of this release when it names the branch, or when it freezes the
/// exact commit the publish remote holds for it (`published`). The second form
/// is how a lockfile written from an installed commit pins: `?rev=<sha>`, never
/// the release name. Judged by name alone, such a consumer read as no pin at
/// all, so the fork's only release could be edited in place although the edit
/// reached nobody, and a verbatim recut under a new dated name — the one thing
/// that would reach it — was refused as identical.
///
/// A consumer frozen on an older release, or on some other commit, is not
/// reached by an edit to this one either way, and must not block it: judged
/// over every pin, a fork whose consumer sat frozen on one old cut refused to
/// edit any release at all, including a brand-new unpinned cut. A pin names the
/// branch, so the release's local and publish-remote views are the same release
/// to it. Off-scheme pins at a tag or branch of the consumer's own choosing
/// neither receive an in-place repair nor demand a new dated name. Only a
/// frozen pin counts by commit: a follower's lock fragment records where it
/// resolved last time, not where it is held.
pub fn repair_effect(
    pins: &[Pin],
    release: &BranchName,
    published: Option<&CommitId>,
) -> RepairEffect {
    let mut of_release = pins
        .iter()
        .filter(|pin| {
            (pin.on_scheme && pin.reference == release.as_str())
                || (pin.kind == PinKind::Frozen
                    && published.is_some_and(|commit| freezes_commit(pin, commit)))
        })
        .peekable();
    if of_release.peek().is_none() {
        return RepairEffect::Unpinned;
    }
    if of_release.any(|pin| pin.kind == PinKind::Follows) {
        return RepairEffect::RepairInPlace;
    }
    RepairEffect::NewDatedName
}

/// Whether `pin` holds its consumer at exactly `commit`: the reference is the
/// commit itself, or the lock fragment resolved whatever the reference names
/// (`?rev=<tag>#<sha>`) to it. An abbreviation counts from seven hex digits,
/// the shortest git itself prints; six is the lock scanner's floor for a
/// fragment being hex at all, not for it being one commit.
fn freezes_commit(pin: &Pin, commit: &CommitId) -> bool {
    let abbreviates = |candidate: &str| {
        candidate.len() >= 7
            && candidate
                .chars()
                .all(|character| character.is_ascii_hexdigit())
            && commit
                .as_str()
                .get(..candidate.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(candidate))
    };
    abbreviates(&pin.reference) || pin.locked.as_deref().is_some_and(abbreviates)
}

/// A dated release at its local and publish-remote positions, asked whether
/// it is published ([`published_release`]).
#[derive(Debug, Clone, Copy)]
pub struct ReleaseAt<'a> {
    pub scheme: &'a ReleaseScheme,
    pub name: &'a str,
    pub commits: &'a [Option<&'a CommitId>],
}

/// What marks a dated release published, rendered for a human, or `None`.
///
/// A tag names one of its commits, or a `record: published …` note on the
/// release names one in its evidence. A forge release leaves a tag, and the
/// release owner's `record: published …` note says where it was published,
/// whichever reached this machine first. Other `record:` rows (a drop sweep's
/// verdicts on a candidate, say) do not count. An edit moves the release's
/// name, and a push of the moved name would move what consumers were told was
/// published: every edit verb refuses such a release, and a cut under a new
/// dated name may start identical to it. A fixed release branch moves forward
/// by design and leaves its published positions to their tags, so nothing
/// marks it here.
pub fn published_release(
    repo: &Repo,
    ledger: &[Entry],
    release: ReleaseAt<'_>,
) -> Result<Option<String>, crate::jj::JjError> {
    let ReleaseAt {
        scheme,
        name: release,
        commits,
    } = release;
    if matches!(scheme, ReleaseScheme::Fixed(_)) {
        return Ok(None);
    }
    let mut seen: Vec<&CommitId> = Vec::new();
    for commit in commits.iter().flatten() {
        if seen.contains(commit) {
            continue;
        }
        seen.push(commit);
        if let Some(tag) = repo.tags_on(commit)?.first() {
            return Ok(Some(format!("tag {tag} names {}", commit.short())));
        }
    }
    Ok(PublishedNotes::read(ledger, release)
        .naming(&seen)
        .map(|commit| format!("a record: published note names {}", commit.short())))
}

/// The `record: published …` notes on one release, newest first: the note
/// half of [`published_release`].
///
/// They are read from the ledger once for every commit a caller asks about.
/// Other `record:` rows do not count. A note names a commit by its id as a
/// string, at least 7 hex digits of it in its evidence, so this reads only
/// the ledger.
#[derive(Debug)]
pub struct PublishedNotes<'l>(Vec<&'l Entry>);

impl<'l> PublishedNotes<'l> {
    /// Every `record: published …` note on `release` that `ledger` holds.
    pub fn read(ledger: &'l [Entry], release: &str) -> Self {
        Self(
            ledger
                .iter()
                .rev()
                .filter(|entry| {
                    entry.kind == Kind::Note
                        && entry.subject.as_deref() == Some(release)
                        && entry
                            .text
                            .trim_start()
                            .strip_prefix("record:")
                            .is_some_and(|rest| rest.trim_start().starts_with("published"))
                })
                .collect(),
        )
    }

    /// The newest note that names one of `commits` in its evidence, as the
    /// first of `commits` it names, or `None`.
    fn naming<'c>(&self, commits: &[&'c CommitId]) -> Option<&'c CommitId> {
        self.0.iter().find_map(|note| {
            commits
                .iter()
                .copied()
                .find(|commit| Self::names(note, commit))
        })
    }

    fn names_evidence(evidence: &str, commit: &CommitId) -> bool {
        let evidence = evidence.trim();
        evidence.len() >= 7
            && evidence
                .chars()
                .all(|character| character.is_ascii_hexdigit())
            && commit
                .as_str()
                .get(..evidence.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(evidence))
    }

    fn names(note: &Entry, commit: &CommitId) -> bool {
        note.evidence
            .iter()
            .any(|evidence| Self::names_evidence(evidence, commit))
    }

    /// Keep the notes that are evidence for these commits, without another
    /// allocation. Historical recording freezes these exact notes in its verdict.
    #[must_use]
    pub fn for_commits(mut self, commits: &[&CommitId]) -> Self {
        self.0
            .retain(|note| commits.iter().any(|commit| Self::names(note, commit)));
        self
    }

    /// Whether one of these notes names this commit.
    pub fn note_publishes(&self, commit: &CommitId) -> bool {
        self.naming(&[commit]).is_some()
    }

    /// Whether `commit` is published, read on that commit itself and under
    /// every release scheme, a fixed release branch included: a tag is on it
    /// ([`Repo::tags_on`], read first), or one of these notes names it.
    pub fn tag_or_note_publishes(
        &self,
        repo: &Repo,
        commit: &CommitId,
    ) -> Result<bool, crate::jj::JjError> {
        Ok(!repo.tags_on(commit)?.is_empty() || self.note_publishes(commit))
    }
}

/// Owned evidence strings of `record: published` notes for one release, read
/// once on the first supersession fallback for that release. Owning only these
/// strings keeps [`CompositionBaseline`]'s cache free of the ledger borrow
/// lifetime so [`CompositionBaseline`] stays covariant; ordinary
/// [`PublishedNotes`] callers keep borrowing the ledger with no copy.
#[derive(Debug)]
pub(crate) struct CachedPublishedNotes(Vec<String>);

impl CachedPublishedNotes {
    /// Read `release`'s `record: published` notes from `ledger` through
    /// [`PublishedNotes::read`] and retain only their evidence strings.
    pub(crate) fn read(ledger: &[Entry], release: &str) -> Self {
        Self(
            PublishedNotes::read(ledger, release)
                .0
                .into_iter()
                .flat_map(|note| note.evidence.iter().cloned())
                .collect(),
        )
    }

    /// Whether one of these cached notes names `commit` by the single
    /// [`PublishedNotes`] evidence rule.
    pub(crate) fn note_publishes(&self, commit: &CommitId) -> bool {
        self.0
            .iter()
            .any(|evidence| PublishedNotes::names_evidence(evidence, commit))
    }

    /// Whether `commit` is published by a tag ([`Repo::tags_on`], read first)
    /// or by one of these cached notes.
    pub(crate) fn tag_or_note_publishes(
        &self,
        repo: &Repo,
        commit: &CommitId,
    ) -> Result<bool, crate::jj::JjError> {
        Ok(!repo.tags_on(commit)?.is_empty() || self.note_publishes(commit))
    }
}

/// Refuse `name` when it is a series' own prefix, such as `release/9.2` on an
/// entry with series 9.2: git cannot hold that ref beside `release/9.2/<date>`.
pub fn clear_of_series_prefixes(entry: &RepoEntry, name: &str) -> Result<(), String> {
    entry
        .series
        .keys()
        .find(|series| name == format!("{}{series}", crate::ids::RELEASE_PREFIX))
        .map_or(Ok(()), |series| {
            Err(format!(
                "{name} is the prefix of series {series}'s cuts ({name}/{}); git cannot \
                 hold both, so name the cut by date",
                crate::ids::CUT_GRAMMAR
            ))
        })
}

/// The name a cut takes.
///
/// A dated name must be one this series owns and one the series' order can
/// read ([`ReleaseScheme::cut_key`]). A name another series owns, such as
/// `release/9.2/<date>` cut from the default series, would be that series'
/// newest cut, carrying this series' members. A name the series owns but the
/// order cannot read, such as `release/9.2/foo`, has no place in the order:
/// it would never be the newest cut, and the reap would never take it. A
/// label git cannot hold in a ref, such as `-x~1`, is one of those, and the
/// refusal says why ([`ReleaseScheme::ref_flaw`]): no ref could publish it.
pub fn cut_name(scheme: &ReleaseScheme, requested: Option<&str>) -> Result<String, String> {
    let example = || {
        scheme
            .cut_shape()
            .replace(crate::ids::CUT_GRAMMAR, "2026-08-03")
    };
    match (scheme, requested) {
        (ReleaseScheme::Dated | ReleaseScheme::Series(_), Some(name))
            if scheme.cut_key(name).is_some() =>
        {
            Ok(name.to_owned())
        }
        (ReleaseScheme::Dated | ReleaseScheme::Series(_), Some(name)) if scheme.owns(name) => {
            Err(scheme.ref_flaw(name).map_or_else(
                || {
                    format!(
                        "{name} is not a name this series can sort; its cuts are named {}, \
                         where the date is followed by nothing, by `.N` or by `-<label>`, e.g. {}",
                        scheme.cut_shape(),
                        example()
                    )
                },
                |why| {
                    format!(
                        "{name} cannot name a git ref ({why}); its cuts are named {}, where a \
                         `-<label>` holds nothing git refuses in a ref name, e.g. {}",
                        scheme.cut_shape(),
                        example()
                    )
                },
            ))
        }
        (ReleaseScheme::Dated | ReleaseScheme::Series(_), Some(name)) => Err(format!(
            "{name} is not a cut of this series; its cuts are named {}, e.g. {}",
            scheme.cut_shape(),
            example()
        )),
        (ReleaseScheme::Dated | ReleaseScheme::Series(_), None) => Err(format!(
            "a dated release cut needs a name, e.g. {}",
            example()
        )),
        (ReleaseScheme::Fixed(fixed), Some(name)) if name != fixed.as_str() => Err(format!(
            "this repo cuts the fixed release branch {fixed}; drop the name or use {fixed}"
        )),
        (ReleaseScheme::Fixed(fixed), None | Some(_)) => Ok(fixed.to_string()),
    }
}

/// Return the publish remote's previous fixed release position, if it exists.
///
/// This resolves only the remote-tracking reference, never the local bookmark: [`cut`]
/// creates a merge and moves only that local bookmark via `set_bookmark`; it neither pushes
/// nor fetches. It is therefore sound before a push, and is the seam issue #4's pre/post-cut
/// checks will attach to.
pub fn previous_position(repo: &Repo, entry: &RepoEntry) -> Option<(String, CommitId)> {
    let ReleaseScheme::Fixed(fixed) = entry.release_scheme() else {
        return None;
    };
    let remote = entry.publish_remote();
    let reference = format!("{fixed}@{remote}");
    repo.resolve_commit(&reference)
        .ok()
        .map(|commit| (reference, commit))
}

#[cfg(test)]
mod scheme_tests {
    use super::*;
    use crate::ids::{BranchName, ReleaseScheme};

    #[test]
    fn a_dated_cut_requires_a_name_and_a_fixed_cut_supplies_its_own() {
        let dated = ReleaseScheme::Dated;
        let fixed = ReleaseScheme::Fixed(BranchName::new("integration"));
        assert!(cut_name(&dated, None).is_err());
        assert_eq!(
            cut_name(&dated, Some("release/2026-08-03")).unwrap(),
            "release/2026-08-03"
        );
        assert_eq!(cut_name(&fixed, None).unwrap(), "integration");
        assert_eq!(
            cut_name(&fixed, Some("integration")).unwrap(),
            "integration"
        );
        // A stray dated name under the fixed scheme would silently fork the
        // naming; refusing is the only answer that cannot lose a cut.
        assert!(cut_name(&fixed, Some("release/2026-08-03")).is_err());
    }

    #[test]
    fn a_cut_name_must_belong_to_the_series_it_is_cut_from() {
        let dated = ReleaseScheme::Dated;
        let old = ReleaseScheme::Series(crate::ids::SeriesName::new("9.2"));
        // A series cut takes the series' own shape.
        assert_eq!(
            cut_name(&old, Some("release/9.2/2026-10-21")).unwrap(),
            "release/9.2/2026-10-21"
        );
        // Neither series takes the other's name: each would become the other
        // series' newest cut.
        assert!(cut_name(&old, Some("release/2026-10-21")).is_err());
        assert!(cut_name(&dated, Some("release/9.2/2026-10-21")).is_err());
        let error = cut_name(&old, None).unwrap_err();
        assert!(error.contains("release/9.2/2026-08-03"), "{error}");
        // A name the series owns but its order cannot read is refused with
        // the grammar: it would never be the newest cut, nor ever be reaped.
        for name in ["release/9.2/foo", "release/9.2/2026-10-21.1.2"] {
            let error = cut_name(&old, Some(name)).unwrap_err();
            assert!(
                error.contains("release/9.2/YYYY-MM-DD[.N|-<label>]")
                    && error.contains("`-<label>`"),
                "{name}: {error}"
            );
        }
        // A label git cannot hold in a ref is refused with the grammar and
        // the rule it breaks: no ref could ever publish it.
        let error = cut_name(&old, Some("release/9.2/2026-10-21-x~1")).unwrap_err();
        assert!(
            error.contains("cannot name a git ref (it contains one of space ~ ^ : ? * [ \\)")
                && error.contains("release/9.2/YYYY-MM-DD[.N|-<label>]"),
            "{error}"
        );
        // A label is a name of the series: the 9.2 line of the prover fork.
        assert_eq!(
            cut_name(&old, Some("release/9.2/2026-11-15-speed-8.0.9")).unwrap(),
            "release/9.2/2026-11-15-speed-8.0.9"
        );
    }
}

#[derive(Debug, Default)]
pub struct Plan {
    pub repo: String,
    pub base_findings: Vec<Finding>,
    pub release: Option<String>,
    /// The commit the publish remote holds for `release`, when it has one. A
    /// consumer frozen on exactly this commit pins the release without naming
    /// it; [`repair_effect`] needs it to say so. `None` for a cut that has not
    /// been pushed yet, which nothing can have pinned by commit.
    pub published: Option<CommitId>,
    pub parents: Vec<(CommitId, Vec<String>)>,
    /// The parents that are earlier writes of the release, never members
    /// ([`crate::release_model::EarlierWrites::carriers`]): listed among
    /// `parents`, labelled, and read by no member check.
    pub carriers: Vec<CommitId>,
    pub stale: Vec<Finding>,
    pub pins: Vec<Pin>,
    /// A consumer could not be consulted, so `pins` may lack the pin that
    /// would change the verdict, and no verdict is given.
    pub pins_unknown: bool,
    /// Informational: something worth saying that is not a failure.
    pub notes: Vec<String>,
    /// Could not answer. These, and only these, make the command exit non-zero
    /// for incompleteness. Keying on every note instead would make a routine
    /// remark like "14 superseded releases not scanned" look like a failure.
    pub problems: Vec<String>,
}

impl Plan {
    /// The release's parent list as the plan shows it, and its members, the
    /// parents every member check reads.
    ///
    /// The release reads as [`read_release_in_hand`] reads it, at `base`,
    /// its base ([`members_base`]), its carriers read into
    /// [`Plan::carriers`] from `ledger` and [`Plan::published`]. A carrier
    /// is an earlier write of the release a fast-forward push gave it, never
    /// a member: no member
    /// check reads it, and the parent list labels it. The list is the
    /// release's parents, its carriers among them. The members are
    /// [`read_release_in_hand`]'s, as `include` reads them: its member
    /// parents, then each member that its record keeps through its carrier
    /// ([`crate::release_model::ReleaseReading::unmerged`]), which no parent
    /// is: every member check reads it as any member. A recorded release of
    /// plain commits lists itself alone, labelled as a carrier: the earlier
    /// write an `include` composes on
    /// ([`crate::release_model::ReleaseReading::kept`]), so no plain commit
    /// under it is listed, read as a member or named stale; its members are
    /// the ones its record keeps.
    fn read_parents(
        &mut self,
        (repo, ledger, base): (&Repo, &[Entry], Option<&CommitId>),
        (reference, commit): (&BookmarkRef, &CommitId),
    ) -> anyhow::Result<(Vec<ReleaseParent>, Vec<ReleaseParent>)> {
        let release = reference.branch().as_str();
        let writes = EarlierWrites::read(repo, release, ledger, self.published.as_ref())?;
        let reading = read_release_in_hand(repo, (ledger, release), (&writes, commit), base)?;
        let tips = repo.bookmark_tips()?;
        let parents = match &reading.kept {
            Some(kept) => release_parents(&tips, std::slice::from_ref(&kept.commit)),
            None => release_parents(&tips, &repo.parent_commits(commit.as_str())?),
        };
        let members = release_parents(&tips, &reading.members);
        self.carriers = reading
            .carriers
            .into_iter()
            .chain(reading.kept.map(|kept| kept.commit))
            .collect();
        Ok((parents, members))
    }

    /// Set [`Plan::parents`] from `parents`, each with the bookmarks on it.
    fn list_parents(&mut self, parents: Vec<ReleaseParent>) {
        self.parents = parents
            .into_iter()
            .map(|parent| {
                let names = parent.bookmarks.iter().map(ToString::to_string).collect();
                (parent.commit, names)
            })
            .collect();
    }

    /// The plan's parent list, one line per parent with what holds it, a
    /// carrier of `release` labelled as one. Bookmarks are names read from
    /// the repository, so each is escaped.
    fn parent_lines(&self, release: &str) -> Vec<String> {
        use crate::ledger::inline_human_text;
        let label =
            crate::release_model::carrier_label(BookmarkRef::parse(release).branch().as_str());
        self.parents
            .iter()
            .map(|(commit, names)| {
                let held = if names.is_empty() {
                    "no bookmark".to_owned()
                } else {
                    inline_human_text(&names.join(", "))
                };
                if self.carriers.contains(commit) {
                    format!(
                        "    {}  {} ({held})",
                        commit.short(),
                        inline_human_text(&label)
                    )
                } else {
                    format!("    {}  {held}", commit.short())
                }
            })
            .collect()
    }
}

/// Whether the release in hand already contains the upstream trunk.
///
/// Stated as a fact, not a instruction: a release that does not contain the current trunk
/// is a normal thing to have, and whether to move it is a judgment. It matters when a
/// pull request has merged upstream, because until the release contains the commit that
/// merge landed in, dropping the local branch removes the change from the release too.
/// `knives release rebase` is the operation; this only says where things stand.
///
/// Landed measures against upstream, never our fork's trunk: the local branch can lag or
/// differ from the repository where the pull request was merged.
pub fn trunk_lag(repo: &Repo, release: Option<&str>, upstream_trunk: &str) -> Option<String> {
    let trunk = repo.resolve_commit(upstream_trunk).ok()?;
    let release = release?;
    let commit = repo.resolve_commit(release).ok()?;
    if repo.is_ancestor(&trunk, &commit).unwrap_or(false) {
        return None;
    }
    Some(format!(
        "{release} does not contain the upstream trunk ({})",
        trunk.short()
    ))
}

/// The commit every member of `release` forks from.
///
/// A legacy release carries its base as a trunk-reachable parent; when it also
/// contains older bases, the shared base is the newest — the one every other
/// trunk-reachable parent is an ancestor of (older bases are #11's accumulation
/// damage). A member that lands upstream by merge is itself selected, so the
/// real fork point is then reported as a superseded base.
///
/// A doctrine-flat release names no base among its parents — the base is never
/// a parent — so its fork point is the newest commit every member and the
/// trunk share. `start` bases new branches on it, the plan names superseded
/// bases against it, and the cut audit and `release rebase` measure drift from
/// it; falling back to the trunk tip would charge all upstream drift since the
/// fork to the members and start new branches on the drifted tip.
pub fn shared_base(
    repo: &Repo,
    release: &CommitId,
    trunk_tip: &CommitId,
) -> anyhow::Result<Option<CommitId>> {
    let parents = repo.parent_commits(release.as_str())?;
    let mut bases = Vec::new();
    for parent in &parents {
        if repo.is_ancestor(parent, trunk_tip)? {
            bases.push(parent.clone());
        }
    }

    'candidates: for candidate in &bases {
        for other in &bases {
            if other != candidate && !repo.is_ancestor(other, candidate)? {
                continue 'candidates;
            }
        }
        return Ok(Some(candidate.clone()));
    }
    if !bases.is_empty() {
        // Trunk-reachable parents that do not contain each other: histories
        // criss-cross, and guessing a base here would misattribute content.
        return Ok(None);
    }
    Ok(repo.common_ancestor(&parents, trunk_tip)?)
}

/// The base that the members of `release` are read from.
///
/// It is its [`shared_base`] with `trunk_tip`, or the tip itself where
/// histories criss-cross, as the cut audit reads it: the one base that every
/// reader of the members of the release in hand reads
/// ([`read_release_in_hand`]), the composition gate's among them
/// ([`CompositionDelta::base`]). A kept member it holds has landed, and one
/// that upstream merged after it stays a member until a rebase moves the
/// base past it, as a member parent does.
pub fn members_base(
    repo: &Repo,
    release: &CommitId,
    trunk_tip: &CommitId,
) -> anyhow::Result<CommitId> {
    Ok(shared_base(repo, release, trunk_tip)?.unwrap_or_else(|| trunk_tip.clone()))
}

/// What a recut keeps reachable: the commits the orphan gate treats as work.
///
/// Every tip of a non-release bookmark that is local or of the fork's own
/// remotes, `origin` and the publish remote, tracked or not: the fork's
/// branches are on `origin` and its releases on the publish remote, so work
/// a branch there holds is not lost when the cut drops it. A bookmark of
/// `upstream` or of any other remote keeps nothing: its owner can delete it.
/// Every commit a divergent such bookmark names (it has no single tip, but
/// each target is still bookmarked work — a member whose bookmark also
/// pointed at its merged pull request head read as dropped by the cut that
/// carried it); the previous release's own parents (the cut carries them
/// verbatim by commit id, so they are kept by construction whatever their
/// bookmarks are doing); and the upstream trunk, `trunk`.
pub fn cut_keepers(
    repo: &Repo,
    entry: &RepoEntry,
    tips: &BookmarkTips,
    previous: &CommitId,
) -> Result<Vec<CommitId>, crate::jj::JjError> {
    let scheme = &entry.release_scheme();
    let publish_remote = entry.publish_remote();
    let keeps = |reference: &BookmarkRef| {
        !is_release_name(reference.branch(), scheme)
            && match reference {
                BookmarkRef::Local(_) => true,
                BookmarkRef::Remote { remote, .. } => {
                    remote.as_str() == "origin" || remote.as_str() == publish_remote
                }
            }
    };
    let mut keep: Vec<CommitId> = tips
        .iter()
        .filter(|&(reference, _)| keeps(reference))
        .map(|(_, commit)| commit.clone())
        .collect();
    for (reference, commits) in repo.conflicted_bookmarks()? {
        if keeps(&reference) {
            keep.extend(commits);
        }
    }
    keep.extend(repo.parent_commits(previous.as_str())?);
    keep.push(repo.resolve_commit(&entry.trunk_ref())?);
    // A remote's tip is often the local bookmark's commit: the callers join
    // the list into one revset, which needs each commit once.
    keep.sort();
    keep.dedup();
    Ok(keep)
}

/// Commits the recut would strand: reachable from the previous release or
/// from any of its visible descendants, and from no keeper.
///
/// A descendant counts whatever holds it: a local bookmark, a remote branch,
/// tracked or not, or nothing at all. Keepers are [`cut_keepers`]. The
/// previous cut itself, empty undescribed working copies,
/// and commits identified by our strict dated release bookmarks are excluded as
/// release machinery, not work. A legacy commit that only *describes* itself
/// like release machinery is deliberately reported: refusing it is safer than
/// dropping real work.
#[derive(Debug, Clone, Copy)]
pub struct OrphanedCommitInput<'a> {
    pub repo_path: &'a Path,
    pub previous: &'a CommitId,
    pub keep: &'a [CommitId],
    pub tips: &'a BookmarkTips,
    pub publish_remote: &'a str,
}

pub fn orphaned_commits(
    input: OrphanedCommitInput<'_>,
) -> Result<Vec<CommitId>, crate::jj::JjError> {
    let OrphanedCommitInput {
        repo_path,
        previous,
        keep,
        tips,
        publish_remote,
    } = input;
    let keepers = keep
        .iter()
        .map(|commit| commit.as_str().to_owned())
        .collect::<Vec<_>>()
        .join("|");
    let release_commits = our_dated_release_commits(tips, publish_remote);
    let release_commits = if release_commits.is_empty() {
        "none()".to_owned()
    } else {
        release_commits
            .iter()
            .map(CommitId::as_str)
            .collect::<Vec<_>>()
            .join("|")
    };
    let revset = format!(
        "::( {}:: ) ~ ::({}) ~ {} ~ ({release_commits}) ~ (empty() & description(exact:\"\"))",
        previous.as_str(),
        keepers,
        previous.as_str(),
    );
    crate::jj::commits_matching(repo_path, &revset)
}

/// Commit identities currently named by our strict dated release references,
/// of every series: another series' cut is never an orphan of this one.
///
/// This shares the release-name trust boundary used by reap: local, `origin`,
/// and `release` refs count; names merely resembling a release on other
/// remotes do not. Callers subtract these ids rather than trusting descriptions.
pub fn our_dated_release_commits(tips: &BookmarkTips, publish_remote: &str) -> BTreeSet<CommitId> {
    tips.iter()
        .filter(|(reference, _)| is_our_dated_cut(reference, publish_remote))
        .map(|(_, commit)| commit.clone())
        .collect()
}

/// Which refs are ours to reap: everything except `upstream` (somebody
/// else's repository) and `git` (jj's internal tracking view). Applied to
/// the output; the newest-name vote uses [`is_our_release`] so someone else's
/// cut cannot classify the live release as superseded.
fn ours_to_reap(reference: &BookmarkRef) -> bool {
    !matches!(
        reference,
        BookmarkRef::Remote { remote, .. } if matches!(remote.as_str(), "upstream" | "git")
    )
}

/// Every superseded cut of every series of `entry`: what a report that looks
/// at the whole fork, rather than one series, treats as frozen history.
pub fn superseded_cuts_of_every_series(
    tips: &BookmarkTips,
    entry: &RepoEntry,
) -> BTreeSet<BookmarkRef> {
    entry
        .all_series()
        .iter()
        .flat_map(|series| {
            superseded_dated_releases(tips, &series.dated_scheme(), entry.publish_remote())
        })
        .map(|(reference, _)| reference)
        .collect()
}

/// Every ref of every superseded dated cut of `scheme`'s series, on any
/// remote that is ours.
///
/// Superseded means "not the newest dated name of this series voted by a
/// local, `origin`, or `release` ref". The broader output excludes `upstream`
/// and jj's `git` tracking view, but keeps historical refs on every other
/// remote for cleanup. [`ReleaseScheme::cut_key`] keeps upstream-style
/// semver names out even on our remotes, and keeps every other series' cuts
/// out: each series' newest cut is live whatever the others' dates. A name
/// this series owns but its order cannot read has no key, so the reap never
/// takes it.
pub fn superseded_dated_releases(
    tips: &BookmarkTips,
    scheme: &ReleaseScheme,
    publish_remote: &str,
) -> Vec<(BookmarkRef, CommitId)> {
    let newest = tips
        .keys()
        // The vote is an allowlist, so someone else's cut cannot reap ours;
        // output remains broader to clean up our historical odd-remote refs.
        .filter(|reference| is_our_release(reference, scheme, publish_remote))
        .filter_map(|reference| scheme.cut_key(reference.branch().as_str()))
        .max();
    let Some(newest) = newest else {
        return Vec::new();
    };
    let mut found: Vec<(BookmarkRef, CommitId)> = tips
        .iter()
        .filter(|(reference, _)| {
            ours_to_reap(reference)
                && scheme
                    .cut_key(reference.branch().as_str())
                    .is_some_and(|parsed| parsed != newest)
        })
        .map(|(reference, commit)| (reference.clone(), commit.clone()))
        .collect();
    // Name-major order keeps refs of one name adjacent; derived `Ord` is
    // variant-major and would interleave names.
    found.sort_by(|(a, _), (b, _)| (a.branch(), a).cmp(&(b.branch(), b)));
    found
}

/// Each superseded dated cut's name ([`superseded_dated_releases`]) with the
/// commits its refs name, each once, in ref order.
fn superseded_by_name(
    tips: &BookmarkTips,
    scheme: &ReleaseScheme,
    publish_remote: &str,
) -> std::collections::BTreeMap<String, Vec<CommitId>> {
    let mut by_name = std::collections::BTreeMap::<String, Vec<CommitId>>::default();
    for (reference, commit) in superseded_dated_releases(tips, scheme, publish_remote) {
        let targets = by_name.entry(reference.branch().to_string()).or_default();
        if !targets.contains(&commit) {
            targets.push(commit);
        }
    }
    by_name
}

#[derive(Debug)]
pub struct ReapReport {
    /// Bookmark names whose refs were forgotten AND commits abandoned. A name
    /// whose abandon refused lands in `forgotten_only`, never here (oracle
    /// amendment: reaped must not overstate).
    pub reaped: Vec<String>,
    /// Refs forgotten but the commit kept, with why: still pinned by a ref
    /// outside the enumeration — a tag, an untracked remote bookmark, a local
    /// bookmark of another name — so it is not abandoned. The expected outcome
    /// for a tagged or retained release, not a failure: the name is gone and
    /// the commit stays reachable by its pin. Nothing else lands here; an
    /// abandon that failed for another reason is a note.
    pub forgotten_only: Vec<(String, String)>,
    /// (name, reason) pairs that were deliberately left alone.
    pub kept: Vec<(String, String)>,
    /// The names among `kept` whose cut is kept only for what that release
    /// published on it ([`Repo::rests_only_on_published`]): kept on purpose,
    /// with nothing for a person to act on.
    pub kept_published: Vec<String>,
    /// Non-fatal notes: an abandon that failed for a reason other than a pin,
    /// and a cleanup of a reaped name's earlier writes that failed.
    pub notes: Vec<String>,
    /// The heads the reap's abandons exposed, hidden in the same operation
    /// ([`crate::jj::HiddenHead`]).
    pub hidden: Vec<crate::jj::HiddenHead>,
}

/// A release name the reap must keep for its claim.
///
/// It is one a claim in this machine's state file holds, which `knives start
/// <name>` takes and `knives finish <name>` releases, or one whose lock a
/// `start` or `finish` of it holds now ([`crate::store::BranchLock`]), which
/// may be about to take or release that claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldRelease {
    pub name: String,
    /// The claim's owner; `None` for a name a `start` or `finish` holds now.
    pub holder: Option<String>,
}

/// The live release claims of a fork, as the reap reads them from the state
/// file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseClaims {
    /// The claims of the fork's release names.
    Read(Vec<HeldRelease>),
    /// The state file could not be read, and why.
    Unreadable(String),
}

impl ReleaseClaims {
    /// Why the reap keeps the superseded `name` for a release claim, or
    /// `None` when no claim holds it. Every name is kept while the claims
    /// cannot be read.
    fn keep(&self, name: &str) -> Option<String> {
        match self {
            Self::Unreadable(error) => Some(format!(
                "the claims could not be read, so a release claim may hold it: {error}"
            )),
            Self::Read(held) => held.iter().find(|claim| claim.name == name).map(|claim| {
                claim.holder.as_ref().map_or_else(
                    || {
                        "a `knives start` or `finish` of it runs now; a later reap \
                                 retires it"
                            .to_owned()
                    },
                    |holder| {
                        format!(
                            "held by the release claim of {holder}; `knives finish {}` \
                                     releases it",
                            crate::ledger::shell_word(name)
                        )
                    },
                )
            }),
        }
    }
}

/// [`reap_superseded_held`] where no release claim holds a name.
pub fn reap_superseded(
    repo: &Repo,
    scheme: &ReleaseScheme,
    publish_remote: &str,
    ledger: &[Entry],
) -> anyhow::Result<ReapReport> {
    reap_superseded_held(
        repo,
        scheme,
        publish_remote,
        ledger,
        &ReleaseClaims::Read(Vec::new()),
    )
}

/// Reap every superseded dated cut: forget its refs everywhere, abandon its commits.
///
/// The newest dated name never appears in the enumeration, and the
/// `previous_position` seam is `Fixed`-scheme-only while dated names are the
/// only thing enumerated, so neither needs a runtime gate here. Three things
/// do: a cut that anything rests on is kept with what rests on it named, by
/// the rule a release edit keeps the commit it replaced by
/// ([`Repo::what_rests_on`]); a name a live release claim holds is kept with
/// its holder named (`claims`); and while the live cut still carries
/// conflicts, every superseded cut is kept, because the previous cut is the
/// only record of how those conflicts were last resolved — reaping it while
/// the successor is unsettled destroys the record exactly when an
/// abandon-and-recut would need it.
///
/// What rests on a cut is stacked work (#4's third loss mode), or a workspace's
/// working copy on it or above it, empty or not. Abandoning the cut would
/// rebase each of them onto the cut's parents: stacked work can come out
/// conflicted, and a working copy that sits on the cut becomes a fresh merge of the members,
/// conflicted where the cut had resolved them, rewritten from outside its
/// workspace, which can be left stale. The kept name keeps its refs, so a later
/// reap retires it once nothing rests on it: jj drops an empty, undescribed
/// working copy when it moves on, and one with changes stays a descendant until
/// it is rebased off the cut. The commits `ledger` records knives writing under
/// a name count as that name's cut: an edit keeps the commit it replaced for
/// what rests on it, and once no ref names that commit, its name is the only
/// thing that retires it.
///
/// A release claim is the write lease of a release's refs, and its
/// workspace rests on the root commit, so nothing else keeps a claimed name.
/// Its keep names `knives finish <name>` and never `--force`: the holder the
/// state file names can be this machine's copy of a ledger claim the ledger
/// no longer holds, and a forced finish would then release the live
/// holder's claim. Where the claims could not be read, every superseded name
/// is kept, because a name reaped then may be one a claim holds.
///
/// Never touches a remote. A later fetch re-materializes forgotten refs as
/// untracked (jj keeps no memory of forgetting); that is expected, harmless to
/// the default log, and cleared by the next reap. Correctness never depends on
/// reaping having run: the divergence detector ignores these refs regardless.
#[allow(
    clippy::too_many_arguments,
    reason = "the repository, the series, the publish remote, the ledger and the claims are independent inputs"
)]
pub fn reap_superseded_held(
    repo: &Repo,
    scheme: &ReleaseScheme,
    publish_remote: &str,
    ledger: &[Entry],
    claims: &ReleaseClaims,
) -> anyhow::Result<ReapReport> {
    let repo_path = repo.path();
    let tips = repo.bookmark_tips()?;
    let by_name = superseded_by_name(&tips, scheme, publish_remote);
    if !by_name.is_empty()
        && let Some((live, commit)) = live_dated_release(&tips, scheme, publish_remote)
        && !crate::jj::conflicted_files(repo_path, commit.as_str())?.is_empty()
    {
        return Ok(ReapReport {
            reaped: Vec::new(),
            forgotten_only: Vec::new(),
            kept: by_name
                .into_keys()
                .map(|name| {
                    (
                        name,
                        format!(
                            "the live cut {live} still carries conflicts; a superseded cut \
                             is the record of their last resolution"
                        ),
                    )
                })
                .collect(),
            kept_published: Vec::new(),
            notes: Vec::new(),
            hidden: Vec::new(),
        });
    }

    let mut report = ReapReport {
        reaped: Vec::new(),
        forgotten_only: Vec::new(),
        kept: Vec::new(),
        kept_published: Vec::new(),
        notes: Vec::new(),
        hidden: Vec::new(),
    };
    let mut entries: Vec<(String, Vec<CommitId>)> = Vec::new();
    let mut reaped_writes: Vec<CommitId> = Vec::new();
    for (name, targets) in by_name {
        if let Some(reason) = claims.keep(&name) {
            report.kept.push((name, reason));
            continue;
        }
        // An edit that replaced a commit of this name kept it for what rests
        // on it; once no ref names it, this name is all that will retire it.
        let earlier = earlier_writes(repo, ledger, &name)?;
        let kept = what_keeps_a_name(repo, &name, &targets, &earlier)?;
        let Some(reason) = kept else {
            reaped_writes.extend(earlier);
            entries.push((name, targets));
            continue;
        };
        // Whether the keep is quiet is read over every commit of the name,
        // not only the one that was kept first.
        let mut held = targets;
        for commit in earlier {
            if !held.contains(&commit) {
                held.push(commit);
            }
        }
        if repo.rests_only_on_published(&held, (&name, publish_remote))? {
            report.kept_published.push(name.clone());
        }
        report.kept.push((name, reason));
    }
    if !entries.is_empty() {
        let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
        let operation = format!("knives: reap {}", names.join(", "));
        let live = live_dated_release(&tips, scheme, publish_remote).map(|(_, commit)| commit);
        let outcome = crate::jj::forget_and_abandon(
            repo_path,
            &entries,
            (&reaped_writes, live.as_ref()),
            &operation,
        )?;
        report.reaped = outcome.abandoned;
        report.hidden = outcome.hidden;
        for (name, error) in outcome.refused {
            match error {
                crate::jj::JjError::Immutable { commit, pin } => report
                    .forgotten_only
                    .push((name, format!("{commit} still pinned by {pin}"))),
                crate::jj::JjError::Bookmarked { commit, bookmark } => {
                    report.forgotten_only.push((
                        name,
                        format!("{commit} still pinned by bookmark {bookmark}"),
                    ));
                }
                other => report.notes.push(format!(
                    "{name}: refs forgotten, commit not abandoned: {other}"
                )),
            }
        }
    }
    Ok(report)
}

/// Why superseded name `name` is kept, or `None` when nothing rests on any of
/// its ref commits `targets` or its `earlier` writes: the first of them that
/// something rests on, by [`Repo::what_rests_on`].
fn what_keeps_a_name(
    repo: &Repo,
    name: &str,
    targets: &[CommitId],
    earlier: &[CommitId],
) -> Result<Option<String>, crate::jj::JjError> {
    for target in targets {
        if let Some(reason) = repo.what_rests_on(target)? {
            return Ok(Some(reason));
        }
    }
    for earlier in earlier.iter().filter(|commit| !targets.contains(commit)) {
        if let Some(reason) = repo.what_rests_on(earlier)? {
            return Ok(Some(format!(
                "{}, an earlier {name} commit: {reason}",
                earlier.short()
            )));
        }
    }
    Ok(None)
}

/// The commits the ledger records knives writing under `name` that this
/// repository holds, with every visible rewrite of each.
///
/// A `jj rebase` or `jj describe` that moved a kept write (and the working copy
/// on it) left the recorded id hidden and the commit that matters under a new
/// one. A write this repository does not hold (another machine's) is left out;
/// any other failure is an error.
pub fn earlier_writes(
    repo: &Repo,
    ledger: &[Entry],
    name: &str,
) -> Result<Vec<CommitId>, crate::jj::JjError> {
    let mut writes = Vec::new();
    for recorded in crate::release_model::recorded_writes(ledger, name).map(|write| write.commit) {
        if repo.resolve_commit(recorded.as_str()).is_err() {
            continue;
        }
        for commit in std::iter::once(recorded.clone()).chain(repo.rewrites_of(recorded.as_str())?)
        {
            if !writes.contains(&commit) {
                writes.push(commit);
            }
        }
    }
    Ok(writes)
}

/// The release in hand, as [`in_hand_write`] reads it against the writes the
/// ledger records under its name.
#[derive(Debug, Clone, Copy)]
pub struct InHand<'a> {
    pub repo: &'a Repo,
    pub ledger: &'a [Entry],
    pub name: &'a str,
    /// The release's commit: its local bookmark's, or the remote ref's where
    /// it has none.
    pub commit: &'a CommitId,
    /// Every earlier write of the name ([`EarlierWrites`]), read with
    /// `published`.
    pub writes: &'a EarlierWrites,
    /// The publish remote's commit of the name, as the caller reads that ref.
    pub published: Option<&'a CommitId>,
}

/// How a release's commit in hand stands to the writes the ledger records
/// under its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InHandWrite {
    /// It holds no change of its own that knives did not write or adopt: it
    /// is a recorded write, or one re-signed or metaedited
    /// ([`Repo::is_metadata_rewrite`]), or its tree is the matched write
    /// rebased onto its members ([`Repo::holds_rebased_write`]).
    Recorded,
    /// It carries a change no knives write or adopt recorded: its tree is not
    /// `write`, the matched write ([`matched_write`]), rebased onto its
    /// members, whether or not `write`'s own event is marked unchecked. Every
    /// write refuses it until `adopt` records it.
    Unrecorded { write: RecordedWrite },
    /// Nothing here can measure the release against the writes the ledger
    /// records of its name, or it holds a recorded write that nothing
    /// measured ([`Unchecked`]). A write over it proceeds and says so, except
    /// over a release whose every parent is an earlier write
    /// ([`NoMatch::AllCarriers`], whether or not the ledger records a write of
    /// the name), which every write and `adopt` refuse.
    Unchecked(Unchecked),
    /// The ledger records no write of the name: a release older than the
    /// ledger, or one made with no knives at all. No write refuses it, and
    /// nothing measured it, so a write over it proceeds, says so, and marks
    /// its event unchecked ([`crate::release_model::UNCHECKED_NO_RECORD`]).
    /// A later write over that marked write, or over a jj rebase or metadata
    /// rewrite of it, inherits the mark ([`Unchecked::Inherited`]) until
    /// `adopt` records it; a change by hand on top of it is
    /// [`Self::Unrecorded`], which every write refuses until then. `adopt` has
    /// no write of the release itself to replace, so a cut's carried rows say
    /// the ledger records no write of it and that a person must check each
    /// divergence by hand ([`CarriedFrom::Unledgered`]). A release whose every
    /// parent is an earlier write is [`Self::Unchecked`] instead.
    NoRecord,
}

/// Why a release in hand could not be checked against its recorded writes
/// ([`InHandWrite::Unchecked`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unchecked {
    /// The recorded write its members match is not in this repository: one
    /// made on another machine and never fetched, or pushed only as a copy.
    WriteAbsent(RecordedWrite),
    /// Its members match no recorded write: they changed outside knives.
    NoMatch(NoMatch),
    /// It is the recorded write it equals, or a metadata rewrite of it, or its
    /// tree is that write rebased onto its members
    /// ([`Repo::holds_rebased_write`]), and that write's own event says knives
    /// could not check the release it was written over (`reason`). Nothing
    /// measured that release since, so it stays unchecked until `adopt`
    /// records it. A change by hand on top of that write is
    /// [`InHandWrite::Unrecorded`] instead.
    Inherited {
        write: RecordedWrite,
        reason: String,
    },
}

impl Unchecked {
    /// The mark the ledger event of a write over such a release ends with
    /// (`; unchecked: <mark>`), after every part `recorded_writes` parses: an
    /// inherited one keeps the reason it was first marked with, which is one
    /// of these two or the mark of a write over a release the ledger records
    /// no write of ([`unchecked_suffix`], [`crate::release_model::unchecked_mark`]).
    pub fn mark(&self) -> &str {
        match self {
            Self::WriteAbsent(_) => crate::release_model::UNCHECKED_WRITE_ABSENT,
            Self::NoMatch(_) => crate::release_model::UNCHECKED_NO_MATCH,
            Self::Inherited { reason, .. } => reason,
        }
    }
}

/// The shape of a release whose members match no recorded write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoMatch {
    /// Every parent of the release is an earlier write of it: it is a commit
    /// made on top of the release, whose change the release commit should
    /// hold. No write can compose from it: it has no member. `recorded` says
    /// the ledger records a write of the name for `adopt` to replace.
    AllCarriers { into: CommitId, recorded: bool },
    /// Its members differ from every recorded write's.
    Members,
}

/// The ledger event text's suffix for a write over the release in hand that
/// `standing` describes.
///
/// It is `; unchecked: <mark>` for an unchecked one ([`Unchecked::mark`])
/// and for one the ledger records no write of
/// ([`crate::release_model::UNCHECKED_NO_RECORD`]), nothing otherwise.
pub fn unchecked_suffix(standing: &InHandWrite) -> String {
    let mark = match standing {
        InHandWrite::Unchecked(unchecked) => unchecked.mark(),
        InHandWrite::NoRecord => crate::release_model::UNCHECKED_NO_RECORD,
        InHandWrite::Recorded | InHandWrite::Unrecorded { .. } => return String::new(),
    };
    format!("{}{mark}", crate::release_model::UNCHECKED_DELIMITER)
}

/// Whether `release`'s commit carries a change knives did not write or adopt.
///
/// A divergence the release already has is a recorded resolution only when
/// it does not: a hand edit nothing recorded may have dropped a member's
/// change, and a write built from it would carry the loss forward under the
/// name, after which it would read as knives' own. So every write over such a
/// release refuses until `knives release adopt` measures and records it.
///
/// Only the tree decides, and only against a recorded write this repository
/// holds. The commit id alone decides nothing: a member rewritten in place
/// makes jj rebase the release, a fast-forward push gives it a carrier, and
/// `jj metaedit` re-signs it, none of which is a hand edit. Where the matched
/// write is not here, or no recorded write has the release's members, there
/// is nothing to build the tree from, so the release is unchecked and a write
/// proceeds as it always has, saying so.
///
/// A matched write whose own event is marked unchecked is held to its tree
/// the same way. A release that is that write, or a jj rebase or metadata
/// rewrite of it, stays unchecked with the write's mark
/// ([`Unchecked::Inherited`]), so a write over a conflict it left unresolved
/// goes ahead. A release whose tree carries a change on top of it, such as
/// that conflict resolved by hand, is unrecorded and every write refuses it
/// until `adopt` records it.
pub fn in_hand_write(release: &InHand<'_>) -> Result<InHandWrite, crate::jj::JjError> {
    let InHand {
        repo,
        ledger,
        name,
        commit,
        writes,
        ..
    } = *release;
    let mut any = false;
    for (event, write) in crate::release_model::recorded_write_events(ledger, name) {
        any = true;
        if repo.is_same_or_metadata_rewrite(&write.commit, commit)? {
            return Ok(unless_marked(event, write));
        }
    }
    // A release whose every parent is a carrier has no member to compose
    // from, so the in-between commit a write builds never stands on no
    // parent, whether or not the ledger records a write of the name.
    let reading = read_release(repo, (writes, commit))?;
    if let Some(into) = reading.carriers.first()
        && reading.members.is_empty()
    {
        return Ok(InHandWrite::Unchecked(Unchecked::NoMatch(
            NoMatch::AllCarriers {
                into: into.clone(),
                recorded: any,
            },
        )));
    }
    if !any {
        return Ok(InHandWrite::NoRecord);
    }
    let Some(matched) = matched_write(repo, (ledger, name), writes, &reading.members)? else {
        return Ok(InHandWrite::Unchecked(Unchecked::NoMatch(NoMatch::Members)));
    };
    // A write made on another machine and never fetched is not held here,
    // so the tree it would have here cannot be built.
    if repo.resolve_commit(matched.write.commit.as_str()).is_err() {
        return Ok(InHandWrite::Unchecked(Unchecked::WriteAbsent(
            matched.write,
        )));
    }
    // The tree decides before the mark: a change on top of the matched write
    // is unrecorded even where the write's own event is marked unchecked, and
    // every write refuses it until `adopt`. A release that holds a marked
    // write, rebased onto its members, stays unchecked with that write's mark
    // ([`Unchecked::Inherited`]).
    let composed = write_composition(repo, (writes, &matched.write.commit))?;
    if !repo.holds_rebased_write((&matched.write.commit, &composed), &reading.members, commit)? {
        return Ok(InHandWrite::Unrecorded {
            write: matched.write,
        });
    }
    Ok(unless_marked(matched.event, matched.write))
}

/// What `write`, a recorded write of a release whose earlier writes are
/// `writes`, composes: the commits whose merge its own change is measured
/// against ([`Repo::holds_rebased_write`]).
///
/// That is its own parents, its carriers left out
/// ([`EarlierWrites::recorded_carriers`]).
pub fn write_composition(
    repo: &Repo,
    (writes, write): (&EarlierWrites, &CommitId),
) -> Result<Vec<CommitId>, crate::jj::JjError> {
    let parents = repo.parent_commits(write.as_str())?;
    let carriers = writes.recorded_carriers(repo, &parents)?;
    Ok(parents
        .into_iter()
        .filter(|parent| !carriers.contains(parent))
        .collect())
}

/// How a release in hand that holds `write` stands, unless `event`, the
/// write's own, says knives could not check the release it was written over:
/// then the release is unchecked too ([`Unchecked::Inherited`]), since
/// nothing measured what it stands on. Only a release that is `write`, or a
/// jj rebase or metadata rewrite of it, gets here: one whose tree carries a
/// change on top of `write` is [`InHandWrite::Unrecorded`], marked or not.
fn unless_marked(event: &Entry, write: RecordedWrite) -> InHandWrite {
    crate::release_model::unchecked_mark(event).map_or(InHandWrite::Recorded, |reason| {
        InHandWrite::Unchecked(Unchecked::Inherited {
            write,
            reason: reason.to_owned(),
        })
    })
}

/// Whether the publish remote holds the release at `commit`.
///
/// It does when its ref of the name is the commit or descends from it. A
/// pushed hand edit is one consumers were given, so it is `adopt`'s to
/// record, and the published remedy never sends a person to a commit the
/// publish remote already holds.
pub fn publish_remote_holds(
    repo: &Repo,
    commit: &CommitId,
    published: Option<&CommitId>,
) -> Result<bool, crate::jj::JjError> {
    match published {
        Some(published) => Ok(published == commit || repo.is_ancestor(commit, published)?),
        None => Ok(false),
    }
}

/// `the recorded edit 0123456789ab`.
pub fn described_write(write: &RecordedWrite) -> String {
    format!("the recorded {} {}", write.kind, write.commit.short())
}

/// `read against the recorded edit 0123456789ab of <release>`: what a
/// member's lines were read against, `write` of `release`. The write and
/// the release are read from the ledger, so both are escaped.
pub fn read_against_text(write: &RecordedWrite, release: &str) -> String {
    format!(
        "read against {} of {}",
        inline_human_text(&described_write(write)),
        inline_human_text(release)
    )
}

/// The remedy for a release whose members match no recorded write: a write
/// that changes the composition, which records it.
const NO_MATCH_REMEDY: &str = "make the change with `knives release include`, `drop` or \
                               `advance` (a member added by hand: drop it, then include it); \
                               that write records the new composition, marked unchecked";

/// The refusal of a release whose members match no recorded write.
///
/// It is one line after the repository's name ([`NoMatch`]): `adopt` refuses
/// such a release, and every write does when its every parent is an earlier
/// write.
///
/// That shape is a resolution made as a commit on top of the release, for
/// the release commit to hold; the remedy follows the state. A published
/// release takes the published remedy ([`published_remedy_text`]), from the
/// write the resolution sits on. A commit the publish remote holds is never
/// rewritten, so where it holds that write the release is made again with
/// the resolution's tree, rewriting nothing it holds ([`fix_forward_remedy`]).
/// Otherwise the resolution is squashed into the release commit. Then the
/// release is adopted; a name with no recorded write has nothing to adopt
/// against, so the write is run again.
pub fn no_match_refusal(
    release: &InHand<'_>,
    no_match: &NoMatch,
    entry: &RepoEntry,
) -> Result<String, crate::jj::JjError> {
    let InHand {
        repo,
        ledger,
        name,
        commit,
        published,
        ..
    } = *release;
    let scheme = &entry.release_scheme();
    let publish_remote = entry.publish_remote();
    // The release is a name read from the repository.
    let shown = crate::ledger::inline_human_text(name);
    let NoMatch::AllCarriers { into, recorded } = no_match else {
        return Ok(format!(
            "{shown}'s members differ from every recorded write; {NO_MATCH_REMEDY}"
        ));
    };
    if let Some(evidence) = published_release(
        repo,
        ledger,
        ReleaseAt {
            scheme,
            name,
            commits: &[Some(commit), published, Some(into)],
        },
    )? {
        return published_remedy_text(
            repo,
            (name, commit, &evidence),
            (entry, published),
            Some(into),
        );
    }
    let then = if *recorded {
        "then adopt"
    } else {
        "then run the write again"
    };
    // A name held only as the publish remote's ref (a fresh clone of a
    // release another pod pushed) has no local bookmark for the remedy to
    // move or for adopt to read, so it is tracked first. The name is one
    // shell word inside the command; the remote is a registry value.
    let track = if repo.local_bookmark_tip(name).is_none() {
        format!(
            "track it (`jj bookmark track {}@{publish_remote}`), then ",
            crate::ledger::shell_word(name)
        )
    } else {
        String::new()
    };
    if publish_remote_holds(repo, into, published)? {
        let remedy = fix_forward_remedy(release, into)?;
        return Ok(format!(
            "every parent of {shown} is an earlier write, and the publish remote holds {}, \
             which is never rewritten: {track}{remedy}, {then}",
            into.short()
        ));
    }
    Ok(format!(
        "every parent of {shown} is an earlier write: {track}squash the resolution into the \
         release commit (`jj squash --from {} --into {} --use-destination-message`), {then}",
        commit.short(),
        into.short()
    ))
}

/// The remedy of [`no_match_refusal`] where the publish remote holds `into`,
/// the earlier write the resolution in hand sits on: the release is made
/// again on the commit the push follows, first, and `into`'s members
/// ([`write_composition`]), with the resolution's tree, and nothing the
/// publish remote holds is rewritten. The push is then a fast-forward, and
/// the commit it follows is the release's carrier, its first parent, as the
/// fast-forward rebase makes it.
///
/// A resolution the publish remote does not hold is rebased onto `into` and
/// those members, which rewrites only the resolution. One it holds stays as
/// it is, and a new commit is made on it and those members, which takes its
/// tree, as the merge of commits it holds; the name is moved onto that
/// commit and the working copy off it. A carrier of `into` is left out of
/// its members: the commit the push follows carries it.
fn fix_forward_remedy(release: &InHand<'_>, into: &CommitId) -> Result<String, crate::jj::JjError> {
    let InHand {
        repo,
        name,
        commit,
        writes,
        published,
        ..
    } = *release;
    let members = write_composition(repo, (writes, into))?;
    let parents = repo.parent_commits(into.as_str())?;
    let carriers: Vec<&str> = parents
        .iter()
        .filter(|parent| !members.contains(parent))
        .map(CommitId::short)
        .collect();
    let held = publish_remote_holds(repo, commit, published)?;
    let (into, commit) = (into.short(), commit.short());
    let members = if carriers.is_empty() {
        format!("parents({into})")
    } else {
        format!("(parents({into}) ~ ({}))", carriers.join(" | "))
    };
    if !held {
        return Ok(format!(
            "rebase the resolution onto {into} and {into}'s members (`jj rebase -r {commit} -d \
             {into} -d '{members}'`), which rewrites only the resolution"
        ));
    }
    // The name is read from the repository, and one shell word inside each
    // command, as is the new commit's description that holds it.
    let description = crate::ledger::shell_word(&format!("{name}, made again on {commit}"));
    Ok(format!(
        "make a new release commit on {commit} and {into}'s members, which takes {commit}'s tree \
         (`jj new {commit} '{members}' -m {description}`), move {} onto it (`jj bookmark set {} \
         -r @`), then step off it (`jj new 'trunk()'`)",
        crate::ledger::inline_human_text(name),
        crate::ledger::shell_word(name)
    ))
}

/// The remedy for a release whose name the ledger records no write of:
/// `adopt` has nothing to replace until a write records the name, so it
/// records the name a write over the release writes, whose event that write
/// marks. It states a rule, true whether or not the verb then writes.
const NO_RECORD_REMEDY: &str =
    "a write over it is marked unchecked until `knives release adopt` records the name it writes";

/// The one line a write over a release in hand knives could not check
/// prints before it writes ([`Unchecked`], [`InHandWrite::NoRecord`]).
///
/// It says knives could not check it, why, that knives did not fetch, and
/// what records it. `None` for a release knives checked, and for an
/// unrecorded one, which every write refuses before it gets here.
pub fn unchecked_line(name: &str, commit: &CommitId, standing: &InHandWrite) -> Option<String> {
    // `None` is a name the ledger records no write of.
    let unchecked = match standing {
        InHandWrite::Unchecked(unchecked) => Some(unchecked),
        InHandWrite::NoRecord => None,
        InHandWrite::Recorded | InHandWrite::Unrecorded { .. } => return None,
    };
    // The release is a name read from the repository: escaped in prose, and
    // one shell word inside the command.
    let shown = crate::ledger::inline_human_text(name);
    let at = commit.short();
    let adopt = format!(
        "`knives release adopt {}` records it",
        crate::ledger::shell_word(name)
    );
    let (why, remedy) = match unchecked {
        Some(Unchecked::WriteAbsent(write)) => (
            format!(
                "the recorded write its members match, {}, is not in this repository",
                described_write(write)
            ),
            adopt,
        ),
        Some(Unchecked::NoMatch(_)) => (
            "its members match no recorded write, so they changed outside knives".to_owned(),
            NO_MATCH_REMEDY.to_owned(),
        ),
        Some(Unchecked::Inherited { write, reason }) => (
            format!(
                "the release in hand is unchecked since {} ({reason})",
                described_write(write)
            ),
            adopt,
        ),
        None => (
            "the ledger records no write of the name".to_owned(),
            NO_RECORD_REMEDY.to_owned(),
        ),
    };
    Some(format!(
        "knives could not check {shown} at {at} against its recorded writes: {why}; knives did \
         not fetch; {remedy}"
    ))
}

/// The one remedy for a hand edit of a published release.
///
/// It is one line after the repository's name: `adopt` and every write print
/// it. Consumers were given the published commit, so the edit `commit` (R)
/// cannot be recorded under its name; it is redone under a new dated name.
/// The name moves to its published commit, or for a resolution made as a
/// commit on top of the release to the recorded write it sits on (`on`), with
/// `--allow-backwards` where the local name sits at R. The working copy moves
/// off R to the trunk, never onto the write, where the new cut's restore
/// would land in it. Where R is a descendant of the move's target that the
/// publish remote lacks, the cut leaves R behind. It then takes
/// `--allow-drop`, names each commit the orphan gate would drop, R first,
/// and must find them still visible. A bookmark keeps a commit off that
/// list: a local one, or a branch of `origin` or of the publish remote,
/// tracked or not, whose name is not a release name ([`cut_keepers`]). With
/// nothing to drop, the cut takes no `--allow-drop`. Where the publish
/// remote names another commit than the target, the cut reads the name as
/// a double cut once. R is redone on the new name, and adopted; R itself,
/// where the remote lacks it, is abandoned when nothing else rests on it,
/// else the remedy names what does and stops. Last, the old name is
/// forgotten here, never deleted, which a push would carry to the remote.
pub fn published_remedy_text(
    repo: &Repo,
    (name, commit, evidence): (&str, &CommitId, &str),
    (entry, published): (&RepoEntry, Option<&CommitId>),
    on: Option<&CommitId>,
) -> Result<String, crate::jj::JjError> {
    // The release is a name read from the repository; the evidence quotes a
    // tag or a ledger entry.
    let publish_remote = entry.publish_remote();
    let shown = crate::ledger::inline_human_text(name);
    let evidence = crate::ledger::inline_human_text(evidence);
    let target = on.or(published);
    let backwards = match target {
        Some(target) if repo.local_bookmark_tip(name).as_ref() == Some(commit) => format!(
            " (`jj bookmark set {} -r {} --allow-backwards`)",
            crate::ledger::shell_word(name),
            target.short()
        ),
        _ => String::new(),
    };
    let mut steps = vec![match (on, target) {
        (Some(on), _) => format!(
            "move {shown} to {}, the recorded write the resolution sits on{backwards}",
            on.short()
        ),
        (None, Some(published)) => format!(
            "move {shown} back to its published commit ({shown}@{publish_remote}, \
             {}){backwards}",
            published.short()
        ),
        (None, None) => format!("move {shown} back to its published commit"),
    }];
    steps.push(format!(
        "if the working copy is on {} or on an empty commit on it, `jj new 'trunk()'`",
        commit.short()
    ));
    let remote_holds = publish_remote_holds(repo, commit, published)?;
    let mut cut = vec!["cut a new dated name".to_owned()];
    // What the cut's orphan gate will find once the name is moved: R and
    // what rests on it, unless a bookmark keeps them.
    let dropped = match target {
        Some(target) => {
            let mut tips = repo.bookmark_tips()?;
            tips.insert(BookmarkRef::Local(BranchName::new(name)), target.clone());
            let keep = cut_keepers(repo, entry, &tips, target)?;
            orphaned_commits(OrphanedCommitInput {
                repo_path: repo.path(),
                previous: target,
                keep: &keep,
                tips: &tips,
                publish_remote,
            })?
        }
        None => Vec::new(),
    };
    if !dropped.is_empty() {
        // R first, then what rests on it, newest first as the gate lists them.
        let mut named: Vec<&str> = dropped.iter().map(CommitId::short).collect();
        named.sort_by_key(|short| *short != commit.short());
        let flags: Vec<String> = named
            .iter()
            .map(|short| format!("--allow-drop {short}"))
            .collect();
        cut.push(format!(
            "with `{}`, which must print `--allow-drop: nothing dropped` naming exactly {} (any \
             other answer is a stop)",
            flags.join(" "),
            named.join(", ")
        ));
    }
    if published.is_some_and(|published| Some(published) != target) {
        cut.push(format!(
            "(that cut exits 1 once, on `{shown} names both`, and the steps after it end that)"
        ));
    }
    steps.push(cut.join(" "));
    steps.push(format!(
        "`jj restore --from {} --into <new name>`, then adopt the new name",
        commit.short()
    ));
    if !remote_holds {
        if let Some(kept) = repo.what_else_keeps(commit, name)? {
            return Ok(format!(
                "{shown} is published ({evidence}), so a hand edit cannot be recorded under it: \
                 {}; then stop: {} is not to be abandoned, as {kept}",
                steps.join(", then "),
                commit.short()
            ));
        }
        steps.push(format!("`jj abandon {}`", commit.short()));
    }
    steps.push(format!(
        "`jj bookmark forget {}` (never `jj bookmark delete`, which a push would carry to \
         the remote)",
        crate::ledger::shell_word(name)
    ));
    Ok(format!(
        "{shown} is published ({evidence}), so a hand edit cannot be recorded under it: {}",
        steps.join(", then ")
    ))
}

/// The published remedy for a hand edit of `name` at `commit`
/// ([`published_remedy_text`]), as one line after the repository's name.
///
/// `None` when the publish remote holds the commit ([`publish_remote_holds`])
/// or nothing marks the release published ([`published_release`], read over
/// the commit and `published`, the publish remote's commit of the name).
pub fn published_hand_edit_refusal(
    (repo, ledger): (&Repo, &[Entry]),
    (name, commit, published): (&str, &CommitId, Option<&CommitId>),
    entry: &RepoEntry,
) -> Result<Option<String>, crate::jj::JjError> {
    if publish_remote_holds(repo, commit, published)? {
        return Ok(None);
    }
    let Some(evidence) = published_release(
        repo,
        ledger,
        ReleaseAt {
            scheme: &entry.release_scheme(),
            name,
            commits: &[Some(commit), published],
        },
    )?
    else {
        return Ok(None);
    };
    Ok(Some(published_remedy_text(
        repo,
        (name, commit, &evidence),
        (entry, published),
        None,
    )?))
}

/// Why a write over the release in hand refuses, as one line after the
/// repository's name, or `None` when it does not.
///
/// Only an unrecorded release refuses ([`InHandWrite::Unrecorded`]): it is
/// recorded with `knives release adopt`, unless it is a published release
/// the publish remote does not hold ([`published_hand_edit_refusal`]):
/// `adopt` refuses that too, so the write prints the published remedy
/// instead. A release whose every parent is a carrier refuses too, with the
/// remedy `adopt` gives it ([`no_match_refusal`]): a write has no member to
/// compose it from.
pub fn in_hand_refusal(
    release: &InHand<'_>,
    standing: &InHandWrite,
    entry: &RepoEntry,
) -> Result<Option<String>, crate::jj::JjError> {
    let InHand {
        repo,
        ledger,
        name,
        commit,
        published,
        ..
    } = *release;
    let write = match standing {
        InHandWrite::Unrecorded { write } => write,
        InHandWrite::Unchecked(Unchecked::NoMatch(no_match @ NoMatch::AllCarriers { .. })) => {
            return Ok(Some(no_match_refusal(release, no_match, entry)?));
        }
        InHandWrite::Recorded | InHandWrite::Unchecked(_) | InHandWrite::NoRecord => {
            return Ok(None);
        }
    };
    if let Some(remedy) =
        published_hand_edit_refusal((repo, ledger), (name, commit, published), entry)?
    {
        return Ok(Some(remedy));
    }
    // The release is a name read from the repository: escaped in prose, and
    // one shell word inside the command.
    let shown = crate::ledger::inline_human_text(name);
    Ok(Some(format!(
        "{shown} at {} carries a change no knives write or adopt recorded: its tree is not {} \
         rebased onto its members; record it with `knives release adopt {}` (adopt asks for \
         --why only for a change outside the conflicts)",
        commit.short(),
        described_write(write),
        crate::ledger::shell_word(name)
    )))
}

/// Why an edit or an `adopt` of a fixed release branch refuses over the
/// publish remote's commit of it, as one line after the repository's name, or
/// `None` when it does not.
///
/// It refuses where that commit is no earlier write of the name
/// ([`EarlierWrites`], read with it): no event records it, while the ledger
/// records writes of the name, so it is a release published without knives.
/// A write over it records a parent set that leaves that release out, so the
/// ledger would never hold the release, and its writes would no longer read
/// in the order of their history. `knives release cut --at <commit>` records
/// it first. A name the ledger records no write of is not refused, its
/// publish remote's commit being an earlier write, so a fork whose ledger
/// predates knives is not blocked ([`InHandWrite::NoRecord`]); and a dated or
/// series release, whose every cut takes a new name, is not either. A commit
/// of one parent made on top of the release, that parent an earlier write
/// ([`EarlierWrites::published_on_top`]), is refused too where a tag or a
/// `record: published` note names it: it is a release of plain commits,
/// which `knives release cut --at <commit>` records; with neither it stays
/// `adopt`'s to record. A released merge whose every parent is an earlier
/// write is not refused: it is an earlier write, as `adopt` reads it, which
/// gives it the refusal of a release whose members match no recorded write
/// ([`no_match_refusal`]).
pub fn unrecorded_published_refusal(
    release: &InHand<'_>,
    entry: &RepoEntry,
) -> Result<Option<String>, crate::jj::JjError> {
    let InHand {
        repo,
        ledger,
        name,
        writes,
        published,
        ..
    } = *release;
    let Some(published) = published else {
        return Ok(None);
    };
    if !matches!(entry.release_scheme(), ReleaseScheme::Fixed(_)) {
        return Ok(None);
    }
    if writes.contains(published)
        && (writes.published_on_top() != Some(published)
            || !PublishedNotes::read(ledger, name).tag_or_note_publishes(repo, published)?)
    {
        return Ok(None);
    }
    // The release is a name read from the repository.
    let shown = crate::ledger::inline_human_text(name);
    Ok(Some(format!(
        "{shown}@{} is {p}, a published release that no ledger event records, and a write over \
         it would leave it out of the ledger: record it first with `knives release cut --at {p}`",
        entry.publish_remote(),
        p = published.short()
    )))
}

/// How the release a cut is held against stands, for its carried rows
/// ([`carried_row`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarriedFrom {
    /// Knives' own write ([`InHandWrite::Recorded`]).
    Recorded,
    /// One knives could not check against its recorded writes
    /// ([`InHandWrite::Unchecked`]).
    Unchecked,
    /// One the ledger records no write of ([`InHandWrite::NoRecord`]), or no
    /// release at all. Nothing measured where it diverges from a member, and
    /// `adopt` refuses a release with no recorded write, so its row says a
    /// person must check that divergence by hand.
    Unledgered,
    /// The newest recorded write, read in place of a release in hand that no
    /// knives write or adopt measured: a fixed branch's published commit, or
    /// a composition knives could not check. Its divergence is a resolution
    /// knives wrote or `adopt` recorded, and the row says it is carried
    /// forward.
    NewestWrite,
    /// The release `members --verify` reads a release against: the one it
    /// replaced, never a later one ([`release_replaced`]). The row says the
    /// member is carried from it.
    Followed,
}

/// The row for a member the audited release diverges from exactly where the
/// release it is held against already did ([`CutAudit::carried`]).
///
/// Held against a recorded write, the divergence is a resolution knives
/// wrote or `adopt` recorded, and the row says it is carried forward. Held
/// against an unchecked release, nothing measured it, and the row says to
/// record the release with `adopt` and cut again. Held against a release the
/// ledger records no write of, nothing measured it either, and `adopt`
/// refuses such a release, so the row says the ledger records no write of it
/// and to check the divergence by hand. A release finished by hand and never
/// adopted refuses the write before any row is printed.
pub fn carried_row(name: &str, from: CarriedFrom) -> String {
    // Each name is a member's bookmark, read from the repository.
    let name = crate::ledger::inline_human_text(name);
    match from {
        CarriedFrom::Recorded => format!(
            "  {name}: diverges where the release in hand (a recorded write) already does; \
             carried forward"
        ),
        CarriedFrom::Unchecked => format!(
            "  {name}: diverges where the unrecorded in-hand release already does; record it \
             with `knives release adopt` and cut again"
        ),
        CarriedFrom::Unledgered => format!(
            "  {name}: the ledger records no write of the release in hand, so nothing \
             measured its divergence from this member; check that divergence by hand"
        ),
        CarriedFrom::NewestWrite => format!(
            "  {name}: diverges where the newest recorded write already does; carried forward"
        ),
        CarriedFrom::Followed => {
            format!("  {name}: carried from the previous release, which lacked the same lines")
        }
    }
}

/// The row for a member the audited release lacks only lines of that `by`,
/// other members, changed too ([`CutAudit::unresolved`]).
pub fn unresolved_row(name: &str, by: &str) -> String {
    // Both names are members' bookmarks, read from the repository.
    format!(
        "  {}: unresolved: {} changed the lines this release lacks too; the member's review \
         judges them",
        crate::ledger::inline_human_text(name),
        crate::ledger::inline_human_text(by)
    )
}

/// What a cut's drift is measured from, which its unexplained rows name
/// ([`unexplained_row`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftBase {
    /// The release the cut follows: a cut's previous release, or the release
    /// a record follows.
    PreviousRelease,
    /// The members' fork point with the trunk: the series' first record
    /// outside knives follows no release.
    ForkPoint,
}

/// The row for a file the audited release changed since `base` that no
/// member or trunk explains ([`CutAudit::unexplained`]).
pub fn unexplained_row(file: &str, base: DriftBase) -> String {
    // A path jj's diff named, so it reaches the terminal escaped.
    let file = crate::ledger::inline_human_text(file);
    let base = match base {
        DriftBase::PreviousRelease => "the previous release",
        DriftBase::ForkPoint => "the members' fork point with the trunk",
    };
    format!(
        "  !! {file}: changed between {base} and this cut with no member or trunk \
         explaining it"
    )
}

/// The newest dated cut's branch name — unqualified, unlike
/// [`previous_release_for_cut`]'s — and its live commit: the local ref when
/// present, otherwise whichever of our remotes carries it.
///
/// One selection, one order: [`newest_release`] reads the same key. A fixed
/// release has no dated cut, so it has none of these.
pub fn live_dated_release(
    tips: &BookmarkTips,
    scheme: &ReleaseScheme,
    publish_remote: &str,
) -> Option<(BranchName, CommitId)> {
    match scheme {
        ReleaseScheme::Dated | ReleaseScheme::Series(_) => {
            newest_release(tips, scheme, publish_remote)
                .map(|(reference, commit)| (reference.branch().clone(), commit))
        }
        ReleaseScheme::Fixed(_) => None,
    }
}

/// Each member's history measured against the others: a merge whose side
/// lines another member carries is that member's content, not this one's, and
/// is noted; a member landed on release cuts the others carry is expected,
/// and not reported; a merge carrying a line no other member has is a finding.
fn member_histories(
    context: StackedHistoryContext<'_>,
    parents: &[ReleaseParent],
    member_parents: &[ReleaseParent],
    plan: &mut Plan,
) -> anyhow::Result<()> {
    for parent in member_parents {
        let others: Vec<CommitId> = parents
            .iter()
            .filter(|other| other.commit != parent.commit)
            .map(|other| other.commit.clone())
            .collect();
        let label = parent_label(parent);
        match member_history(
            StackedHistoryContext {
                carried: &others,
                ..context
            },
            &label,
            &parent.commit,
        )? {
            MemberHistory::Linear | MemberHistory::Landed { .. } => {}
            MemberHistory::CarriedMerges { merges, .. } => plan.notes.push(format!(
                "member {label} carries merge(s) {} whose side lines the other members already \
                 carry",
                merges
                    .iter()
                    .map(CommitId::short)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            MemberHistory::Stacked(finding) => plan.base_findings.push(finding),
        }
    }
    Ok(())
}

/// The plan's note for a series with no cut yet.
fn no_cut_yet(scheme: &ReleaseScheme) -> String {
    match scheme {
        ReleaseScheme::Dated => {
            "no dated release found; the first cut has nothing to repair".to_owned()
        }
        ReleaseScheme::Series(series) => {
            format!("series {series} has no cut yet; the first cut has nothing to repair")
        }
        ReleaseScheme::Fixed(fixed) => {
            format!(
                "fixed release branch {fixed} has no cut yet; the first cut has nothing to repair"
            )
        }
    }
}

/// The members of the release that the trunk tip does not reach: the ones
/// every member check reads. A member it reaches is a base, and one other
/// than `shared`, the release's shared base with that tip ([`shared_base`]),
/// is a superseded base, a finding of `plan`.
fn unlanded_members(
    repo: &Repo,
    (trunk_tip, shared): (Option<&CommitId>, Option<&CommitId>),
    members: &[ReleaseParent],
    plan: &mut Plan,
) -> anyhow::Result<Vec<ReleaseParent>> {
    let mut member_parents = Vec::new();
    for parent in members {
        let trunk_reachable = match trunk_tip {
            Some(trunk) => repo.is_ancestor(&parent.commit, trunk)?,
            None => false,
        };
        if !trunk_reachable {
            member_parents.push(parent.clone());
        } else if shared.is_some_and(|candidate| candidate != &parent.commit) {
            plan.base_findings.push(Finding::new(
                FindingKind::SupersededBase,
                Subject::Commit(parent.commit.clone()),
                format!(
                    "parent {} is an older upstream base superseded by {}; \
                     `knives release rebase` self-heals this",
                    parent.commit.short(),
                    shared.map_or("", CommitId::short),
                ),
            ));
        }
    }
    Ok(member_parents)
}

/// The release in hand and what it does not carry.
///
/// `ledger` is this repository's ledger, read by the caller, with the writes
/// of each fixed release branch in the order of their history
/// ([`crate::release_model::order_writes_by_history`]), so the record of a
/// release that a newer write descends from is never the parent set a member
/// is matched by: the last recorded parent set is what names a member whose
/// branch was rebased outside jj or landed upstream, where the repository no
/// longer can. Each consumer the registry names is scanned on the forge here;
/// a writer scans them first, before its fork's lock, and plans from those
/// ([`Fetched::plan`]).
pub fn plan(
    fork: &Fork<'_>,
    consumers: &ConsumerInputs<'_>,
    ledger: &[Entry],
) -> anyhow::Result<Plan> {
    let repo = Repo::open(&fork.checkout.path)?;
    plan_scanned(fork, consumers, (&repo, ledger), None)
}

/// [`plan`], read in `repo`, with each registered consumer's scan already
/// made where `scans` holds them, in the registry's order.
fn plan_scanned(
    fork: &Fork<'_>,
    consumers: &ConsumerInputs<'_>,
    (repo, ledger): (&Repo, &[Entry]),
    scans: Option<Vec<ConsumerScan>>,
) -> anyhow::Result<Plan> {
    let entry = fork.entry;
    let path = &fork.checkout.path;
    let mut plan = Plan {
        repo: fork.name.to_string(),
        ..Plan::default()
    };
    let tips = repo.bookmark_tips()?;

    let scheme = entry.release_scheme();

    // The newest release we cut. Historical ones are frozen and not our concern.
    let (findings, notes) = double_cut_findings(path, &tips, &scheme, entry.publish_remote())?;
    plan.base_findings.extend(findings);
    plan.notes.extend(notes);
    let publish_remote = entry.publish_remote();
    let newest = newest_release(&tips, &scheme, publish_remote);

    let Some((reference, commit)) = newest else {
        plan.notes.push(no_cut_yet(&scheme));
        return Ok(plan);
    };
    plan.release = Some(reference.to_string());
    plan.published = tips
        .get(&BookmarkRef::Remote {
            branch: reference.branch().clone(),
            remote: RemoteName::new(publish_remote),
        })
        .cloned();

    let trunks = trunk_positions(repo, entry)?;
    let trunk_tip = repo.resolve_commit(&entry.trunk_ref()).ok();
    let shared = trunk_tip
        .as_ref()
        .map(|tip| shared_base(repo, &commit, tip))
        .transpose()?
        .flatten();
    // The release's base, which its members are read from
    // ([`members_base`]): its shared base, or the trunk tip.
    let base = shared.as_ref().or(trunk_tip.as_ref());
    let (parents, members) = plan.read_parents((repo, ledger, base), (&reference, &commit))?;
    let member_parents = unlanded_members(
        repo,
        (trunk_tip.as_ref(), shared.as_ref()),
        &members,
        &mut plan,
    )?;
    let releases = release_refs_by_commit(&tips, &scheme, publish_remote);
    // Every member, carriers left out, the members the record of the release
    // keeps through its carrier among them: what `include` measures a branch
    // against, so the plan's note for a local branch says what `include`
    // would do with it.
    let member_commits: Vec<CommitId> =
        members.iter().map(|member| member.commit.clone()).collect();
    let written = recorded_release_changes(repo, ledger, &scheme);
    let stacked_context = (!trunks.is_empty()).then_some(StackedHistoryContext {
        repo,
        trunks: &trunks,
        releases: &releases,
        carried: &member_commits,
        written: &written,
        replaced: None,
    });
    if let Some(context) = stacked_context {
        member_histories(context, &members, &member_parents, &mut plan)?;
    }
    plan.stale = stale_parents(&member_parents, &tips);
    // Only the selected series' branches are candidates; one that fits no
    // series is named with the reason, since every verb would refuse it.
    let (series_branches, unfit) = crate::release_model::series_members(
        repo,
        entry,
        carried_from_tips(&tips, entry.trunk(), &scheme),
    )?;
    plan.notes.extend(unfit);
    plan.notes.extend(local_branch_notes(&LocalBranchNotes {
        repo,
        reference: &reference.to_string(),
        release: &commit,
        parents: &members,
        trunks: &trunks,
        stacked: stacked_context,
        branches: &series_branches,
        recorded: last_recorded_parents(ledger, &reference.to_string()),
    })?);
    plan.list_parents(parents);

    add_consumer_pins(&mut plan, fork, consumers, scans);
    Ok(plan)
}

/// Every consumer's pins: each registered one's scan, `scans` where the
/// caller made them, and each local checkout's.
fn add_consumer_pins(
    plan: &mut Plan,
    fork: &Fork<'_>,
    consumers: &ConsumerInputs<'_>,
    scans: Option<Vec<ConsumerScan>>,
) {
    if consumers.slugs.is_empty() && consumers.locals.is_empty() {
        // An answer, not a gap: `consumers` is optional, and a fork consumed by an
        // install rather than a lockfile has no consumer to record and no path to
        // pass. Read as a problem, it refused every edit and rebase of such a fork
        // while the same plan said nothing pinned it. The render's verdict line
        // draws the conclusion; this note only says what was not consulted.
        plan.notes.push(
            "no consumers recorded; if a lockfile pins this fork, add `consumers = [...]` to \
             the registry entry or pass --consumer"
                .to_owned(),
        );
    }
    // Every consumer, not one: they can sit on different releases, so a plan that saw only
    // the first would call a release unpinned while something else was frozen on it.
    let scheme = fork.entry.release_scheme();
    let slug = repo_slug(fork.entry);
    let consulted = plan.problems.len();
    for scan in scans.unwrap_or_else(|| scan_consumers(fork, consumers)) {
        plan.pins.extend(scan.pins);
        plan.notes.extend(scan.notes);
        plan.problems.extend(scan.problems);
    }
    for consumer in consumers.locals {
        let scan = scan_consumer_for(consumer, slug.as_deref(), &scheme);
        plan.pins.extend(scan.pins);
        plan.notes.extend(scan.notes);
        // The scan speaks of one checkout; the plan may hold several, so the
        // problem names which.
        plan.problems.extend(
            scan.problems
                .into_iter()
                .map(|problem| format!("{}: {problem}", consumer.display())),
        );
    }
    plan.pins_unknown = plan.problems.len() > consulted;
}

/// What the plan says about local branches the release does not carry.
struct LocalBranchNotes<'a> {
    repo: &'a Repo,
    reference: &'a str,
    release: &'a CommitId,
    /// Every member, a landed member's included, and the members the record
    /// of the release keeps through its carrier ([`Plan::read_parents`]): the
    /// record may still name a branch at a parent the trunk has since
    /// reached.
    parents: &'a [ReleaseParent],
    trunks: &'a [CommitId],
    stacked: Option<StackedHistoryContext<'a>>,
    branches: &'a [(String, CommitId)],
    /// The release's last recorded parent set, for a branch the repository can
    /// no longer tie to its parent.
    recorded: &'a [RecordedParent],
}

/// Whether `branch`'s history carries merges the release in hand already
/// carries, release cuts it lands on among them (`Ok(true)`), none
/// (`Ok(false)`), or more than its own line: `Err` with the note to print, as
/// `include` measures it.
fn branch_history_note(
    stacked: Option<StackedHistoryContext<'_>>,
    branch: &str,
    tip: &CommitId,
) -> anyhow::Result<Result<bool, String>> {
    let Some(context) = stacked else {
        return Ok(Ok(false));
    };
    Ok(match member_history(context, branch, tip)? {
        MemberHistory::Stacked(stacked) => Err(format!(
            "{}; rebase it off the trunk before including it",
            stacked.detail
        )),
        MemberHistory::CarriedMerges { .. } | MemberHistory::Landed { .. } => Ok(true),
        MemberHistory::Linear => Ok(false),
    })
}

/// For a branch whose history carries merges the release already carries:
/// whether it builds on the members it descends from (`Ok(true)`, `include`
/// adds it beside them, the rule the edit applies), continues one member
/// (`Ok(false)`), or, continuing one, carries that member's line too (`Err`
/// with the note): measured, as `advance` measures it, against the members it
/// would not replace.
fn merge_branch_verdict(
    stacked: Option<StackedHistoryContext<'_>>,
    parents: &[CommitId],
    recorded: &[RecordedParent],
    (lookup, branch, tip): (&crate::release_model::MemberLookup, &str, &CommitId),
) -> anyhow::Result<Result<bool, String>> {
    let Some(context) = stacked else {
        return Ok(Ok(false));
    };
    let members = StackedHistoryContext {
        carried: parents,
        ..context
    };
    if crate::release_model::integrates(members, recorded, lookup, (branch, tip))? {
        return Ok(Ok(true));
    }
    let Some(replaced) = crate::release_model::replaced_member(recorded, lookup, branch) else {
        return Ok(Ok(false));
    };
    Ok(
        match crate::release_model::carries_member_line(members, replaced, (branch, tip))? {
            MemberHistory::Stacked(stacked) => Err(format!(
                "{}; rebase it off the trunk before advancing onto it",
                stacked.detail
            )),
            MemberHistory::CarriedMerges { .. }
            | MemberHistory::Landed { .. }
            | MemberHistory::Linear => Ok(false),
        },
    )
}

/// One note per local branch a cut will not carry: membership is the release's
/// parent set, and a branch joins or moves only through a stated `include` or
/// `advance`. Saying so is what keeps "it exists locally" from silently
/// meaning "it ships", without anyone having to remember to ask. Each note
/// names the verb that would actually take the branch, so it never points at
/// an `include` that verb would refuse. A branch the trunk already has, tip
/// included, is said so whether or not the release carries a parent of it:
/// `include` and `advance` both refuse a tip the trunk reaches
/// ([`trunk_reaches`]), and the note that read one as merely absent sent the
/// reader to `include` for a fix the trunk had, when a rebase was the way in.
fn local_branch_notes(input: &LocalBranchNotes<'_>) -> anyhow::Result<Vec<String>> {
    let LocalBranchNotes {
        repo,
        reference,
        release,
        parents,
        trunks,
        stacked,
        branches,
        recorded,
    } = *input;
    let parents: Vec<CommitId> = parents.iter().map(|parent| parent.commit.clone()).collect();
    let mut notes = Vec::new();
    for (branch, tip) in branches {
        if repo.is_ancestor(tip, release)? {
            continue;
        }
        // A branch built on top of the release descends from every member, which
        // ancestry alone reads as "advanced". It is neither advanced nor
        // includable as it stands: both verbs refuse it, because carrying it would
        // put the cut in its own successor's ancestry. The same goes for a branch
        // whose history carries any release merge.
        if repo.is_ancestor(release, tip)? {
            notes.push(format!(
                "{branch} is stacked on {reference} rather than the trunk; rebase it off the \
                 trunk before including it"
            ));
            continue;
        }
        let merged = match branch_history_note(stacked, branch, tip)? {
            Ok(merged) => merged,
            Err(note) => {
                notes.push(note);
                continue;
            }
        };
        let succession = MemberSuccession::of(repo, trunks, tip)?;
        let lookup = member_parents(&succession, &parents, recorded, branch)?;
        let integrates = if merged {
            match merge_branch_verdict(stacked, &parents, recorded, (&lookup, branch, tip))? {
                Ok(integrates) => integrates,
                Err(note) => {
                    notes.push(note);
                    continue;
                }
            }
        } else {
            false
        };
        if succession.tip_landed()? {
            notes.push(lookup.parents.first().map_or_else(
                || {
                    format!(
                        "{branch} is not in {reference}: the trunk already has it, merged after \
                         the release's base; `knives release rebase` onto a trunk that has it \
                         brings it in"
                    )
                },
                |parent| {
                    format!(
                        "{branch} was released as {} in {reference} and the trunk now has the \
                         whole branch, tip included; `knives release rebase` retires the landed \
                         parent and brings the rest in",
                        parent.short()
                    )
                },
            ));
            continue;
        }
        // The branch is one shell word inside each command a person pastes.
        let word = crate::ledger::shell_word(branch);
        notes.push(match (lookup.parents.first(), lookup.evidence) {
            (None, _) => {
                format!("{branch} is not in {reference}; `knives release include {word}` adds it")
            }
            (Some(_), MemberEvidence::Succession) if integrates => format!(
                "{branch} merges {} member(s) of {reference} and builds on them; `knives \
                 release include {word}` adds it beside them",
                lookup.parents.len()
            ),
            (Some(_), MemberEvidence::Succession) => format!(
                "{branch} has advanced past its parent in {reference}; \
                 `knives release advance {word}` moves it"
            ),
            (Some(parent), MemberEvidence::Record) => format!(
                "{branch} was released as {} in {reference} and has since been rebased outside \
                 jj; `knives release advance {word}` moves it through that record",
                parent.short()
            ),
            (Some(parent), MemberEvidence::LandedRecord) => format!(
                "{branch}'s released parent {} in {reference} has landed upstream and the \
                 branch kept going; `knives release advance {word}` moves it, \
                 `knives release rebase` retires the landed parent",
                parent.short()
            ),
        });
    }
    Ok(notes)
}

/// The name a stacked-history finding uses for one release parent: its
/// local bookmark when one still holds it, otherwise the bare commit — a
/// parent that has been renamed or lost its bookmark is still a real member.
fn parent_label(parent: &ReleaseParent) -> String {
    parent
        .bookmarks
        .iter()
        .find_map(|reference| match reference {
            BookmarkRef::Local(branch) => Some(branch.to_string()),
            BookmarkRef::Remote { .. } => None,
        })
        .unwrap_or_else(|| parent.commit.short().to_owned())
}

/// One direct parent of a release, and what still identifies its commit.
#[derive(Debug, serde::Serialize)]
pub struct MemberRow {
    pub commit: CommitId,
    /// Every bookmark still on the parent, verbatim — a `keep/…` anchor is a
    /// bookmark like any other and shows up by name.
    pub held_by: Vec<String>,
    /// Branches that continue the parent ([`BranchSuccessions`]), rendered as
    /// `feat/x advanced to <tip12>`. Empty + empty `held_by` = a bare commit.
    pub advanced: Vec<String>,
    /// A trunk-reachable parent is the base of a legacy cut, not a member.
    pub base_parent: bool,
    /// An earlier write of the release a fast-forward push gave it
    /// ([`crate::release_model::EarlierWrites::carriers`]): no member, and
    /// labelled so.
    pub carrier: bool,
}

/// The structural and semantic membership of one release.
#[derive(Debug, serde::Serialize)]
pub struct MembersReport {
    pub repo: String,
    pub release: String,
    pub commit: CommitId,
    /// The repository's own parent list — `git rev-list --parents` semantics
    /// via jj-lib, never text (the audit's worst instrument error was counting
    /// `^parent` lines in commit-message prose).
    pub parent_count: usize,
    pub members: Vec<MemberRow>,
    /// `--verify` only: `audit_cut`'s four buckets, reusing the cut path's
    /// phrasing, and each member's lines ([`CutAudit::members`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audit: Option<CutAudit>,
    /// Each false line of the release commit's parent block read against
    /// its parents, then of the merge below it where `--verify` read the
    /// members there, each with the commit whose message holds it
    /// ([`read_parent_block`]). Read under `--verify` only: empty without it.
    pub false_parent_lines: Vec<FalseParentLine>,
    pub notes: Vec<String>,
    pub problems: Vec<String>,
}

/// A false line of a parent block ([`ParentBlock::false_lines`]) and the
/// commit whose message holds it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FalseParentLine {
    pub commit: CommitId,
    pub line: String,
}

/// Gather one parent's current holders, descendants, and trunk relation. A
/// carrier is no branch's parent, so no branch is read as continuing it.
fn member_row(
    opened: &Repo,
    (parent, carrier): (ReleaseParent, bool),
    trunk: Option<&CommitId>,
    successions: &BranchSuccessions<'_>,
) -> anyhow::Result<MemberRow> {
    let advanced = if carrier {
        Vec::new()
    } else {
        successions
            .successors_of(&parent.commit)?
            .into_iter()
            .map(|(branch, tip)| format!("{branch} advanced to {}", tip.short()))
            .collect()
    };
    let base_parent = trunk.map_or(Ok(false), |trunk| opened.is_ancestor(&parent.commit, trunk))?;
    Ok(MemberRow {
        commit: parent.commit,
        held_by: parent
            .bookmarks
            .into_iter()
            .map(|bookmark| bookmark.to_string())
            .collect(),
        advanced,
        base_parent,
        carrier,
    })
}

/// The rows of a release's direct parents, each carrier among them
/// ([`EarlierWrites::carriers`]) labelled.
fn parent_rows(
    opened: &Repo,
    (parents, writes): (Vec<ReleaseParent>, &EarlierWrites),
    (trunk, successions): (Option<&CommitId>, &BranchSuccessions<'_>),
) -> anyhow::Result<Vec<MemberRow>> {
    let parent_commits: Vec<CommitId> =
        parents.iter().map(|parent| parent.commit.clone()).collect();
    let carriers = writes.carriers(&parent_commits);
    parents
        .into_iter()
        .map(|parent| {
            let carrier = carriers.contains(&parent.commit);
            member_row(opened, (parent, carrier), trunk, successions)
        })
        .collect()
}

/// Whether a row is one the content audit holds the release to: neither a
/// legacy cut's base nor an earlier write of the release.
const fn is_member(member: &MemberRow) -> bool {
    !member.base_parent && !member.carrier
}

/// The label audit buckets use for a member row.
fn member_label(member: &MemberRow) -> String {
    let source = member.held_by.first().map(String::as_str).or_else(|| {
        member
            .advanced
            .first()
            .and_then(|advanced| advanced.split_once(" advanced to "))
            .map(|(branch, _)| branch)
    });
    source.map_or_else(
        || member.commit.short().to_owned(),
        |source| format!("{source}@{}", member.commit.short()),
    )
}

/// The release the release `name` at `commit` replaced.
///
/// `--verify` reads it against that release, never a later one
/// ([`gather_members`]). In a dated series: the newest release strictly
/// older by the series' order, read by its own name or, asked by its commit,
/// by the newest dated name on it. On a fixed branch: the branch's release
/// in hand, for a commit the ledger records no write of (a candidate); a
/// recorded write replaced an earlier one this reading does not name. One
/// with none follows none, and carries nothing forward; so does one that
/// reaches its candidate.
fn release_replaced(
    opened: &Repo,
    (entry, tips): (&RepoEntry, &BookmarkTips),
    (name, commit): (&str, &CommitId),
    ledger: &[Entry],
) -> anyhow::Result<Option<CommitId>> {
    let scheme = entry.release_scheme();
    let replaced = if let ReleaseScheme::Fixed(_) = scheme {
        // Only a write of the release counts as recorded: a notch or any
        // other event naming the commit is none.
        let recorded = crate::release_model::series_writes(ledger, &scheme, None)
            .iter()
            .any(|write| write.commit == *commit);
        (!recorded)
            .then(|| crate::release_model::previous_release_for_cut(entry, tips))
            .flatten()
    } else {
        let asked = BookmarkRef::parse(name).branch().as_str().to_owned();
        let named = if scheme.cut_key(&asked).is_some() {
            Some(asked)
        } else {
            // Only our own release refs name the commit: an upstream or
            // other foreign ref of a release name is none of ours.
            tips.iter()
                .filter(|(reference, at)| {
                    *at == commit && is_our_release(reference, &scheme, entry.publish_remote())
                })
                .map(|(reference, _)| reference.branch().as_str().to_owned())
                .filter(|branch| scheme.cut_key(branch).is_some())
                .max_by(|left, right| scheme.cut_key(left).cmp(&scheme.cut_key(right)))
        };
        named.and_then(|named| crate::release_model::release_replaced_by(entry, tips, &named))
    };
    Ok(match replaced.map(|(_, previous)| previous) {
        Some(previous) if previous != *commit && !opened.is_ancestor(commit, &previous)? => {
            Some(previous)
        }
        _ => None,
    })
}

/// The merge that names a release's members for `--verify`, with its
/// parents: for a release whose commit has one parent (a hand edit on top of
/// its cut), the nearest merge on its first-parent line that `trunk` does not
/// reach. `None` for a release with other than one parent, or with no such
/// merge: its own parents name its members.
fn composing_merge(
    opened: &Repo,
    parents: &[CommitId],
    trunk: &CommitId,
) -> anyhow::Result<Option<(CommitId, Vec<CommitId>)>> {
    let [only] = parents else {
        return Ok(None);
    };
    let mut only = only.clone();
    loop {
        if opened.is_ancestor(&only, trunk)? {
            return Ok(None);
        }
        let below = opened.parent_commits(only.as_str())?;
        match below.as_slice() {
            [] => return Ok(None),
            [next] => only = next.clone(),
            _ => return Ok(Some((only, below))),
        }
    }
}

/// The false lines `--verify` reads ([`read_parent_block`]): the release
/// `commit`'s parent block against its own `parents`, then, where it read
/// the members from the merge below it ([`composing_merge`]), that merge's
/// block against the merge's parents.
fn false_parent_lines(
    opened: &Repo,
    (commit, parents): (&CommitId, &[CommitId]),
    merge: Option<&(CommitId, Vec<CommitId>)>,
) -> anyhow::Result<Vec<FalseParentLine>> {
    let mut lines = Vec::new();
    let merge = merge.map(|(merge, below)| (merge, below.as_slice()));
    for (commit, parents) in std::iter::once((commit, parents)).chain(merge) {
        let message = opened.description_of(commit.as_str())?;
        lines.extend(
            read_parent_block(&message, parents)
                .false_lines
                .into_iter()
                .map(|line| FalseParentLine {
                    commit: commit.clone(),
                    line,
                }),
        );
    }
    Ok(lines)
}

/// The content audit that `--verify` runs on the release `commit`
/// ([`gather_members`]).
///
/// The release is asked for as `name` and recorded as `release`. Each of
/// `rows` that is a member ([`is_member`]) is read by its own lines from its
/// base, with the release's historical pins, against the release it replaced
/// ([`release_replaced`]). The drift is measured from that release, explained
/// by the members' fork point with `trunk`; with no such release there is no
/// drift check ([`audit_cut`]).
fn members_audit(
    (opened, fork): (&Repo, &Fork<'_>),
    (name, release, commit): (&str, &str, &CommitId),
    (ledger, tips): (&[Entry], &BookmarkTips),
    (trunk, rows): (&CommitId, &[MemberRow]),
) -> anyhow::Result<CutAudit> {
    let entry = fork.entry;
    let members: Vec<(String, CommitId)> = rows
        .iter()
        .filter(|member| is_member(member))
        .map(|member| (member_label(member), member.commit.clone()))
        .collect();
    let follows = release_replaced(opened, (entry, tips), (name, commit), ledger)?;
    let pins = crate::release_pins::Pins::for_release(ledger, release);
    let member_tips: Vec<CommitId> = members.iter().map(|(_, tip)| tip.clone()).collect();
    let fork_point = opened.fork_point_of(&member_tips, trunk)?;
    audit_cut(
        &fork.checkout.path,
        &members,
        CutSubject::Committed(commit),
        AuditContext {
            previous: follows.as_ref(),
            forward_members: None,
            pins: &pins,
            releases: &known_releases(ledger, entry, tips),
            upstream_trunk: trunk,
            trunk_parents: &[],
            trunk_parent_base: None,
            drift_trunk: &fork_point,
            drift_from: follows
                .as_ref()
                .map(|previous| (previous, DriftBase::PreviousRelease)),
            concealed: None,
        },
    )
}

/// Gather the parents, holders, and optional content audit for a named release.
///
/// `ledger` is the fork's ledger: the writes it records under the name, with
/// the publish remote's commit of it where it is one, are the carriers a row
/// labels ([`EarlierWrites`]). `verify` reads each member's own lines
/// (`--verify`), each from its base ([`unpinned_member_base`]) with active
/// historical pins, against the release
/// it replaced, never a later one ([`release_replaced`]). A member that
/// release holds and that lacks only lines that release also lacks is
/// carried from it, and the report says so per member; a member whose lines
/// the tree does not hold otherwise reads as missing, however the release
/// came to drop them. A release whose commit is a hand edit on top of its
/// cut is verified through that cut's parents ([`composing_merge`]): its
/// rows are those, and a note says so. `verify` also reads the false lines
/// of the release commit's parent block, and of that cut's
/// ([`false_parent_lines`]).
pub fn gather_members(
    opened: &Repo,
    fork: &Fork<'_>,
    name: &str,
    (ledger, verify): (&[Entry], bool),
) -> anyhow::Result<MembersReport> {
    let entry = fork.entry;
    let commit = opened.resolve_commit(name)?;
    let parents = opened.parent_commits(commit.as_str())?;
    let parent_count = parents.len();
    let trunk_name = entry.trunk_ref();
    let mut problems = Vec::new();
    let trunk = match opened.resolve_commit(&trunk_name) {
        Ok(trunk) => Some(trunk),
        Err(error) => {
            problems.push(format!(
                "cannot resolve upstream trunk {trunk_name}: {error}"
            ));
            None
        }
    };
    let trunks = trunk_positions(opened, entry)?;
    let tips = opened.bookmark_tips()?;
    let branches = carried_from_tips(&tips, entry.trunk(), &entry.release_scheme());
    let successions = BranchSuccessions::of(opened, &trunks, &branches)?;
    // The ledger records writes under the name, never under a remote's ref.
    let release = BookmarkRef::parse(name).branch().clone();
    let published = tips.get(&BookmarkRef::Remote {
        branch: release.clone(),
        remote: RemoteName::new(entry.publish_remote()),
    });
    let writes = EarlierWrites::read(opened, release.as_str(), ledger, published)?;
    let mut notes = Vec::new();
    let historical = if verify
        && crate::release_model::recorded_write_events(ledger, release.as_str())
            .any(|(event, _)| crate::release_model::inherited_predecessor(event).is_some())
    {
        let base = trunk
            .as_ref()
            .map(|trunk| members_base(opened, &commit, trunk))
            .transpose()?;
        let reading = crate::release_model::read_release_in_hand(
            opened,
            (ledger, release.as_str()),
            (&writes, &commit),
            base.as_ref(),
        )?;
        reading.inherited_predecessor.is_some() && reading.kept.is_none()
    } else {
        false
    };
    let composing = match (&trunk, verify) {
        (Some(trunk), true) if !historical => composing_merge(opened, &parents, trunk)?,
        _ => None,
    };
    let read = composing.as_ref().map_or(&parents, |(_, below)| below);
    if composing.is_some() {
        notes.push(format!(
            "{} has one parent; --verify reads the members of the merge below it",
            commit.short()
        ));
    }
    let false_parent_lines = if verify {
        false_parent_lines(opened, (&commit, &parents), composing.as_ref())?
    } else {
        Vec::new()
    };
    let members = parent_rows(
        opened,
        (release_parents(&tips, read), &writes),
        (trunk.as_ref(), &successions),
    )?;
    let audit = if verify {
        trunk
            .as_ref()
            .map(|trunk| {
                members_audit(
                    (opened, fork),
                    (name, release.as_str(), &commit),
                    (ledger, &tips),
                    (trunk, &members),
                )
            })
            .transpose()?
    } else {
        None
    };
    Ok(MembersReport {
        repo: fork.checkout.path.display().to_string(),
        release: name.to_owned(),
        commit,
        parent_count,
        members,
        audit,
        false_parent_lines,
        notes,
        problems,
    })
}

/// The rows of a members report's false parent lines.
///
/// One row for each ([`false_parent_line_text`]), then what `knives release
/// adopt` does with them: where the release commit itself holds one, adopt
/// writes its lines again where the release is unpublished and jj's default
/// rule does not hold it immutable; where the merge below it does, adopt
/// leaves that merge's lines as they are, since it writes only the release
/// commit's.
fn false_parent_rows(report: &MembersReport) -> Vec<String> {
    let mut rows: Vec<String> = report
        .false_parent_lines
        .iter()
        .map(|false_line| {
            format!(
                "!! {}",
                false_parent_line_text(&false_line.commit, &false_line.line)
            )
        })
        .collect();
    let lines = &report.false_parent_lines;
    if lines
        .iter()
        .any(|false_line| false_line.commit == report.commit)
    {
        rows.push(format!(
            "  `knives release adopt` writes the parent lines of {} again where the release \
             is unpublished and jj's default rule does not hold it immutable",
            report.commit.short()
        ));
    }
    if let Some(merge) = lines
        .iter()
        .find(|false_line| false_line.commit != report.commit)
    {
        rows.push(format!(
            "  `knives release adopt` writes only the parent lines of {}, never those of {} \
             below it",
            report.commit.short(),
            merge.commit.short()
        ));
    }
    rows
}

/// Render the gathered parent state and optional audit in the cut command's words.
pub fn render_members(report: &MembersReport) -> String {
    use crate::ledger::inline_human_text;
    // The release, its holders, its advancing branches and the audit's
    // labels are names read from the repository; git takes a C1 character
    // in a ref name, and jj imports such a ref as a remote bookmark.
    let mut lines = vec![format!(
        "{} @ {} — {} parents",
        inline_human_text(&report.release),
        report.commit.short(),
        report.parent_count
    )];
    let label =
        crate::release_model::carrier_label(BookmarkRef::parse(&report.release).branch().as_str());
    for member in &report.members {
        let mut description = inline_human_text(&member.held_by.join(", "));
        if !member.advanced.is_empty() {
            if !description.is_empty() {
                description.push_str(", ");
            }
            description.push_str(&inline_human_text(&member.advanced.join(", ")));
        }
        if member.carrier {
            description = if description.is_empty() {
                inline_human_text(&label)
            } else {
                format!("{} ({description})", inline_human_text(&label))
            };
        }
        if description.is_empty() {
            description.push_str("bare commit — nothing holds it");
        }
        if member.base_parent {
            description.push_str(" (base parent)");
        }
        lines.push(format!("- {} {description}", member.commit.short()));
    }
    if let Some(audit) = &report.audit {
        lines.extend(audit.supersessions.lines());
        for name in &audit.carried {
            lines.push(carried_row(name, CarriedFrom::Followed));
        }
        for (name, by) in &audit.unresolved {
            lines.push(unresolved_row(name, by));
            lines.extend(audit.unresolved_lines_of(name));
        }
        for name in &audit.inconclusive {
            lines.push(format!(
                "  {}: content check inconclusive ({INCONCLUSIVE_WHY})",
                inline_human_text(name)
            ));
            lines.extend(audit.lost_lines_of(name));
        }
        for member in report.members.iter().filter(|member| is_member(member)) {
            let name = member_label(member);
            if !audit.carried.contains(&name)
                && !audit
                    .unresolved
                    .iter()
                    .any(|(unresolved, _)| *unresolved == name)
                && !audit.inconclusive.contains(&name)
                && !audit.missing.contains(&name)
            {
                lines.push(format!(
                    "  {}: carried (replay empty)",
                    inline_human_text(&name)
                ));
            }
        }
        for name in &audit.missing {
            lines.push(format!(
                "  !! {}: the cut tree is missing or diverges from the member's content",
                inline_human_text(name)
            ));
            lines.extend(audit.lost_lines_of(name));
        }
        // A file that changed since the release the audit measured from, with
        // no member or trunk explaining it.
        lines.extend(
            audit
                .unexplained
                .iter()
                .map(|file| unexplained_row(file, DriftBase::PreviousRelease)),
        );
        lines.extend(audit.words_lines());
    }
    lines.extend(false_parent_rows(report));
    // A note quotes jj, the forge or a consumer's pin files; the report keeps
    // the raw text for `--json`, and this line is the one a terminal reads.
    lines.extend(
        report
            .notes
            .iter()
            .map(|note| format!("! {}", inline_human_text(note))),
    );
    // A problem can name a path from disk or another machine's ledger ref.
    lines.extend(
        report
            .problems
            .iter()
            .map(|problem| format!("!! {}", crate::ledger::problem_human_text(problem))),
    );
    lines.join("\n")
}

pub fn render(plan: &Plan) -> String {
    let mut lines: Vec<String> = plan
        .problems
        .iter()
        .map(|problem| format!("!! {}", crate::ledger::problem_human_text(problem)))
        .chain(
            plan.notes
                .iter()
                .map(|note| format!("! {}", crate::ledger::inline_human_text(note))),
        )
        .collect();
    let Some(release) = &plan.release else {
        return lines.join("\n");
    };

    // The release and the parents' bookmarks are names read from the
    // repository, which a remote can give a C1 character.
    lines.push(format!(
        "{}: {}",
        plan.repo,
        crate::ledger::inline_human_text(release)
    ));
    let stacked = plan
        .base_findings
        .iter()
        .filter(|finding| finding.kind == FindingKind::StackedHistory)
        .count();
    lines.push(if stacked == 0 {
        format!("  {} parent(s), flat", plan.parents.len())
    } else {
        format!(
            "  {} parent(s), {stacked} stacked on a prior merge",
            plan.parents.len()
        )
    });
    lines.extend(plan.parent_lines(release));

    if plan.stale.is_empty() {
        lines.push("  every parent is still its branch tip".to_owned());
    } else {
        lines.push(format!("  {} stale parent(s):", plan.stale.len()));
        for finding in &plan.stale {
            lines.push(format!(
                "    {}",
                crate::ledger::inline_human_text(&finding.detail)
            ));
        }
    }
    for finding in &plan.base_findings {
        lines.push(format!(
            "  !! {}",
            crate::ledger::inline_human_text(&finding.detail)
        ));
    }

    // The verdict line below says "nothing pins this release" on its own; a
    // heading over an empty list added a line about a consumer that may not exist.
    if !plan.pins.is_empty() {
        lines.push("  pinned by:".to_owned());
        lines.push(crate::pins::render(&plan.pins));
    }
    // A consumer that could not be consulted may hold the pin the verdict would
    // deny; the census refuses the same no-pin claim after a failed scan.
    lines.push(if plan.pins_unknown {
        "  pinned-ness unknown: a consumer could not be consulted (see above)".to_owned()
    } else {
        match repair_effect(
            &plan.pins,
            BookmarkRef::parse(release).branch(),
            plan.published.as_ref(),
        ) {
            RepairEffect::RepairInPlace => {
                "  at least one consumer follows the branch: repair in place, no new dated name"
                    .to_owned()
            }
            RepairEffect::NewDatedName => {
                "  every pin of this release is frozen: editing it reaches nobody; the next cut \
             needs a new dated suffix"
                    .to_owned()
            }
            // The list above may name pins of something else — an older cut, a
            // tag of the consumer's own — so the verdict says which claim it makes.
            RepairEffect::Unpinned if plan.pins.is_empty() => {
                "  nothing pins this release: either is safe".to_owned()
            }
            RepairEffect::Unpinned => {
                "  none of these pins is of this release: either is safe".to_owned()
            }
        }
    });
    lines.push(
        "  planning by default. `knives release cut [name]` names a new cut of this \
           composition verbatim; `include`, `drop` and `advance` edit it. Nothing here \
           ever pushes."
            .to_owned(),
    );
    lines.join("\n")
}

/// Findings mean act; notes mean we could not answer. A command that reports a
/// problem in its text and still exits zero lets a CI gate go green on a broken
/// forge login or an unopenable repository.
pub const fn exit_for(plan: &Plan) -> Exit {
    if !plan.problems.is_empty() {
        return Exit::Incomplete;
    }
    if plan.stale.is_empty() && plan.base_findings.is_empty() {
        Exit::Ok
    } else {
        Exit::Findings
    }
}

#[cfg(test)]
mod reap_enumeration_tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::*;
    use crate::ids::{BookmarkRef, BranchName, CommitId, RemoteName};

    fn local(name: &str, commit: &str) -> (BookmarkRef, CommitId) {
        (
            BookmarkRef::Local(BranchName::new(name)),
            CommitId::new(commit),
        )
    }

    fn remote(name: &str, remote: &str, commit: &str) -> (BookmarkRef, CommitId) {
        (
            BookmarkRef::Remote {
                branch: BranchName::new(name),
                remote: RemoteName::new(remote),
            },
            CommitId::new(commit),
        )
    }

    #[test]
    fn every_ref_of_a_superseded_dated_name_is_enumerated_on_any_remote_but_upstream() {
        // Given: two dated cuts with refs scattered across remotes (the shape a
        // pre-knives fork accumulates), upstream's own semver branch, and a work branch.
        let tips: BookmarkTips = [
            local("release/2026-08-04", "aaa"),
            remote("release/2026-08-04", "release", "aaa"),
            remote("release/2026-08-04", "publish2", "aaa"),
            remote("release/2026-08-04", "git", "aaa"),
            local("release/2026-08-05", "bbb"),
            remote("release/2026-08-05", "release", "bbb"),
            remote("release/0.3.190", "upstream", "ccc"),
            remote("release/2026-07-01", "upstream", "ddd"),
            local("feat/x", "eee"),
        ]
        .into_iter()
        .collect();

        let superseded = superseded_dated_releases(&tips, &ReleaseScheme::Dated, "release");
        let names: Vec<String> = superseded.iter().map(|(r, _)| r.to_string()).collect();

        // Then: only the older dated name, on every remote except upstream and git.
        assert_eq!(
            names,
            vec![
                "release/2026-08-04".to_owned(),
                "release/2026-08-04@publish2".to_owned(),
                "release/2026-08-04@release".to_owned(),
            ]
        );
    }

    #[test]
    fn an_upstream_dated_ref_never_votes_on_which_cut_is_newest() {
        // Given: upstream carries a dated-shaped name NEWER than our newest cut.
        // It must neither appear in the output nor make OUR newest look superseded
        // — the reaper would otherwise forget and abandon the live release.
        let tips: BookmarkTips = [
            local("release/2026-08-05", "aaa"),
            remote("release/2026-08-05", "release", "aaa"),
            remote("release/2026-09-01", "upstream", "bbb"),
            local("release/2026-08-04", "ccc"),
        ]
        .into_iter()
        .collect();
        let names: Vec<String> = superseded_dated_releases(&tips, &ReleaseScheme::Dated, "release")
            .iter()
            .map(|(r, _)| r.to_string())
            .collect();
        assert_eq!(names, vec!["release/2026-08-04".to_owned()]);
    }

    #[test]
    fn a_third_remotes_dated_ref_never_votes_on_which_cut_is_newest() {
        // Given: a mirror/colleague remote carries a dated name newer than our
        // live cut. It must not outrank the live release (the vote trusts only
        // local/origin/release, like newest_release); its own stale ref is still
        // enumerated for cleanup.
        let tips: BookmarkTips = [
            local("release/2026-08-05", "aaa"),
            remote("release/2026-08-05", "release", "aaa"),
            remote("release/2026-09-01", "publish2", "bbb"),
        ]
        .into_iter()
        .collect();
        let names: Vec<String> = superseded_dated_releases(&tips, &ReleaseScheme::Dated, "release")
            .iter()
            .map(|(r, _)| r.to_string())
            .collect();
        assert_eq!(names, vec!["release/2026-09-01@publish2".to_owned()]);
    }

    #[test]
    fn superseded_refs_are_sorted_by_name_before_ref_kind() {
        // Given: two superseded names, each represented locally and on a remote.
        let tips: BookmarkTips = [
            local("release/2026-08-04", "aaa"),
            remote("release/2026-08-04", "release", "aaa"),
            local("release/2026-08-03", "bbb"),
            remote("release/2026-08-03", "release", "bbb"),
            local("release/2026-08-05", "ccc"),
        ]
        .into_iter()
        .collect();

        // When: the reaper candidates are enumerated.
        let names: Vec<String> = superseded_dated_releases(&tips, &ReleaseScheme::Dated, "release")
            .iter()
            .map(|(r, _)| r.to_string())
            .collect();

        // Then: refs for each dated name remain adjacent.
        assert_eq!(
            names,
            vec![
                "release/2026-08-03".to_owned(),
                "release/2026-08-03@release".to_owned(),
                "release/2026-08-04".to_owned(),
                "release/2026-08-04@release".to_owned(),
            ]
        );
    }

    #[test]
    fn the_newest_dated_name_is_never_superseded_even_when_only_remote() {
        // The newest cut may exist only as a remote ref in a fresh clone.
        let tips: BookmarkTips = [
            local("release/2026-08-04", "aaa"),
            remote("release/2026-08-05.2", "release", "bbb"),
        ]
        .into_iter()
        .collect();
        let names: Vec<String> = superseded_dated_releases(&tips, &ReleaseScheme::Dated, "release")
            .iter()
            .map(|(r, _)| r.to_string())
            .collect();
        assert_eq!(names, vec!["release/2026-08-04".to_owned()]);
    }

    #[test]
    fn each_series_reaps_only_its_own_superseded_cuts() {
        // Given: two default-series cuts and two series-9.2 cuts, the 9.2 ones
        // dated later than every default cut.
        let tips: BookmarkTips = [
            local("release/2026-10-19", "aaa"),
            local("release/2026-10-20", "bbb"),
            local("release/9.2/2026-10-21", "ccc"),
            local("release/9.2/2026-10-22", "ddd"),
        ]
        .into_iter()
        .collect();
        let names = |scheme: &ReleaseScheme| -> Vec<String> {
            superseded_dated_releases(&tips, scheme, "origin")
                .iter()
                .map(|(r, _)| r.to_string())
                .collect()
        };
        // Then: each series keeps its own newest cut live; neither series'
        // later dates supersede the other's.
        assert_eq!(names(&ReleaseScheme::Dated), vec!["release/2026-10-19"]);
        assert_eq!(
            names(&ReleaseScheme::Series(crate::ids::SeriesName::new("9.2"))),
            vec!["release/9.2/2026-10-21"]
        );
        // And: every series' cut is a release commit, never an orphan.
        assert_eq!(our_dated_release_commits(&tips, "origin").len(), 4);
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::*;
    use crate::ids::BranchName;

    fn pin(kind: PinKind) -> Pin {
        Pin {
            file: "pyproject.toml".to_owned(),
            line: 1,
            reference: "release/2026-07-28".to_owned(),
            kind,
            locked: None,
            on_scheme: true,
            source: String::new(),
        }
    }

    #[test]
    fn one_following_consumer_means_repair_in_place() {
        // A needless dated name burns the name and forces a re-pin nobody wanted.
        let pins = vec![pin(PinKind::Frozen), pin(PinKind::Follows)];
        assert_eq!(
            repair_effect(&pins, &BranchName::new("release/2026-07-28"), None),
            RepairEffect::RepairInPlace
        );
    }

    #[test]
    fn all_frozen_means_a_new_dated_name() {
        assert_eq!(
            repair_effect(
                &[pin(PinKind::Frozen)],
                &BranchName::new("release/2026-07-28"),
                None
            ),
            RepairEffect::NewDatedName
        );
    }

    #[test]
    fn nothing_pinning_it_leaves_the_choice_open() {
        assert_eq!(
            repair_effect(&[], &BranchName::new("release/2026-07-28"), None),
            RepairEffect::Unpinned
        );
    }

    #[test]
    fn a_pin_frozen_on_another_release_does_not_freeze_this_one() {
        // The consumer sits frozen on an older cut; editing the release in hand
        // reaches it neither way, so it must not block the edit. Judged over every
        // pin, a fork with one such consumer could edit no release at all.
        let pins = [pin(PinKind::Frozen)];
        assert_eq!(
            repair_effect(&pins, &BranchName::new("release/2026-08-31"), None),
            RepairEffect::Unpinned
        );
        assert_eq!(
            repair_effect(
                &pins,
                BookmarkRef::parse("release/2026-07-28@release").branch(),
                None
            ),
            RepairEffect::NewDatedName,
            "the publish remote's view of the same release is the same release"
        );
    }

    #[test]
    fn an_off_scheme_pin_alone_leaves_the_repair_choice_open() {
        // A consumer pinned at its own tag is not consuming releases: repairing in
        // place cannot reach it and a new dated name would not either — also when
        // the release has a published commit to compare against.
        let mut off_scheme = pin(PinKind::Frozen);
        off_scheme.on_scheme = false;
        off_scheme.reference = "acme-pin-0.4.47.dev7".to_owned();
        let published = CommitId::new(PUBLISHED);
        assert_eq!(
            repair_effect(
                &[off_scheme],
                &BranchName::new("acme-pin-0.4.47.dev7"),
                Some(&published)
            ),
            RepairEffect::Unpinned
        );
    }

    #[test]
    fn a_following_pin_last_resolved_at_the_published_commit_is_not_frozen_there() {
        // `?branch=integration#<sha>`: the lock says where the follower resolved
        // last time, not where it is held. Counting it as a pin of this release
        // would let one such consumer, next to a genuinely frozen one, turn the
        // verdict back into "repair in place" — the edit allowed, reaching nobody.
        let published = CommitId::new(PUBLISHED);
        let release = BranchName::new("release/2026-09-11");
        let mut follower = sha_pin("integration");
        follower.kind = PinKind::Follows;
        follower.locked = Some(PUBLISHED.to_owned());
        assert_eq!(
            repair_effect(&[follower.clone()], &release, Some(&published)),
            RepairEffect::Unpinned
        );
        assert_eq!(
            repair_effect(&[sha_pin(PUBLISHED), follower], &release, Some(&published)),
            RepairEffect::NewDatedName
        );
    }

    const PUBLISHED: &str = "c2638ddd8d5dd9127cb8b9ba2c2e349a3b79782b";

    /// A consumer that pins the fork by raw commit, the way a lockfile written
    /// from an installed commit does: `?rev=<sha>`.
    fn sha_pin(reference: &str) -> Pin {
        Pin {
            file: "uv.lock".to_owned(),
            line: 2008,
            reference: reference.to_owned(),
            kind: PinKind::Frozen,
            locked: None,
            on_scheme: false,
            source: String::new(),
        }
    }

    #[test]
    fn a_consumer_frozen_on_the_published_commit_pins_the_release() {
        // The consumer never names the release: its lockfile carries the exact
        // commit the publish remote holds for it. That is a frozen pin of this
        // release, so editing it in place reaches nobody and the next cut needs
        // a new dated name. Judged by name alone, the same fork read as unpinned
        // and both gates were wrong at once.
        let published = CommitId::new(PUBLISHED);
        let release = BranchName::new("release/2026-09-11");
        assert_eq!(
            repair_effect(&[sha_pin(PUBLISHED)], &release, Some(&published)),
            RepairEffect::NewDatedName
        );
        assert_eq!(
            repair_effect(&[sha_pin("c2638ddd")], &release, Some(&published)),
            RepairEffect::NewDatedName,
            "an abbreviated commit is the same pin"
        );
    }

    #[test]
    fn a_consumer_frozen_on_another_commit_does_not_freeze_this_release() {
        // Frozen on some other commit — an older cut, a tag of its own — the
        // consumer is reached neither by an edit nor by a new name.
        let published = CommitId::new(PUBLISHED);
        let release = BranchName::new("release/2026-09-11");
        assert_eq!(
            repair_effect(
                &[sha_pin("55a837ea6c1f0d2b3a4c5d6e7f8091a2b3c4d5e6")],
                &release,
                Some(&published)
            ),
            RepairEffect::Unpinned
        );
        assert_eq!(
            repair_effect(&[sha_pin("c2638d")], &release, Some(&published)),
            RepairEffect::Unpinned,
            "fewer than seven hex digits is not a commit pin"
        );
        assert_eq!(
            repair_effect(&[sha_pin(PUBLISHED)], &release, None),
            RepairEffect::Unpinned,
            "with no published commit to compare against, a raw commit pins nothing knowable"
        );
    }

    #[test]
    fn a_lock_fragment_at_the_published_commit_counts_whatever_the_reference_names() {
        // A lockfile can carry `?rev=<tag>#<sha>`: the reference is a tag of the
        // consumer's own, but the lock resolved it to this release's commit.
        let published = CommitId::new(PUBLISHED);
        let mut tagged = sha_pin("acme-pin-0.4.47.dev7");
        tagged.locked = Some("c2638ddd8d5d".to_owned());
        assert_eq!(
            repair_effect(
                &[tagged],
                &BranchName::new("release/2026-09-11"),
                Some(&published)
            ),
            RepairEffect::NewDatedName
        );
    }

    #[test]
    fn carried_branches_excludes_the_configured_trunk_not_the_name_main() {
        // A fork of a dev-trunk upstream may carry a branch literally named main;
        // that branch is work, and dev is the one that is not.
        // (Constructed through the pure filter, mirroring maintained_branches.)
        let tips: crate::detect::BookmarkTips = [
            (
                BookmarkRef::Local(BranchName::new("dev")),
                CommitId::new("aaa"),
            ),
            (
                BookmarkRef::Local(BranchName::new("main")),
                CommitId::new("bbb"),
            ),
            (
                BookmarkRef::Local(BranchName::new("feat/x")),
                CommitId::new("ccc"),
            ),
        ]
        .into_iter()
        .collect();
        let names: Vec<String> = carried_from_tips(&tips, "dev", &crate::ids::ReleaseScheme::Dated)
            .into_iter()
            .map(|(branch, _)| branch)
            .collect();
        assert!(!names.contains(&"dev".to_owned()));
        assert!(names.contains(&"main".to_owned()));
    }

    #[test]
    fn a_fixed_release_branch_is_a_cut_not_carried_cargo() {
        // Given: a fixed integration cut alongside the configured trunk and feature work.
        let fixed = crate::ids::ReleaseScheme::Fixed(BranchName::new("integration"));
        let tips: crate::detect::BookmarkTips = [
            (
                BookmarkRef::Local(BranchName::new("integration")),
                CommitId::new("aaa"),
            ),
            (
                BookmarkRef::Local(BranchName::new("feat/x")),
                CommitId::new("bbb"),
            ),
            (
                BookmarkRef::Local(BranchName::new("dev")),
                CommitId::new("ccc"),
            ),
        ]
        .into_iter()
        .collect();
        // When: the next cut's carried branches are gathered.
        let carried = carried_from_tips(&tips, "dev", &fixed);
        // Then: only the feature is cargo; the fixed branch advances in place.
        assert_eq!(carried, vec![("feat/x".to_owned(), CommitId::new("bbb"))]);
    }

    /// Nothing in a release report that this process did not write — a path a
    /// jj diff named, a note quoting the forge, a finding detail built from jj
    /// text, a consumer's pin — may carry a terminal control sequence out to
    /// the reader. The plan keeps the raw text for `--json`; this is the line
    /// a terminal reads.
    #[test]
    fn a_control_character_in_a_plan_reaches_the_terminal_escaped() {
        let raw = "a\u{7}b";
        let finding = |detail: &str| {
            Finding::new(
                FindingKind::StackedHistory,
                Subject::Branch(BranchName::new("feat/alpha")),
                detail,
            )
        };
        let plan = Plan {
            repo: "work".to_owned(),
            release: Some("release/2026-07-28".to_owned()),
            notes: vec![raw.to_owned()],
            stale: vec![finding(raw)],
            base_findings: vec![finding(raw)],
            pins: vec![Pin {
                file: raw.to_owned(),
                reference: raw.to_owned(),
                ..pin(PinKind::Frozen)
            }],
            ..Plan::default()
        };
        let rendered = render(&plan);
        assert!(!rendered.contains('\u{7}'), "{rendered}");
        assert_eq!(
            rendered.matches("a\u{fffd}b").count(),
            5,
            "note, stale detail, base finding, pin file and pin reference: {rendered}"
        );
        assert_eq!(plan.notes[0], raw, "the plan itself keeps the raw note");
    }

    #[test]
    fn a_control_character_in_a_members_report_reaches_the_terminal_escaped() {
        let raw = "src/a\u{7}b.rs";
        let report = MembersReport {
            repo: "work".to_owned(),
            release: "release/2026-07-28".to_owned(),
            commit: CommitId::new(PUBLISHED),
            parent_count: 0,
            members: Vec::new(),
            audit: Some(CutAudit {
                unexplained: vec![raw.to_owned()],
                ..CutAudit::default()
            }),
            false_parent_lines: vec![FalseParentLine {
                commit: CommitId::new(PUBLISHED),
                line: format!("parent {raw} from feat/alpha"),
            }],
            notes: vec![raw.to_owned()],
            problems: Vec::new(),
        };
        let rendered = render_members(&report);
        assert!(!rendered.contains('\u{7}'), "{rendered}");
        assert_eq!(
            rendered.matches("src/a\u{fffd}b.rs").count(),
            3,
            "the unexplained diff path, the false parent line and the note: {rendered}"
        );
    }

    #[test]
    fn a_control_character_in_a_conflicted_path_reaches_the_terminal_escaped() {
        let rendered = conflict_guidance("release/2026-08-30", &["src/a\u{7}b.rs".to_owned()], &[]);
        assert!(!rendered.contains('\u{7}'), "{rendered}");
        assert!(rendered.contains("src/a\u{fffd}b.rs"), "{rendered}");
    }

    /// Two parents of a release, and a commit that is neither.
    const ALPHA: &str = "1f0c3d9b2a8e47c6b5d4e3f2a1b0c9d8e7f6a5b4";
    const BETA: &str = "7e6d5c4b3a291807f6e5d4c3b2a1908f7e6d5c4b";
    const NOT_A_PARENT: &str = "b854636e0f1e2d3c4b5a69788796a5b4c3d2e1f0";

    fn alpha_and_beta() -> Vec<CommitId> {
        vec![CommitId::new(ALPHA), CommitId::new(BETA)]
    }

    /// The [`ParentBlock`] with these false lines and missing parents.
    fn block(false_lines: &[&str], missing: &[&str]) -> ParentBlock {
        ParentBlock {
            false_lines: false_lines.iter().map(ToString::to_string).collect(),
            missing: missing.iter().copied().map(CommitId::new).collect(),
        }
    }

    /// The [`ParentBlock`] of a message with no block: every parent missing.
    fn no_block() -> ParentBlock {
        block(&[], &[ALPHA, BETA])
    }

    #[test]
    fn parent_block_with_a_line_per_parent_is_true() {
        // Given: a cut's message, as `Cut::message` writes it.
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha\nparent {BETA} from \
             feat/beta"
        );
        let cut = Cut::from_carried(
            "release/2026-08-04".to_owned(),
            &[
                ("feat/alpha".to_owned(), CommitId::new(ALPHA)),
                ("feat/beta".to_owned(), CommitId::new(BETA)),
            ],
        );

        // When/Then: it is true, and it is what a cut writes.
        let read = read_parent_block(&message, &alpha_and_beta());
        assert_eq!(read, block(&[], &[]));
        assert!(read.is_true());
        assert_eq!(cut.message(), message);
    }

    #[test]
    fn parent_block_a_full_id_that_is_no_parent_is_false() {
        // Given: alpha's line names the commit alpha was before it was
        // rewritten in place.
        let message = format!(
            "release: release/2026-08-04\n\nparent {NOT_A_PARENT} from feat/alpha\nparent {BETA} \
             from feat/beta\n"
        );

        // When/Then: that line is false, and alpha has no line.
        let read = read_parent_block(&message, &alpha_and_beta());
        assert_eq!(
            read,
            block(
                &[&format!("parent {NOT_A_PARENT} from feat/alpha")],
                &[ALPHA]
            )
        );
        assert!(!read.is_true());
    }

    #[test]
    fn parent_block_a_twelve_character_prefix_of_a_parent_is_false() {
        let prefix = CommitId::new(ALPHA).short().to_owned();
        let message = format!(
            "release: release/2026-08-04\n\nparent {prefix} from feat/alpha\nparent {BETA} from \
             feat/beta\n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[&format!("parent {prefix} from feat/alpha")], &[ALPHA])
        );
    }

    #[test]
    fn parent_block_a_parent_id_in_upper_case_is_false() {
        let upper = ALPHA.to_uppercase();
        let message = format!(
            "release: release/2026-08-04\n\nparent {upper} from feat/alpha\nparent {BETA} from \
             feat/beta\n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[&format!("parent {upper} from feat/alpha")], &[ALPHA])
        );
    }

    #[test]
    fn parent_block_a_line_with_no_from_or_no_id_is_false() {
        // Given: as a cut, plus a line with an id and no `from`, and a line
        // `parent ` with no id, which reads as `parent` once its trailing
        // space is dropped.
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha\nparent {BETA} from \
             feat/beta\nparent {ALPHA}\nparent \n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[&format!("parent {ALPHA}"), "parent"], &[])
        );
    }

    #[test]
    fn parent_block_two_lines_naming_one_parent_are_true() {
        // Given: two branches hold alpha, so the cut names it twice.
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha\nparent {ALPHA} from \
             keep/alpha\nparent {BETA} from feat/beta\n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );
    }

    #[test]
    fn parent_block_a_parent_with_no_line_is_missing() {
        let message = format!("release: release/2026-08-04\n\nparent {BETA} from feat/beta\n");

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[ALPHA])
        );
    }

    #[test]
    fn parent_block_lines_in_another_order_than_the_parents_are_true() {
        let message = format!(
            "release: release/2026-08-04\n\nparent {BETA} from feat/beta\nparent {ALPHA} from \
             feat/alpha\n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );
    }

    #[test]
    fn parent_block_is_absent_from_a_message_a_person_wrote() {
        let message = format!(
            "Merge alpha and beta\n\nparent {ALPHA} from feat/alpha\nparent {BETA} from \
             feat/beta\n"
        );

        assert_eq!(read_parent_block(&message, &alpha_and_beta()), no_block());
    }

    #[test]
    fn parent_block_is_absent_from_a_message_of_only_the_first_line() {
        assert_eq!(
            read_parent_block("release: release/2026-08-04\n", &alpha_and_beta()),
            no_block()
        );
        assert_eq!(
            read_parent_block("release: release/2026-08-04", &alpha_and_beta()),
            no_block()
        );
    }

    #[test]
    fn parent_block_is_absent_from_an_empty_message() {
        assert_eq!(read_parent_block("", &alpha_and_beta()), no_block());
    }

    #[test]
    fn parent_block_is_absent_where_the_second_line_is_not_empty() {
        let message = format!(
            "release: release/2026-08-04\nparent {ALPHA} from feat/alpha\nparent {BETA} from \
             feat/beta\n"
        );

        assert_eq!(read_parent_block(&message, &alpha_and_beta()), no_block());
    }

    #[test]
    fn parent_block_a_later_paragraph_is_not_read() {
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha\nparent {BETA} from \
             feat/beta\n\nparent {NOT_A_PARENT} from feat/old\n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );
    }

    #[test]
    fn parent_block_a_line_that_does_not_start_parent_is_no_parent_line() {
        // Given: between the parents' lines, a line that names a commit that
        // is no parent, and does not start `parent `.
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha\n  parent \
             {NOT_A_PARENT} from feat/old\nparent {BETA} from feat/beta\n"
        );

        // When/Then: it is neither false nor a line of a parent, and the
        // line after it is read.
        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );
    }

    #[test]
    fn parent_block_with_crlf_line_ends_reads_as_with_lf() {
        let message = format!(
            "release: release/2026-08-04\r\n\r\nparent {ALPHA} from feat/alpha\r\nparent {BETA} \
             from feat/beta\r\n"
        );
        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );

        // And: a false line is held without its `\r`.
        let message = format!(
            "release: release/2026-08-04\r\n\r\nparent {NOT_A_PARENT} from feat/alpha\r\nparent \
             {BETA} from feat/beta\r\n"
        );
        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(
                &[&format!("parent {NOT_A_PARENT} from feat/alpha")],
                &[ALPHA]
            )
        );
    }

    #[test]
    fn parent_block_under_another_release_name_reads_as_usual() {
        let message = format!(
            "release: release/2026-09-01\n\nparent {ALPHA} from feat/alpha\nparent {BETA} from \
             feat/beta\n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );
    }

    #[test]
    fn parent_block_with_a_trailing_newline_is_true() {
        // Given: the cut's message as the jj command line stores it.
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha\nparent {BETA} from \
             feat/beta\n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );
    }

    #[test]
    fn parent_block_ends_at_a_line_of_spaces() {
        // Given: a line of spaces between the two parents' lines.
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha\n \t \nparent {BETA} \
             from feat/beta\n"
        );

        // When/Then: the block ends there; beta's line is a later paragraph.
        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[BETA])
        );
    }

    #[test]
    fn parent_block_with_trailing_spaces_after_an_id_or_a_source_is_true() {
        // Given: spaces and a tab after alpha's source, and a tab and a
        // space after the `from` that follows beta's id, with no source.
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha \t \nparent {BETA} \
             from\t \n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );
    }

    #[test]
    fn parent_block_that_is_empty_names_no_parent() {
        // Given: `composition_message` of no parents: the first line, two
        // empty lines, then the delta.
        let message = composition_message("release/2026-08-04", &[], "dropped feat/alpha");
        assert_eq!(
            message,
            "release: release/2026-08-04\n\n\ndropped feat/alpha"
        );

        // When/Then: no parent line: every parent missing, no false line.
        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[ALPHA, BETA])
        );
    }

    #[test]
    fn parent_block_with_an_empty_source_is_true() {
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from \nparent {BETA} from feat/beta\n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );
    }

    #[test]
    fn parent_block_does_not_check_the_source() {
        // Given: each id true, each source a branch at the other commit.
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from feat/beta\nparent {BETA} from \
             feat/alpha\n"
        );

        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );
    }

    #[test]
    fn a_release_message_splits_into_its_block_and_what_follows() {
        // Given: a block, the paragraph a write added, and one a person added.
        let message = format!(
            "release: release/2026-08-04\r\n\r\nparent {ALPHA} from feat/alpha\r\nnoted by \
             hand \t\r\n\r\nrebased onto main\n\nby hand\n"
        );
        let alpha_line = format!("parent {ALPHA} from feat/alpha");

        // When/Then: each line read without its `\r` and its trailing spaces
        // and tabs, and written with its `\n` alone dropped; the paragraphs
        // after the block from the line after the empty line that ends it.
        let (_, start) = release_first_line(&message).expect("the message starts `release: `");
        let (block, rest) = release_message(&message, start).expect("the message has a block");
        let alpha_written = format!("{alpha_line}\r");
        assert_eq!(
            block,
            [
                BlockText {
                    read: &alpha_line,
                    written: &alpha_written
                },
                BlockText {
                    read: "noted by hand",
                    written: "noted by hand \t\r"
                },
            ]
        );
        assert_eq!(rest, Some("rebased onto main\n\nby hand\n"));
        // And: a block that runs to the message's end has no empty line that
        // ends it.
        let to_the_end = format!("release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha");
        let (_, start) = release_first_line(&to_the_end).expect("the message starts `release: `");
        assert_eq!(
            release_message(&to_the_end, start).map(|(_, rest)| rest),
            Some(None)
        );
    }

    #[test]
    fn parent_block_reads_spaces_or_tabs_between_a_lines_words() {
        // Given: alpha's line with two spaces after `parent` and a tab and a
        // space between its id and `from`; beta's line `parentx`, which is
        // no parent line, and its own line with a tab after each word.
        let message = format!(
            "release: release/2026-08-04\n\nparent  {ALPHA}\t from feat/alpha\nparentx {BETA} \
             from feat/beta\nparent\t{BETA}\tfrom\tfeat/beta"
        );

        // When/Then: alpha's line names alpha, beta's line with tabs names
        // beta, and `parentx` is no line.
        assert_eq!(
            read_parent_block(&message, &alpha_and_beta()),
            block(&[], &[])
        );
    }

    /// Alpha and beta, each with the branch it is from, in parent order.
    fn alpha_and_beta_sources() -> Vec<(String, CommitId)> {
        vec![
            ("feat/alpha".to_owned(), CommitId::new(ALPHA)),
            ("feat/beta".to_owned(), CommitId::new(BETA)),
        ]
    }

    /// [`rewritten_parent_block`] of `message` for `release/2026-08-04`,
    /// whose parents are alpha and beta.
    fn rewrite(message: &str) -> Option<RewrittenParentBlock> {
        rewritten_parent_block("release/2026-08-04", message, &alpha_and_beta_sources())
    }

    /// Assert that [`rewrite`] of `old` is `new`, with each line dropped,
    /// added and kept, and that `new` reads back true of alpha and beta, so
    /// that a second adopt finds nothing to write.
    fn assert_rewritten(old: &str, new: &str, (dropped, added, kept): (&[&str], &[&str], &[&str])) {
        let owned = |lines: &[&str]| lines.iter().map(ToString::to_string).collect();
        let expected = RewrittenParentBlock {
            message: new.to_owned(),
            dropped: owned(dropped),
            added: owned(added),
            kept: owned(kept),
        };
        assert_eq!(rewrite(old), Some(expected), "{old:?}");
        assert!(
            read_parent_block(new, &alpha_and_beta()).is_true(),
            "{new:?}"
        );
    }

    #[test]
    fn parent_block_rewrite_replaces_a_false_line_with_the_parents_line() {
        // Given: alpha's line names the commit alpha was before it was
        // rewritten in place, under a first line that names another release.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let message =
            format!("release: release/2026-09-01\n\n{false_line}\nparent {BETA} from feat/beta");

        // When/Then: the false line is dropped, alpha's line is written from
        // its source in parent order, and the first line stays as written,
        // though it names another release.
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        assert_rewritten(
            &message,
            &format!("release: release/2026-09-01\n\n{alpha_line}\nparent {BETA} from feat/beta"),
            (&[&false_line], &[&alpha_line], &[]),
        );
    }

    #[test]
    fn parent_block_rewrite_adds_a_line_for_a_missing_parent() {
        let message = format!("release: release/2026-08-04\n\nparent {BETA} from feat/beta\n");

        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        assert_rewritten(
            &message,
            &format!("release: release/2026-08-04\n\n{alpha_line}\nparent {BETA} from feat/beta\n"),
            (&[], &[&alpha_line], &[]),
        );
    }

    #[test]
    fn parent_block_rewrite_of_a_block_that_ends_the_message_keeps_its_final_newline() {
        // Given: a first line, an empty line, then a block that runs to the
        // end of the message, its last line ended by `\n`, as `jj describe
        // -m` writes it; alpha's line is false.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let beta_line = format!("parent {BETA} from feat/beta");
        let message = format!("release: release/2026-08-04\n\n{false_line}\n{beta_line}\n");

        // When/Then: the new block, then a `\n`, as the old message ended.
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        assert_rewritten(
            &message,
            &format!("release: release/2026-08-04\n\n{alpha_line}\n{beta_line}\n"),
            (&[&false_line], &[&alpha_line], &[]),
        );
    }

    #[test]
    fn parent_block_rewrite_of_a_crlf_block_that_ends_the_message_keeps_its_final_newline() {
        // Given: the same with `\r\n` line ends throughout.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let beta_line = format!("parent {BETA} from feat/beta");
        let message = format!("release: release/2026-08-04\r\n\r\n{false_line}\r\n{beta_line}\r\n");

        // When/Then: the new block, beta's kept last line with its `\r`, then
        // a `\n`, as the old message ended.
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        assert_rewritten(
            &message,
            &format!("release: release/2026-08-04\r\n\n{alpha_line}\n{beta_line}\r\n"),
            (&[&false_line], &[&alpha_line], &[]),
        );
    }

    #[test]
    fn parent_block_rewrite_keeps_the_empty_line_that_ends_the_message_after_the_block() {
        // Given: a block that an empty line ends at the very end of the
        // message: `\n`, as `jj describe -m` keeps it, or a line of three
        // spaces with no line end; alpha's line is false.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let beta_line = format!("parent {BETA} from feat/beta");
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        for closing in ["\n", "   "] {
            let message =
                format!("release: release/2026-08-04\n\n{false_line}\n{beta_line}\n{closing}");

            // When/Then: the new block, then a plain empty line, though
            // nothing follows it.
            assert_rewritten(
                &message,
                &format!("release: release/2026-08-04\n\n{alpha_line}\n{beta_line}\n\n"),
                (&[&false_line], &[&alpha_line], &[]),
            );
        }
    }

    #[test]
    fn parent_block_rewrite_keeps_the_empty_line_that_ends_a_crlf_message_after_the_block() {
        // Given: the same with `\r\n` line ends throughout, the empty line
        // `\r\n` ending the message.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let beta_line = format!("parent {BETA} from feat/beta");
        let message =
            format!("release: release/2026-08-04\r\n\r\n{false_line}\r\n{beta_line}\r\n\r\n");

        // When/Then: the new block, beta's kept last line with its `\r`, then
        // its `\n` and a plain empty line.
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        assert_rewritten(
            &message,
            &format!("release: release/2026-08-04\r\n\n{alpha_line}\n{beta_line}\r\n\n"),
            (&[&false_line], &[&alpha_line], &[]),
        );
    }

    #[test]
    fn parent_block_rewrite_keeps_two_true_lines_of_one_parent() {
        // Given: two branches hold alpha, so it has two lines; beta's line
        // is false.
        let false_line = format!("parent {NOT_A_PARENT} from feat/beta");
        let message = format!(
            "release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha\n{false_line}\nparent \
             {ALPHA} from keep/alpha"
        );

        // When/Then: both of alpha's lines stay, in message order, before
        // beta's.
        let beta_line = format!("parent {BETA} from feat/beta");
        assert_rewritten(
            &message,
            &format!(
                "release: release/2026-08-04\n\nparent {ALPHA} from feat/alpha\nparent \
                 {ALPHA} from keep/alpha\n{beta_line}"
            ),
            (&[&false_line], &[&beta_line], &[]),
        );
    }

    #[test]
    fn parent_block_rewrite_keeps_a_later_paragraph_byte_for_byte() {
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        let block = format!("{alpha_line}\nparent {BETA} from feat/beta");
        for after in [
            "included feat/beta\n\nby hand,  with spaces \t\r\n",
            "included feat/beta\n\nby hand",
        ] {
            // Given: a write's paragraph and one a person added, with and
            // without a newline at the end.
            let message = format!(
                "release: release/2026-08-04\n\n{false_line}\nparent {BETA} from \
                 feat/beta\n\n{after}"
            );

            // When/Then: they follow the block, byte for byte.
            assert_rewritten(
                &message,
                &format!("release: release/2026-08-04\n\n{block}\n\n{after}"),
                (&[&false_line], &[&alpha_line], &[]),
            );
        }
    }

    #[test]
    fn parent_block_rewrite_of_a_message_with_no_block_loses_no_line() {
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        let beta_line = format!("parent {BETA} from feat/beta");
        let release_line = "release: release/2026-08-04";
        let named = format!("{release_line}\n\n{alpha_line}\n{beta_line}");
        let first = "release: release/2026-09-01";
        let kept = format!("{first}\n\n{alpha_line}\n{beta_line}");
        let by_hand = format!("Merge alpha and beta\n\n{alpha_line}\n");
        let parents: &[&str] = &[&alpha_line, &beta_line];
        let with_release_line: &[&str] = &[release_line, &alpha_line, &beta_line];
        for (old, new, added) in [
            // A message a person wrote, which names the parents: the block
            // under `release: <name>`, which is added, then the whole old
            // message.
            (
                by_hand.clone(),
                format!("{named}\n\n{by_hand}"),
                with_release_line,
            ),
            // A first line that starts `release: ` alone, with and without
            // its newline: that line as written, then the block, then a `\n`
            // where the old message ended in one.
            (first.to_owned(), kept.clone(), parents),
            (format!("{first}\n"), format!("{kept}\n"), parents),
            // `release: \r\r` alone, with no newline: kept with both its
            // `\r`, so that it reads back as starting `release: `.
            (
                "release: \r\r".to_owned(),
                format!("release: \r\r\n\n{alpha_line}\n{beta_line}"),
                parents,
            ),
            // A second line that is not empty: that first line, the block,
            // then what follows the first line's line end, so the first line
            // is written once.
            (
                format!("{first}\n{alpha_line}\n{beta_line}"),
                format!("{kept}\n\n{alpha_line}\n{beta_line}"),
                parents,
            ),
            // An empty message: the block under `release: <name>` alone,
            // which is added.
            (String::new(), named, with_release_line),
        ] {
            assert_rewritten(&old, &new, (&[], added, &[]));
        }
    }

    #[test]
    fn parent_block_rewrite_keeps_a_first_line_with_trailing_spaces() {
        // Given: a first line that names another release, with two trailing
        // spaces, over a block whose alpha line is false, and a paragraph.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let message = format!(
            "release: release/2026-09-01  \n\n{false_line}\nparent {BETA} from feat/beta\n\nby \
             hand\n"
        );

        // When/Then: the first line stays as written, its spaces included.
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        assert_rewritten(
            &message,
            &format!(
                "release: release/2026-09-01  \n\n{alpha_line}\nparent {BETA} from \
                 feat/beta\n\nby hand\n"
            ),
            (&[&false_line], &[&alpha_line], &[]),
        );
    }

    #[test]
    fn parent_block_rewrite_keeps_a_crlf_first_line_that_names_another_release() {
        // Given: `\r\n` line ends throughout, under a first line that names
        // another release.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let message = format!(
            "release: release/2026-09-01\r\n\r\n{false_line}\r\nparent {BETA} from \
             feat/beta\r\n\r\nby hand\r\n"
        );

        // When/Then: each kept line stays as written, its `\r` kept and only
        // its `\n` dropped: the first line and beta's true line; the block is
        // joined with `\n`, alpha's added line has no `\r`, and the paragraph
        // after the block keeps its own line ends.
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        assert_rewritten(
            &message,
            &format!(
                "release: release/2026-09-01\r\n\n{alpha_line}\nparent {BETA} from \
                 feat/beta\r\n\nby hand\r\n"
            ),
            (&[&false_line], &[&alpha_line], &[]),
        );
    }

    #[test]
    fn parent_block_rewrite_keeps_a_first_line_that_ends_in_two_crs_whole() {
        // Given: a first line that ends in two `\r`, with and without a tab
        // before them, over alpha's false line and beta's true line. Read,
        // its `\n` and one `\r` dropped, it ends in a `\r`, which is no blank,
        // so it starts `release: `.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        let beta_line = format!("parent {BETA} from feat/beta");
        for first in ["release: \r\r", "release: \t\r\r"] {
            let message = format!("{first}\n\n{false_line}\n{beta_line}");

            // When/Then: the first line stays with both its `\r`, so that the
            // new message reads it as the old one was read, and its block as
            // true.
            assert_rewritten(
                &message,
                &format!("{first}\n\n{alpha_line}\n{beta_line}"),
                (&[&false_line], &[&alpha_line], &[]),
            );
        }
    }

    #[test]
    fn parent_block_rewrite_keeps_a_block_line_that_is_no_parent_line() {
        // Given: between the parents' lines, a line that does not start
        // `parent `, with trailing spaces (a Markdown line break), and beta's
        // true line with trailing spaces too.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let beta_line = format!("parent {BETA} from feat/beta  ");
        let message = format!(
            "release: release/2026-08-04\n\n{false_line}\n  noted by hand  \n{beta_line}\n\nby \
             hand"
        );

        // When/Then: beta's line stays as written, and the other line follows
        // the parents' lines as written, its spaces included.
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        assert_rewritten(
            &message,
            &format!(
                "release: release/2026-08-04\n\n{alpha_line}\n{beta_line}\n  noted by hand  \
                 \n\nby hand"
            ),
            (&[&false_line], &[&alpha_line], &["  noted by hand  "]),
        );
    }

    #[test]
    fn parent_block_rewrite_keeps_a_block_line_that_ends_in_two_crs_whole() {
        // Given: beta's true line, alpha's false line, and a line `parent`
        // that ends in two `\r`. Read, its `\n` and one `\r` dropped, it is
        // `parent\r`, whose word `parent` is followed by a `\r`, which is no
        // blank, so it is no parent line.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let beta_line = format!("parent {BETA} from feat/beta");
        let message = format!(
            "release: release/2026-08-04\n\n{beta_line}\n{false_line}\nparent\r\r\n\nby hand\n"
        );

        // When/Then: the line stays with both its `\r`, its `\n` alone
        // dropped, so that the new message reads it as the old one was read,
        // no parent line, and its block as true; kept as `parent\r`, it would
        // read back as `parent`, a false line. `kept` holds it as the report
        // shows it, one trailing `\r` dropped.
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        assert_rewritten(
            &message,
            &format!(
                "release: release/2026-08-04\n\n{alpha_line}\n{beta_line}\nparent\r\r\n\nby \
                 hand\n"
            ),
            (&[&false_line], &[&alpha_line], &["parent\r"]),
        );
    }

    #[test]
    fn parent_block_rewrite_with_crlf_line_ends() {
        // Given: `\r\n` line ends throughout, and a block line that is no
        // parent line.
        let false_line = format!("parent {NOT_A_PARENT} from feat/alpha");
        let message = format!(
            "release: release/2026-08-04\r\n\r\n{false_line}\r\nnoted by hand\r\nparent {BETA} \
             from feat/beta\r\n\r\nby hand\r\n"
        );

        // When/Then: the block is read as with `\n`; each kept line stays as
        // written, its `\r` kept and only its `\n` dropped: the first line,
        // beta's true line and the line that is no parent line, which `kept`
        // holds as the report shows it, without its `\r`; the block is joined
        // with `\n`, alpha's added line has no `\r`, and the paragraph after
        // the block keeps its own line ends.
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        assert_rewritten(
            &message,
            &format!(
                "release: release/2026-08-04\r\n\n{alpha_line}\nparent {BETA} from \
                 feat/beta\r\nnoted by hand\r\n\nby hand\r\n"
            ),
            (&[&false_line], &[&alpha_line], &["noted by hand"]),
        );
    }

    #[test]
    fn parent_block_rewrite_of_an_empty_block_adds_every_parent() {
        // Given: `composition_message` of no parents.
        let message = composition_message("release/2026-08-04", &[], "dropped feat/gamma");

        // When/Then: a line for each parent, then the paragraph.
        let alpha_line = format!("parent {ALPHA} from feat/alpha");
        let beta_line = format!("parent {BETA} from feat/beta");
        assert_rewritten(
            &message,
            &format!(
                "release: release/2026-08-04\n\n{alpha_line}\n{beta_line}\n\ndropped \
                 feat/gamma"
            ),
            (&[], &[&alpha_line, &beta_line], &[]),
        );
    }

    #[test]
    fn parent_block_rewrite_of_a_true_block_is_none() {
        // Given: the cut's message, a write's with a paragraph, one whose
        // block holds a line that is no parent line, and one under another
        // release's name.
        for message in [
            Cut::from_carried("release/2026-08-04".to_owned(), &alpha_and_beta_sources()).message(),
            composition_message("release/2026-08-04", &alpha_and_beta_sources(), "x"),
            format!(
                "release: release/2026-08-04\n\nparent {BETA} from feat/beta\nnoted\nparent \
                 {ALPHA} from feat/alpha\n"
            ),
            format!(
                "release: release/2026-09-01\n\nparent {ALPHA} from feat/alpha\nparent {BETA} \
                 from feat/beta"
            ),
        ] {
            // When/Then: there is nothing to write.
            assert_eq!(rewrite(&message), None, "{message:?}");
            assert!(read_parent_block(&message, &alpha_and_beta()).is_true());
        }
    }
}

/// A cut that has been checked but not yet made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    pub name: String,
    pub parents: Vec<CommitId>,
    /// Where each parent came from: the branch holding it, the trunk that
    /// reaches it, or its own id when nothing else names it. Records
    /// provenance and pins nothing: a jj octopus's parents are already
    /// specific commits.
    pub provenance: Vec<(CommitId, String)>,
}

impl Cut {
    /// The cut for `carried`. A commit two bookmarks hold — a branch and an
    /// anchor another agent left at its tip — is one parent, named twice in
    /// provenance.
    pub fn from_carried(name: String, carried: &[(String, CommitId)]) -> Self {
        let mut parents: Vec<CommitId> = Vec::with_capacity(carried.len());
        for (_, commit) in carried {
            if !parents.contains(commit) {
                parents.push(commit.clone());
            }
        }
        Self {
            name,
            parents,
            provenance: carried
                .iter()
                .map(|(branch, commit)| (commit.clone(), branch.clone()))
                .collect(),
        }
    }

    /// The message a cut carries, provenance included: its first line, an
    /// empty line, then one line `parent <full commit id> from <source>` for
    /// each entry of `provenance`.
    pub fn message(&self) -> String {
        let mut lines = vec![format!("{RELEASE_LINE}{}", self.name), String::new()];
        lines.extend(
            self.provenance
                .iter()
                .map(|(commit, source)| parent_line(commit, source)),
        );
        lines.join("\n")
    }
}

/// How a release message's first line starts.
const RELEASE_LINE: &str = "release: ";
/// The word a parent line of a release message's parent block starts with.
const PARENT_WORD: &str = "parent";
/// The word between a parent line's id and its source.
const SOURCE_WORD: &str = "from";
/// What parts a parent line's words, and what a line's end may carry that
/// the reader drops: spaces and tabs.
const BLANKS: [char; 2] = [' ', '\t'];

/// The line of a release message's parent block that names `commit`.
///
/// `parent <full commit id> from <source>`: [`Cut::message`] writes each
/// line through it, and [`read_parent_block`] reads a line as true only in
/// this shape.
fn parent_line(commit: &CommitId, source: &str) -> String {
    format!("{PARENT_WORD} {} {SOURCE_WORD} {source}", commit.as_str())
}

/// One line of a release message ([`release_message`]): its first line, or
/// a line of its parent block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlockText<'a> {
    /// The line as [`read_parent_block`] reads it: its `\n` dropped, then one
    /// trailing `\r`, then its trailing spaces and tabs.
    read: &'a str,
    /// The line as the message holds it, its `\n` dropped and nothing else:
    /// what [`rewritten_parent_block`] keeps of a line, the first line and
    /// each block line alike, so that the kept line, ended with `\n`, reads
    /// back as it was read. A line `parent\r\r`, read as `parent\r`, is no
    /// parent line; kept as `parent\r`, one `\r` dropped, it would read back
    /// as `parent`, a false line.
    written: &'a str,
}

impl<'a> BlockText<'a> {
    /// `line`, one line of a message with its `\n` where it has one.
    fn of(line: &'a str) -> Self {
        let written = line.strip_suffix('\n').unwrap_or(line);
        let read = written.strip_suffix('\r').unwrap_or(written);
        Self {
            read: read.trim_end_matches(BLANKS),
            written,
        }
    }
}

/// `message`'s first line as written ([`BlockText`]), and the byte offset
/// past its line end, where the line as read ([`BlockText`]) starts
/// `release: `.
///
/// `None` for an empty message, or one whose first line does not start
/// `release: `. The name after `release: ` is not read.
fn release_first_line(message: &str) -> Option<(&str, usize)> {
    let line = message.split_inclusive('\n').next()?;
    let text = BlockText::of(line);
    text.read
        .starts_with(RELEASE_LINE)
        .then_some((text.written, line.len()))
}

/// Split `message` into its parent block and what follows the block: `Some`
/// of the bytes after the empty line that ends it, where the paragraphs
/// after the block start, empty where nothing follows that line; `None`
/// where the block runs to the end of the message. The caller has found a
/// `release: ` first line ending at `start` ([`release_first_line`]).
///
/// `None` for a message with no block: one whose second line is absent or
/// not empty. Lines end at `\n`, the last one's optional. Each is taken as
/// read ([`BlockText`]), so a line of only spaces is empty and ends the
/// block.
fn release_message(message: &str, start: usize) -> Option<(Vec<BlockText<'_>>, Option<&str>)> {
    let mut lines = message
        .get(start..)?
        .split_inclusive('\n')
        .scan(start, |end, line| {
            *end += line.len();
            Some((*end, BlockText::of(line)))
        });
    if !lines.next()?.1.read.is_empty() {
        return None;
    }
    let mut block = Vec::new();
    for (end, line) in lines {
        if line.read.is_empty() {
            return Some((block, message.get(end..)));
        }
        block.push(line);
    }
    Some((block, None))
}

/// A release message's parent block read against a commit's parents
/// ([`read_parent_block`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentBlock {
    /// Each parent line of the block that names none of the parents, as
    /// [`release_message`] reads it, in message order.
    pub false_lines: Vec<String>,
    /// Each parent that no true line of the block names, in parent order:
    /// every parent, for a message with no block.
    pub missing: Vec<CommitId>,
}

impl ParentBlock {
    /// No false line, and a true line for each parent.
    pub const fn is_true(&self) -> bool {
        self.false_lines.is_empty() && self.missing.is_empty()
    }
}

/// Read `message`'s parent block ([`release_message`]) against `parents`.
///
/// A line of the block that starts with the word `parent` is a parent line,
/// read as `parent <full commit id> from <source>`, its words parted by
/// spaces or tabs: its id, the word after `parent`, is compared whole with
/// each parent's full id, so a prefix or another case names none, and the
/// word `from` follows it, then the source, which is not read. It is true
/// where it names a parent that way, else false, as is `parent ` with no
/// id, read as `parent` once its trailing space is dropped. A block line
/// that does not start with the word `parent` is no parent line, and the
/// paragraphs after the block are not read.
pub fn read_parent_block(message: &str, parents: &[CommitId]) -> ParentBlock {
    let sorted = sort_block(message, parents);
    ParentBlock {
        false_lines: sorted.false_lines.into_iter().map(str::to_owned).collect(),
        missing: sorted.missing.into_iter().cloned().collect(),
    }
}

/// A release message's first line, and the lines of its parent block, each
/// read against a commit's parents once ([`sort_block`]), for
/// [`read_parent_block`] and [`rewritten_parent_block`] alike. Each line is
/// as written or as read ([`BlockText`]), as its field says.
struct SortedBlock<'m, 'p> {
    /// The first line, as written, where it starts `release: `
    /// ([`release_first_line`]).
    first: Option<&'m str>,
    /// Each true line, as written, with the parent it names, in message
    /// order.
    true_lines: Vec<(&'p CommitId, &'m str)>,
    /// Each false line, as read, in message order.
    false_lines: Vec<&'m str>,
    /// Each block line that is no parent line, as written, in message order.
    other: Vec<&'m str>,
    /// Each parent no true line names, in parent order.
    missing: Vec<&'p CommitId>,
    /// What follows the block, byte for byte: `Some` of the bytes after the
    /// empty line that ends it, empty where nothing follows that line;
    /// `None` where the block runs to the end of the message. Where the
    /// message has no block, `Some` of what follows its first line where
    /// that starts `release: `, else of the whole message, where that is not
    /// empty, else `None`.
    after: Option<&'m str>,
}

/// Sort `message`'s parent block ([`release_message`]) against `parents`,
/// each line as [`read_parent_block`] says.
fn sort_block<'m, 'p>(message: &'m str, parents: &'p [CommitId]) -> SortedBlock<'m, 'p> {
    let first = release_first_line(message);
    let split = first.and_then(|(_, start)| release_message(message, start));
    let (block, after) = split.unwrap_or_else(|| {
        let rest = first.map_or(Some(message), |(_, start)| message.get(start..));
        (Vec::new(), rest.filter(|rest| !rest.is_empty()))
    });
    let mut sorted = SortedBlock {
        first: first.map(|(line, _)| line),
        true_lines: Vec::new(),
        false_lines: Vec::new(),
        other: Vec::new(),
        missing: Vec::new(),
        after,
    };
    for line in block {
        match line_kind(line.read, parents) {
            LineKind::Other => sorted.other.push(line.written),
            LineKind::True(parent) => sorted.true_lines.push((parent, line.written)),
            LineKind::False => sorted.false_lines.push(line.read),
        }
    }
    sorted.missing = parents
        .iter()
        .filter(|parent| !sorted.true_lines.iter().any(|(named, _)| named == parent))
        .collect();
    sorted
}

impl SortedBlock<'_, '_> {
    /// No false line, and a true line for each parent: what
    /// [`ParentBlock::is_true`] says of the block [`read_parent_block`] reads
    /// from it.
    const fn is_true(&self) -> bool {
        self.false_lines.is_empty() && self.missing.is_empty()
    }
}

/// What one line of a parent block is, read against a commit's parents
/// ([`line_kind`]).
enum LineKind<'p> {
    /// No parent line: it does not start with the word `parent`.
    Other,
    /// A parent line that names this parent.
    True(&'p CommitId),
    /// A parent line that names none of the parents.
    False,
}

/// What `line`, one line of a parent block as [`release_message`] reads it,
/// is against `parents`, as [`read_parent_block`] says.
fn line_kind<'p>(line: &str, parents: &'p [CommitId]) -> LineKind<'p> {
    let Some(text) = after_word(line, PARENT_WORD) else {
        return LineKind::Other;
    };
    let text = text.trim_start_matches(BLANKS);
    let (id, rest) = text.split_once(BLANKS).unwrap_or((text, ""));
    if after_word(rest.trim_start_matches(BLANKS), SOURCE_WORD).is_none() {
        return LineKind::False;
    }
    parents
        .iter()
        .find(|parent| parent.as_str() == id)
        .map_or(LineKind::False, LineKind::True)
}

/// A release message with its parent block written again
/// ([`rewritten_parent_block`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewrittenParentBlock {
    /// The new message.
    pub message: String,
    /// Each false line of the old block, dropped, as read, in message order.
    pub dropped: Vec<String>,
    /// Each line the rewrite adds: `release: <name>` first, where the old
    /// first line does not start `release: `, then the line written for each
    /// parent the old block named in no true line, in parent order.
    pub added: Vec<String>,
    /// Each line of the old block that is no parent line, kept, in message
    /// order, as the report shows it: as written ([`BlockText`]), one
    /// trailing `\r` dropped. The new message holds it as written.
    pub kept: Vec<String>,
}

/// `message` with its parent block written again so that it is true of the
/// parents in `provenance`, or `None` where it already is
/// ([`read_parent_block`]).
///
/// `provenance` holds each parent of the commit whose message it is, with
/// its source, in parent order. The new message starts with the old first
/// line where it starts `release: `, whatever release it names, as written
/// ([`release_first_line`]); else with `release: <name>`, the first line
/// added. Then come an empty line and the block in parent order: for each
/// parent its true lines of the old block as written, else one line
/// `parent <full commit id> from <source>` with its source. Each old block
/// line that is no parent line follows as written. Where an empty line
/// ended the old block, a plain empty line follows the new block, also
/// where nothing follows it, and then every paragraph after the old block,
/// byte for byte. Where the old message had no block, an empty line and the
/// rest of it follow, where that is not empty: what follows a first line
/// that starts `release: `, else the whole old message.
///
/// A false line of the old block is dropped, and every other line is kept
/// as written ([`BlockText`]), so that it reads back as it was read: in a
/// message with `\r\n` line ends, each kept line keeps its `\r`, and each
/// line the rewrite adds has none. The empty line after the first line is
/// written as a plain empty line, and the lines are joined with `\n`.
/// Where the old block ran to the end of the message, or the old message
/// had no block and nothing after it to keep ([`SortedBlock::after`] is
/// `None`), the new message ends in `\n` where the old one did.
pub fn rewritten_parent_block(
    name: &str,
    message: &str,
    provenance: &[(String, CommitId)],
) -> Option<RewrittenParentBlock> {
    let parents: Vec<CommitId> = provenance
        .iter()
        .map(|(_, commit)| commit.clone())
        .collect();
    let sorted = sort_block(message, &parents);
    if sorted.is_true() {
        return None;
    }
    let mut added = Vec::new();
    let mut written = sorted.first.map_or_else(
        || {
            let line = format!("{RELEASE_LINE}{name}");
            added.push(line.clone());
            line
        },
        str::to_owned,
    );
    let mut lines = Vec::new();
    for (source, parent) in provenance {
        if sorted.missing.contains(&parent) {
            let line = parent_line(parent, source);
            added.push(line.clone());
            lines.push(line);
        } else {
            lines.extend(
                sorted
                    .true_lines
                    .iter()
                    .filter(|(named, _)| *named == parent)
                    .map(|(_, line)| (*line).to_owned()),
            );
        }
    }
    lines.extend(sorted.other.iter().map(|line| (*line).to_owned()));
    written.push_str("\n\n");
    written.push_str(&lines.join("\n"));
    if let Some(after) = sorted.after {
        written.push_str("\n\n");
        written.push_str(after);
    } else if message.ends_with('\n') {
        written.push('\n');
    }
    Some(RewrittenParentBlock {
        message: written,
        dropped: sorted
            .false_lines
            .iter()
            .map(|line| (*line).to_owned())
            .collect(),
        added,
        kept: sorted
            .other
            .iter()
            .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
            .collect(),
    })
}

/// What follows `word` at the start of `text`: the rest after the space or
/// tab that ends the word, or nothing where `text` is the word alone; `None`
/// where `text` does not start with the word.
fn after_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    match text.strip_prefix(word)? {
        "" => Some(""),
        rest => rest.strip_prefix(BLANKS),
    }
}

/// A false line of `commit`'s parent block ([`read_parent_block`]) as a
/// person reads it. The line is text from the repository, so it is escaped
/// ([`crate::ledger::inline_human_text`]).
pub fn false_parent_line_text(commit: &CommitId, line: &str) -> String {
    format!(
        "the message of {} holds `{}`, which names none of its parents as \
         `parent <full commit id> from <source>`",
        commit.short(),
        crate::ledger::inline_human_text(line)
    )
}

/// Name each parent for the release description: the branch holding it, the
/// trunk that reaches it, or its own id when nothing else does.
pub fn parent_sources(
    repo: &Repo,
    entry: &RepoEntry,
    scheme: &ReleaseScheme,
    parents: &[CommitId],
) -> anyhow::Result<Vec<(String, CommitId)>> {
    let tips = repo.bookmark_tips()?;
    let carried = carried_from_tips(&tips, entry.trunk(), scheme);
    let trunk_tip = repo.resolve_commit(&entry.trunk_ref()).ok();
    let mut sources = Vec::new();
    for commit in parents {
        let named = carried
            .iter()
            .find(|(_, tip)| tip == commit)
            .map(|(branch, _)| branch.clone());
        let source = if let Some(named) = named {
            named
        } else if let Some(trunk) = &trunk_tip
            && repo.is_ancestor(commit, trunk)?
        {
            entry.trunk_ref()
        } else {
            commit.short().to_owned()
        };
        sources.push((source, commit.clone()));
    }
    Ok(sources)
}

/// The description of a release after a write.
///
/// A cut's message from the parents' `provenance`, so an edited or rebased
/// release reads exactly like a fresh cut, then `delta` — what the write
/// changed — as its own paragraph.
pub fn composition_message(name: &str, provenance: &[(String, CommitId)], delta: &str) -> String {
    format!(
        "{}\n\n{delta}",
        Cut::from_carried(name.to_owned(), provenance).message()
    )
}

/// The post-construction checks that determine whether a cut is safe to name.
#[derive(Debug, Default, serde::Serialize)]
pub struct CutAudit {
    pub missing: Vec<String>,
    pub unexplained: Vec<String>,
    pub inconclusive: Vec<String>,
    /// Members the cut lacks only lines of that the previous release already
    /// lacked ([`MemberLines::carry_forward`]). Reported, never refused —
    /// the audit charges a cut only with divergence it introduces. Whether
    /// that divergence is a recorded resolution is the caller's question:
    /// each row says how the previous release stands to its recorded writes
    /// ([`carried_row`]).
    pub carried: Vec<String>,
    /// Members the subject lacks only lines of that another member changed
    /// too ([`read_overlaps`]), each with the members whose changes overlap.
    /// Not carried: each is listed with its lines for its review, and makes
    /// `--verify` and a cut exit with findings; it refuses nothing.
    pub unresolved: Vec<(String, String)>,
    /// Members the subject lacks a line of whose newest listing write
    /// ([`AuditContext::forward_members`]) this repository does not hold,
    /// each with that write: nothing here can tell whether that write
    /// already lacked the line, and no older write stands in for it, so
    /// each refuses the cut until that write is fetched, and no
    /// `--allow-drop` lets it through.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<(String, CommitId)>,
    /// Evidence lines for members read through a proven stand-in.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stand_ins: Vec<String>,
    /// Typed transient evidence for the qualified same-name fallbacks used.
    #[serde(skip_serializing_if = "SupersessionEvidence::is_empty")]
    pub supersessions: SupersessionEvidence,
    /// The exact reference selected by the audit's member reader.
    #[serde(skip)]
    pub references: Vec<(CommitId, ListingReference)>,
    /// Each member's own lines against the cut, carried or not, each from its
    /// fork point with the upstream trunk ([`audit_cut`]): what the cut
    /// lacks of them, and the lines it holds only by their words.
    pub members: Vec<MemberLines>,
}

impl CutAudit {
    pub const fn passed(&self) -> bool {
        self.missing.is_empty() && self.unexplained.is_empty() && self.unread.is_empty()
    }

    /// The lines that name what the member labelled `name` lacks, to print
    /// under its row ([`lost_lines`]); none for a member the audit did not
    /// read.
    pub fn lost_lines_of(&self, name: &str) -> Vec<String> {
        self.members
            .iter()
            .find(|lines| lines.label == name)
            .map_or_else(Vec::new, |lines| {
                lost_lines((&lines.lost, &lines.word_step_skipped), LOST_LINE_INDENT)
            })
    }

    /// The lines that name what the member labelled `name` lacks, as
    /// [`Self::lost_lines_of`], with the lines another member changed too,
    /// to print under an unresolved row ([`unresolved_row`]).
    pub fn unresolved_lines_of(&self, name: &str) -> Vec<String> {
        self.members
            .iter()
            .find(|lines| lines.label == name)
            .map_or_else(Vec::new, |lines| {
                let lost: Vec<Lost> = lines
                    .lost
                    .iter()
                    .map(|lost| Lost {
                        carried_forward: false,
                        ..lost.clone()
                    })
                    .collect();
                lost_lines((&lost, &lines.word_step_skipped), LOST_LINE_INDENT)
            })
    }

    /// Each line of every member that the cut holds only by its words, to
    /// print after the rows ([`labelled_words_lines`]).
    pub fn words_lines(&self) -> Vec<String> {
        self.members.iter().flat_map(labelled_words_lines).collect()
    }

    /// Leave out of the drift each file that the composition gate after the
    /// audit judges: each file of `fixes`, the fixes by hand that the series
    /// holds, each at the files where its hold has not ended
    /// ([`adopted_fixes`]).
    ///
    /// A fix is no member's content, so no member tip explains its loss, and
    /// the gate, not the drift check, refuses a subject that lacks it at such
    /// a file, once, naming the file and its adopt. A subject that carries
    /// the fix there while the release it follows lacks it has no drift there
    /// either: the gate finds the file carried. A file that no fix holds stays
    /// in the drift.
    pub fn leave_fixes_to_gate(&mut self, fixes: &SeriesFixes) {
        self.unexplained.retain(|file| {
            !fixes
                .fixes
                .iter()
                .any(|fix| fix.files.iter().any(|held| held.path == *file))
        });
    }
}

/// What a cut audit measures its members and its drift from ([`audit_cut`]).
#[derive(Debug, Clone, Copy)]
pub struct AuditContext<'a> {
    /// The release a member's lost lines may be carried forward from: a
    /// cut's previous release, unless `forward_members` gives each member
    /// its own. `None` carries nothing forward, so a member the subject
    /// lacks a line of is missing, however the subject came to drop it.
    pub previous: Option<&'a CommitId>,
    /// Where each member's lost lines are carried forward from its own
    /// recorded write, not from `previous`: the baseline whose writes give
    /// each member the newest recorded write that lists it
    /// ([`CompositionBaseline::listing_write`], [`member_reference`]), which
    /// a fixed branch's record of its published commit, and a cut of a
    /// release in hand that no knives write measured, read their members
    /// against. A member that no write lists carries nothing forward, as for
    /// a record of a release cut outside knives; one whose write this
    /// repository does not hold is unread where it lacks a line and the
    /// stand-in rule proves no held reference ([`CutAudit::unread`]).
    /// `None`: every member's are carried forward
    /// from `previous`, as for a cut, whose members all come from the
    /// release it duplicates.
    pub forward_members: Option<&'a CompositionBaseline<'a>>,
    /// Historical evidence from this reader's active writes and history horizon.
    pub pins: &'a crate::release_pins::Pins,
    /// The upstream trunk's tip. Each member's own change is the diff from
    /// its base against it ([`Repo::change_base`], [`Repo::release_base`])
    /// to its tip (spec R6), so the trunk's commits after the member's fork
    /// point are never charged to the member.
    pub upstream_trunk: &'a CommitId,
    /// The parents of the subject that the trunk holds, each with where it
    /// came from: no member, but content the subject holds all the same.
    /// Only `release cut NAME --at` audits them, beside its members.
    pub trunk_parents: &'a [(String, CommitId)],
    /// What each of `trunk_parents` is measured from: the fork point of all
    /// the members and the trunk. A trunk parent's own fork point with the
    /// trunk is itself, so its own change would read carried whatever the
    /// subject holds. `None`, where there is no trunk parent, measures each
    /// from its own fork point, as a member.
    pub trunk_parent_base: Option<&'a CommitId>,
    /// The trunk commit whose files explain the drift beside each member's:
    /// a cut's audit base, the commit that the previous release and the
    /// trunk share ([`shared_base`]) or the members' fork point with the
    /// trunk. Only the drift check reads it.
    pub drift_trunk: &'a CommitId,
    /// What the drift is measured from, and what that commit is, which the
    /// row of a file no member explains names ([`unexplained_row`]). `None`
    /// runs no drift check, as for a first cut.
    pub drift_from: Option<(&'a CommitId, DriftBase)>,
    /// The commits knives knows as releases of the series ([`known_releases`]),
    /// which a member may be built on ([`unpinned_member_base`]).
    pub releases: &'a [CommitId],
    /// A hidden commit that the audited cut reads as one this repository
    /// does not hold ([`Repo::concealing`]): the audit's reading takes it so
    /// too, as the gate's does, so no member is read against it. `None` for
    /// every other audit.
    pub concealed: Option<&'a CommitId>,
}

/// The commits knives knows as releases of `entry`'s series.
///
/// Each write the ledger records in it ([`crate::release_model::series_writes`])
/// and the tip of each of our own release refs ([`is_our_release`]). No other
/// commit is one, however it was merged.
pub fn known_releases(ledger: &[Entry], entry: &RepoEntry, tips: &BookmarkTips) -> Vec<CommitId> {
    let scheme = entry.release_scheme();
    let mut releases: Vec<CommitId> = crate::release_model::series_writes(ledger, &scheme, None)
        .into_iter()
        .map(|write| write.commit)
        .collect();
    for (reference, at) in tips {
        if is_our_release(reference, &scheme, entry.publish_remote()) && !releases.contains(at) {
            releases.push(at.clone());
        }
    }
    releases
}

/// Workspaces knives made for a branch that is gone and that nobody holds.
///
/// A workspace is named when its name is the workspace of a branch `recorded`
/// (the branches the fork's ledger names: knives started or noted them), and
/// no branch in `live` maps to it: every bookmark name, local or on any remote,
/// and every branch a live claim holds. A workspace knives never made, a held
/// one (a `knives start` of a release whose name a reap forgot), and the
/// default workspace are never named: telling someone to forget another
/// agent's workspace can destroy its work.
pub fn workspaces_to_clean(
    workspaces: &[String],
    recorded: &[String],
    live: &[String],
) -> Vec<String> {
    let flat = |branches: &[String]| -> BTreeSet<String> {
        branches
            .iter()
            .map(|branch| crate::commands::wip::workspace_for(branch))
            .collect()
    };
    let (recorded, live) = (flat(recorded), flat(live));
    workspaces
        .iter()
        .filter(|name| {
            name.as_str() != "default" && recorded.contains(*name) && !live.contains(*name)
        })
        .cloned()
        .collect()
}

/// Build the candidate cut — in a scratch transaction the audit can read and
/// a failed audit simply drops — and verify it has exactly the parents asked
/// for.
///
/// `Some((previous, carriers))` duplicates the previous release onto the new
/// parent set, keeping its recorded conflict resolutions, with `carriers`,
/// its parents that are earlier writes of its name, left out of what the
/// duplicate measures it against ([`jj::CutSpec::carriers`]). Adding a branch
/// or advancing the base therefore avoids replaying old conflicts. Dropping
/// a branch whose version a resolution by hand took can instead write that
/// file without another member's lines and with no conflict. The cut keeps
/// the duplicate, and its composition gate's hold on each fix by hand
/// ([`adopted_fixes`]) refuses such a candidate. `None` builds a fresh flat
/// merge. Both paths produce a flat octopus of exactly `request.parents`.
/// The parent-count guard catches a silent failure: a cut that dropped a parent
/// looks exactly like one that did not, until work goes missing downstream.
///
/// [`stage_cut`] stores the checked write without making it visible. The
/// recording command pushes its root, repeats the checks, then lands the stage.
pub fn candidate_cut(
    repo: &Path,
    request: &Cut,
    previous: Option<(&CommitId, &[CommitId])>,
) -> anyhow::Result<jj::Candidate> {
    let candidate = jj::candidate_release(
        repo,
        jj::CutSpec {
            source: previous.map(|(previous, _)| previous.clone()),
            parents: request.parents.clone(),
            carriers: previous.map_or_else(Vec::new, |(_, carriers)| carriers.to_vec()),
            message: request.message(),
        },
    )?;
    anyhow::ensure!(
        candidate.parent_count() == request.parents.len(),
        "cut {} came out with {} parents, expected {}; refusing to name it",
        request.name,
        candidate.parent_count(),
        request.parents.len()
    );
    Ok(candidate)
}

/// Rebuild the audited candidate and point the release name at it, as ONE
/// staged operation that no head shows until [`jj::Staged::land`].
///
/// Dated cuts retain ordinary bookmark-movement protection because each name
/// records a new release. Fixed cuts deliberately move their existing release
/// name, which may already exist on the remote. `earlier` are the earlier
/// writes of the release the cut duplicates and `publish_remote` where the
/// name publishes, for what the cut leaves a head nothing holds
/// ([`jj::Candidate::stage`]). The operation is described `knives: cut
/// <name>`, as its landing is.
pub fn stage_cut(
    candidate: jj::Candidate,
    stage: &mut jj::Stage,
    (name, scheme): (&str, &ReleaseScheme),
    (earlier, publish_remote): (&[CommitId], Option<&str>),
) -> anyhow::Result<jj::StagedCut> {
    let motion = match scheme {
        ReleaseScheme::Dated | ReleaseScheme::Series(_) => jj::BookmarkMotion::ForwardOnly,
        ReleaseScheme::Fixed(_) => jj::BookmarkMotion::Anywhere,
    };
    Ok(candidate.stage(
        stage,
        (name, motion),
        (earlier, publish_remote),
        &cut_operation(name),
    )?)
}

/// The description of a cut's operation, staged and landed alike.
pub fn cut_operation(name: &str) -> String {
    format!("knives: cut {name}")
}

/// The cut being audited: an unpublished candidate in its scratch transaction,
/// or a committed commit (how a published cut is re-examined).
#[derive(Debug)]
pub enum CutSubject<'a> {
    Candidate(&'a mut jj::Candidate),
    Committed(&'a CommitId),
    /// An adopt reads the existing hold rules, without the cut-only proof.
    Adopted(&'a CommitId),
}

impl CutSubject<'_> {
    /// The subject's parents, which [`Repo::release_base`] reads: the
    /// candidate's, which is no commit of the repository
    /// ([`jj::Candidate::parents`]), or the cut commit's. Every member of the
    /// audit is one of them, so for a member that the trunk contains they
    /// decide ancestry: its base is its tip. They never give such a member a
    /// base on the trunk's first-parent line.
    fn parents(&self, repo: &Repo) -> anyhow::Result<Vec<CommitId>> {
        match self {
            Self::Candidate(candidate) => Ok(candidate.parents().to_vec()),
            Self::Committed(cut) | Self::Adopted(cut) => Ok(repo.parent_commits(cut.as_str())?),
        }
    }

    /// What the subject holds of a member's own lines: the change from
    /// `fork_point` to `tip`, read path by path
    /// ([`jj::Repo::member_lines`]). `label` names the member in the reading.
    fn member_lines(
        &self,
        repo: &Repo,
        label: &str,
        (fork_point, tip): (&CommitId, &CommitId),
    ) -> anyhow::Result<MemberLines> {
        match self {
            Self::Candidate(candidate) => Ok(candidate.member_lines(label, (fork_point, tip))?),
            Self::Committed(cut) | Self::Adopted(cut) => {
                Ok(repo.member_lines(label, (fork_point, tip), cut)?)
            }
        }
    }

    /// [`Self::member_lines`] at `paths` alone (repository-internal,
    /// `/`-separated).
    fn member_lines_at(
        &self,
        (repo, label): (&Repo, &str),
        (fork_point, tip): (&CommitId, &CommitId),
        paths: &[String],
    ) -> anyhow::Result<MemberLines> {
        match self {
            Self::Candidate(candidate) => {
                Ok(candidate.member_lines_at(label, (fork_point, tip), paths)?)
            }
            Self::Committed(cut) | Self::Adopted(cut) => {
                Ok(repo.member_lines_at(label, (fork_point, tip), (cut, paths))?)
            }
        }
    }

    /// What `git merge-tree --write-tree --merge-base=<base> <subject>
    /// <revision>` makes of the net change `revision` makes from `base`,
    /// with the subject's own `.gitattributes` and git's rename detection
    /// ([`jj::Repo::git_replay_outcome`]): [`RebaseOutcome::Empty`] where the
    /// merged tree is the subject's own, so the subject holds that change.
    fn git_replay_outcome(
        &self,
        repo: &Repo,
        (base, revision): (&CommitId, &CommitId),
    ) -> anyhow::Result<RebaseOutcome> {
        match self {
            Self::Candidate(candidate) => Ok(candidate.git_replay_outcome(revision, base)?),
            Self::Committed(cut) | Self::Adopted(cut) => {
                Ok(repo.git_replay_outcome(revision, base, cut)?)
            }
        }
    }

    fn changed_files_since(
        &mut self,
        repo: &Path,
        previous: &CommitId,
    ) -> anyhow::Result<Vec<String>> {
        match self {
            Self::Candidate(candidate) => Ok(candidate.changed_files_since(previous.as_str())?),
            Self::Committed(cut) | Self::Adopted(cut) => Ok(crate::jj::changed_files_between(
                repo,
                previous.as_str(),
                cut.as_str(),
            )?),
        }
    }
}

impl jj::CompositionTree for CutSubject<'_> {
    fn conflicted_files(&mut self, repo: &Path) -> Result<Vec<String>, jj::JjError> {
        match self {
            Self::Candidate(candidate) => candidate.conflicted_files(),
            Self::Committed(cut) | Self::Adopted(cut) => jj::conflicted_files(repo, cut.as_str()),
        }
    }

    fn uncarried_resolution_paths(
        &mut self,
        repo: &Repo,
        baseline: jj::ResolutionBaseline<'_>,
        resolution: &CommitId,
    ) -> Result<Vec<String>, jj::JjError> {
        match self {
            Self::Candidate(candidate) => {
                candidate.uncarried_resolution_paths(baseline, resolution)
            }
            Self::Committed(cut) | Self::Adopted(cut) => {
                repo.uncarried_resolution_paths(baseline, resolution, cut)
            }
        }
    }

    fn same_path_value(
        &self,
        repo: &Repo,
        other: &CommitId,
        path: &str,
    ) -> Result<bool, jj::JjError> {
        match self {
            Self::Candidate(candidate) => candidate.same_path_value(other, path),
            Self::Committed(cut) | Self::Adopted(cut) => repo.same_path_value(cut, other, path),
        }
    }

    fn reference_hold(
        &self,
        repo: &Repo,
        reference: (&CommitId, &[(String, CommitId)]),
        adopt: (&str, (&CommitId, jj::ResolutionBaseline<'_>)),
    ) -> Result<jj::ReferenceHold, jj::JjError> {
        match self {
            Self::Candidate(candidate) => candidate.reference_hold(reference, adopt),
            Self::Committed(cut) => repo.cut_reference_hold(cut, reference, adopt),
            Self::Adopted(cut) => repo.reference_hold(cut, reference, adopt),
        }
    }
}

/// Verify the cut actually contains what it merged (spec 1.3).
///
/// Each member is read by its own lines (spec R9): its own change is the
/// diff from its base to its tip ([`unpinned_member_base`], then historical pins). Its base is its fork
/// point with `context.upstream_trunk`, or, for a member the trunk contains,
/// the base the subject's parents give it ([`Repo::release_base`]). A member
/// stacked on another member keeps that base. A member built on a release
/// starts at that release. The cut carries a member where it holds each line
/// that the change adds and does not hold again what it removes
/// ([`jj::Repo::member_lines`]).
///
/// A member whose own path holds an unresolved conflict, in the cut or at
/// the member's tip, cannot be read there: it is inconclusive where it lacks
/// nothing else. A member that lacks a line fails the audit, unless
/// `context.previous`, which holds the member, lacks that line too, read
/// from the same base, or another member changed it too ([`read_overlaps`]).
/// With `context.forward_members`, each member is read against its own
/// write instead, the newest recorded write that lists it
/// ([`member_reference`]); a member that no write lists carries nothing
/// forward, and one that lacks a line where this repository does not hold
/// that write is unread ([`CutAudit::unread`]) unless the single stand-in
/// rule proves a held write's composition. A member whose every lost line
/// is otherwise carried forward reads unresolved. Each parent the trunk
/// holds (`context.trunk_parents`) is read
/// beside the members, from `context.trunk_parent_base`.
///
/// The drift is what changed since `context.drift_from`, the release the
/// audited one follows, that no member, trunk parent or trunk explains:
/// merge-invented drift. That release is a cut's `context.previous`. It is
/// apart from `context.previous`, what a member's lost lines may be carried
/// from, because a release cut outside knives has a release it follows but
/// carries nothing forward: a member it lacks is missing. The series' first
/// record outside knives follows no release, and its drift is measured from
/// `context.drift_trunk`, its members' fork point with the trunk. With no
/// `drift_from` there is no drift check, as for a first cut. A caller that
/// holds fixes by hand after the audit leaves their files out of the drift
/// ([`CutAudit::leave_fixes_to_gate`]). Where the cut reads a hidden commit
/// as one this repository does not hold (`context.concealed`), the audit
/// reads it so too ([`Repo::concealing`]).
///
/// Auditing a [`CutSubject::Candidate`] reads a merge that no other observer
/// can see and that a failure simply drops — nothing to compensate, nothing
/// stranded by a crash.
pub fn audit_cut(
    repo: &Path,
    members: &[(String, CommitId)],
    mut subject: CutSubject<'_>,
    context: AuditContext<'_>,
) -> anyhow::Result<CutAudit> {
    let opened = Repo::open(repo)?;
    let opened = match context.concealed {
        Some(commit) => opened.concealing(commit)?,
        None => opened,
    };
    let parents = subject.parents(&opened)?;
    let mut audit = CutAudit::default();
    let read = members.iter().map(|member| (member, None)).chain(
        context
            .trunk_parents
            .iter()
            .map(|parent| (parent, context.trunk_parent_base)),
    );
    for ((name, tip), trunk_parent_base) in read {
        let base = if let Some(base) = trunk_parent_base {
            base.clone()
        } else {
            let ordinary = unpinned_member_base(&opened, tip, (parents.as_slice(), &context))?;
            context
                .pins
                .member_base(&opened, (tip, context.upstream_trunk), &ordinary)?
                .unwrap_or(ordinary)
        };
        let mut lines = subject.member_lines(&opened, name, (&base, tip))?;
        // A line the release held against already lacked is that release's
        // resolution, carried forward, not a loss: refusing it would make
        // every release with a hand-resolved conflict fail its own re-cut
        // forever. The same holds for a file a member adds that a resolution
        // changed, which reads inconclusive. Whether that resolution is
        // recorded is the caller's question, not this audit's: a hand edit
        // nothing recorded may have dropped a member's line, so it is
        // `knives release adopt` that measures it before a cut. Only a member
        // that release holds (its tip is an ancestor of it) carries anything
        // forward: a member new to the subject was never in it, so that
        // release lacks all of the member's lines, and none of that is a
        // resolution.
        //
        // A fixed branch's record and a cut of a release in hand that no
        // knives write measured read each member against its own write
        // instead (`context.forward_members`): the newest recorded write
        // that lists it, so a line that write already lacked is carried
        // forward whichever write the subject follows. Where this repository
        // does not hold that write, only the seven-condition stand-in rule or
        // a later published write of its name ([`member_reference`]) can
        // prove a held reference or the zero outcome; otherwise a lacking
        // member is unread.
        let (from, unread) = if matches!(lines.reading, Reading::Missing | Reading::Inconclusive) {
            audit_reference(&opened, (tip, &context), &mut audit)?
        } else {
            (None, None)
        };
        if let Some(from) = from
            && opened.is_ancestor(tip, from)?
        {
            lines.carry_forward(&opened.member_lines(name, (&base, tip), from)?);
        }
        let overlaps = if lines.reading == Reading::Missing {
            read_overlaps(&opened, (tip, &base), members, &mut lines)?
        } else {
            Vec::new()
        };
        match (lines.reading, unread) {
            (Reading::Carried, _) => {}
            (Reading::Inconclusive, _) => audit.inconclusive.push(name.clone()),
            (Reading::CarriedForward, _) if !overlaps.is_empty() => {
                audit.unresolved.push((name.clone(), overlaps.join(", ")));
            }
            (Reading::CarriedForward, _) => audit.carried.push(name.clone()),
            (Reading::Missing, Some(write)) => audit.unread.push((name.clone(), write)),
            (Reading::Missing, None) => audit.missing.push(name.clone()),
        }
        audit.members.push(lines);
    }
    if let Some((previous, _)) = context.drift_from {
        let drifted = subject.changed_files_since(repo, previous)?;
        let mut explained = BTreeSet::new();
        for (_, tip) in members.iter().chain(context.trunk_parents) {
            explained.extend(crate::jj::changed_files_between(
                repo,
                previous.as_str(),
                tip.as_str(),
            )?);
        }
        // The series' first record measures its drift from its trunk itself,
        // and a commit changes no file against itself.
        if context.drift_trunk != previous {
            explained.extend(crate::jj::changed_files_between(
                repo,
                previous.as_str(),
                context.drift_trunk.as_str(),
            )?);
        }
        audit.unexplained = drifted
            .into_iter()
            .filter(|file| !explained.contains(file))
            .collect();
    }
    Ok(audit)
}

/// What [`audit_cut`] carries the lines of `tip`, a member that lacks a
/// line, forward from, and the write it is unread against: `context.previous`,
/// or with `context.forward_members` the member's own reference
/// ([`member_reference`]), whose listing, stand-in and same-name
/// supersession evidence join `audit`. Supersession's zero outcome carries
/// nothing forward and leaves the member missing, never unread.
fn audit_reference<'a>(
    opened: &Repo,
    (tip, context): (&CommitId, &AuditContext<'a>),
    audit: &mut CutAudit,
) -> Result<(Option<&'a CommitId>, Option<CommitId>), jj::JjError> {
    let Some(baseline) = context.forward_members else {
        return Ok((context.previous, None));
    };
    let reference = member_reference(opened, baseline, tip)?;
    if let Some(write) = reference.listing() {
        audit
            .references
            .push((tip.clone(), ListingReference::of(write)));
    }
    Ok(match reference {
        MemberReference::Held(write) => (Some(&write.commit), None),
        MemberReference::StandIn(stand_in) => {
            audit.stand_ins.push(stand_in_line(tip, stand_in));
            (Some(&stand_in.held.commit), None)
        }
        MemberReference::Absent(write) => (None, Some(write.commit.clone())),
        MemberReference::Superseded(resolved) => {
            let effective = resolved.effective;
            audit.supersessions.record(tip, resolved);
            match effective {
                EffectiveReference::Held(write) => (Some(&write.commit), None),
                EffectiveReference::StandIn(stand_in) => {
                    audit.stand_ins.push(stand_in_line(tip, stand_in));
                    (Some(&stand_in.held.commit), None)
                }
                EffectiveReference::Absent(write) => (None, Some(write.commit.clone())),
                EffectiveReference::Zero => (None, None),
            }
        }
        MemberReference::AbsentNewest(_) | MemberReference::Unlisted => (None, None),
    })
}

/// Where the own change of the member at `tip` starts in a subject with
/// `parents`: its base by spec R6 ([`Repo::unpinned_member_base`]), moved up in two
/// cases. A member new to the subject that was built on the release it
/// follows shares that history with it: what it brings starts where it
/// meets that release, so that release's lines, which it judged, are not
/// charged to it. A member built on a release, that one or an older one, a
/// landing among them, brings everything over that release
/// ([`built_on_release`]). A member stacked on another member keeps its own
/// base, so it answers for every line below it; where the other member's
/// change overlaps it, it reads unresolved ([`read_overlaps`]).
fn unpinned_member_base(
    opened: &Repo,
    tip: &CommitId,
    (parents, context): (&[CommitId], &AuditContext<'_>),
) -> anyhow::Result<CommitId> {
    let mut base = opened.unpinned_member_base(tip, context.upstream_trunk, parents)?;
    let Some(previous) = context.previous else {
        return Ok(base);
    };
    if opened.is_ancestor(tip, previous)? {
        return Ok(base);
    }
    // On criss-cross history `fork_point_of` gives `previous` itself, which
    // the tip does not reach: no base.
    let met = opened.fork_point_of(std::slice::from_ref(tip), previous)?;
    if met != base && opened.is_ancestor(&met, tip)? && opened.is_ancestor(&base, &met)? {
        base = met;
    }
    // Where the member already reads from that release or past it (where it
    // meets `previous`), it keeps that base.
    if let Some(release) = built_on_release(opened, tip, (previous, context))?
        && !opened.is_ancestor(&release, &base)?
    {
        base = release;
    }
    Ok(base)
}

/// How many commits of a member's first-parent line are read for the
/// release it was built on ([`built_on_release`], the audit's). A walk that
/// runs out gives the ordinary base.
const MOST_LINE_STEPS: usize = 10_000;

/// The release the member at `tip` was built on: the newest commit of its
/// first-parent line, below its tip, that is `previous`, a release knives
/// knows ([`AuditContext::releases`]) or a commit `previous` holds, met
/// before any commit the upstream trunk holds. Every commit above it on that
/// line is the member's own, a merge or not: a landing's merges of reviewed
/// branches, a fix between them, or a feature's own commits under a later
/// merge. `None` for a member built on the trunk, or on no such commit.
fn built_on_release(
    opened: &Repo,
    tip: &CommitId,
    (previous, context): (&CommitId, &AuditContext<'_>),
) -> anyhow::Result<Option<CommitId>> {
    let mut at = tip.clone();
    for _ in 0..MOST_LINE_STEPS {
        let Some(first) = opened.parent_commits(at.as_str())?.into_iter().next() else {
            return Ok(None);
        };
        if opened.is_ancestor(&first, context.upstream_trunk)? {
            return Ok(None);
        }
        if first == *previous
            || context.releases.contains(&first)
            || opened.is_ancestor(&first, previous)?
        {
            return Ok(Some(first));
        }
        at = first;
    }
    Ok(None)
}

/// Marks each lost line of `lines`, the reading of the member at `tip` whose
/// change starts at `base`, that another member of the subject changed too:
/// that member's tip lacks it while the commit the two share holds it (for a
/// member stacked on this one, the shared commit is `tip` itself). Only the
/// history says two changes overlap. Such a line is not carried: the member
/// reads unresolved, for its review, and the other member answers for its
/// own change on its own reading. The members whose changes overlap, where
/// every lost line is so; otherwise none, and `lines` is as it was. A member
/// left with a path no reading answers (a conflict, or a file it adds that
/// the release changed, [`LostKind::AddedFileChanged`]) is not unresolved:
/// its lost lines stay missing, named. Only the paths of lines still lost
/// are read, and another member not at all where it holds what the shared
/// commit holds there. Within the call, the member's reading against a
/// shared commit is made once for that commit, since it is the same for each
/// other member that branches from it; its reading against another member's
/// tip is made each time, as it never repeats.
fn read_overlaps(
    opened: &Repo,
    (tip, base): (&CommitId, &CommitId),
    members: &[(String, CommitId)],
    lines: &mut MemberLines,
) -> anyhow::Result<Vec<String>> {
    let label = lines.label.clone();
    let marked: Vec<bool> = lines.lost.iter().map(|lost| lost.carried_forward).collect();
    // A path absent from the release is not a line another member changed.
    // Following it would turn an unresolved file identity into a false
    // overlap.
    let paths: Vec<String> = lines
        .lost
        .iter()
        .filter(|lost| !lost.carried_forward && lost.kind != LostKind::File)
        .map(|lost| lost.path.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut unshared_at: HashMap<CommitId, Vec<Lost>> = HashMap::new();
    let mut by = Vec::new();
    for (other, other_tip) in members {
        if other_tip == tip {
            continue;
        }
        let stacked = opened.is_ancestor(tip, other_tip)?;
        let shared = if stacked {
            tip.clone()
        } else {
            opened.fork_point_of(std::slice::from_ref(tip), other_tip)?
        };
        if !opened.differs_at(&shared, other_tip, &paths)? {
            continue;
        }
        let mut changed = opened.member_lines_at(&label, (base, tip), (other_tip, &paths))?;
        changed.lost.retain(|lost| lost.kind != LostKind::File);
        if !stacked {
            #[cfg(test)]
            if KEEP_NO_UNSHARED.get() {
                unshared_at.clear();
            }
            let unshared = match unshared_at.entry(shared) {
                std::collections::hash_map::Entry::Occupied(kept) => kept.into_mut(),
                std::collections::hash_map::Entry::Vacant(slot) => {
                    let lost = opened
                        .member_lines_at(&label, (base, tip), (slot.key(), &paths))?
                        .lost;
                    #[cfg(test)]
                    UNSHARED_MADE.set(UNSHARED_MADE.get() + 1);
                    slot.insert(lost)
                }
            };
            crate::own_lines::remove_lost_in(&mut changed.lost, unshared);
        }
        let carried = lines
            .lost
            .iter()
            .filter(|lost| lost.carried_forward)
            .count();
        lines.carry_forward(&changed);
        if lines
            .lost
            .iter()
            .filter(|lost| lost.carried_forward)
            .count()
            > carried
        {
            by.push(other.clone());
        }
        if lines.reading == Reading::CarriedForward {
            return Ok(by);
        }
        if lines.reading != Reading::Missing {
            break;
        }
    }
    for (lost, was) in lines.lost.iter_mut().zip(marked) {
        lost.carried_forward = was;
    }
    let unchanged = MemberLines::new(label, lines.commit.clone(), lines.fork_point.clone());
    lines.carry_forward(&unchanged);
    Ok(Vec::new())
}

#[cfg(test)]
thread_local! {
    /// Whether [`read_overlaps`] on this thread keeps no reading against a
    /// shared commit, so each is made again: what a test compares an audit
    /// that keeps them against.
    static KEEP_NO_UNSHARED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How many readings against a shared commit [`read_overlaps`] made on
    /// this thread ([`unshared_made`]). Tests run on threads of their own,
    /// so each test reads its own.
    static UNSHARED_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many readings against a shared commit [`read_overlaps`] made on this
/// thread since the last call, which takes them.
#[cfg(test)]
fn unshared_made() -> usize {
    UNSHARED_MADE.take()
}

#[cfg(test)]
mod read_overlaps_tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a fixture's lines in a test is the edit; a panic is the failure"
    )]
    use super::*;
    use crate::config::test_support::run_jj;

    /// The trunk's `f.txt`, twenty numbered lines, as `edit` leaves them:
    /// lines four apart merge cleanly when two members each change one.
    fn f_txt(edit: impl FnOnce(&mut Vec<String>)) -> String {
        let mut lines: Vec<String> = (1..=20).map(|line| line.to_string()).collect();
        edit(&mut lines);
        lines.join("\n") + "\n"
    }

    /// The commit `revision` names in the repository at `repository`.
    fn at(repository: &Path, revision: &str) -> CommitId {
        Repo::open(repository)
            .expect("open test repository")
            .resolve_commit(revision)
            .expect("resolve a fixture commit")
    }

    /// A commit on `base` whose `f.txt` holds `content`, with the bookmark
    /// `name` on it. Its commit.
    fn commit_on(repository: &Path, base: &str, name: &str, content: &str) -> CommitId {
        run_jj(repository, &["new", "-r", base, "-m", name]);
        std::fs::write(repository.join("f.txt"), content).expect("write f.txt");
        run_jj(repository, &["bookmark", "create", name, "-r", "@"]);
        at(repository, name)
    }

    #[test]
    fn a_reading_against_the_fork_point_members_share_is_made_once_and_the_audit_reads_the_same() {
        // Given: on a trunk whose `f.txt` holds twenty numbered lines,
        // `feat/a` to `feat/d` each rewrite a line of their own, `feat/m`
        // adds a line, `feat/s`, stacked on `feat/m`, rewrites that line,
        // and a release merges the six, holding `feat/s`'s line. All but
        // `feat/s` branch from the trunk.
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test repository");
        let repository = directory.path().join("repo");
        run_jj(
            directory.path(),
            &["git", "init", &repository.display().to_string()],
        );
        let trunk = commit_on(&repository, "root()", "trunk", &f_txt(|_| {}));
        let mut members = Vec::new();
        for (name, line) in [("feat/a", 1), ("feat/b", 5), ("feat/c", 9), ("feat/d", 13)] {
            let content = f_txt(|lines| lines[line] = name.to_owned());
            let tip = commit_on(&repository, "trunk", name, &content);
            members.push((name.to_owned(), tip));
        }
        for (name, base, added) in [("feat/m", "trunk", "m"), ("feat/s", "feat/m", "s")] {
            let content = f_txt(|lines| lines.push(added.to_owned()));
            let tip = commit_on(&repository, base, name, &content);
            members.push((name.to_owned(), tip));
        }
        let mut merge = vec!["new"];
        for (name, _) in &members {
            merge.extend(["-r", name.as_str()]);
        }
        merge.extend(["-m", "release"]);
        run_jj(&repository, &merge);
        run_jj(&repository, &["bookmark", "create", "release", "-r", "@"]);
        let release = at(&repository, "release");
        let pins = crate::release_pins::Pins::default();
        let context = AuditContext {
            previous: None,
            forward_members: None,
            pins: &pins,
            upstream_trunk: &trunk,
            trunk_parents: &[],
            trunk_parent_base: None,
            drift_trunk: &trunk,
            drift_from: None,
            releases: &[],
            concealed: None,
        };
        let audit = || {
            audit_cut(
                &repository,
                &members,
                CutSubject::Committed(&release),
                context,
            )
            .expect("audit the release")
        };

        // When: the release is audited keeping no reading against a shared
        // commit, then keeping them.
        unshared_made();
        KEEP_NO_UNSHARED.set(true);
        let without = audit();
        let made_without = unshared_made();
        KEEP_NO_UNSHARED.set(false);
        let with = audit();
        let made_with = unshared_made();

        // Then: `feat/m` reads unresolved by `feat/s`, read after the four
        // others, and the two audits are the same.
        assert_eq!(
            with.unresolved,
            [("feat/m".to_owned(), "feat/s".to_owned())],
            "{with:?}"
        );
        assert_eq!(format!("{with:?}"), format!("{without:?}"));
        // And: each count is of the readings of `feat/m` against the trunk,
        // the fork point it shares with each of the four; its readings
        // against the other members' tips are not counted. Keeping none,
        // that reading is made once for each of the four: 4. Keeping them,
        // it is made once: 1.
        assert_eq!((made_without, made_with), (4, 1));
    }
}

/// How far each line that names what a member lacks is indented under the
/// member's row ([`lost_lines`]).
pub const LOST_LINE_INDENT: &str = "      ";

/// Why a member's content check is inconclusive, as each row that names one
/// says: a path of its change the reading cannot read, named on the line
/// below the row.
pub const INCONCLUSIVE_WHY: &str = "an unresolved conflict, or a file it adds that the release \
                                    changed; read the path named below, then re-check";

/// The lines that name what one member's reading against a release lacks,
/// each after `indent`.
///
/// `entries` are the reading's lost entries, and `word_step_skipped` the
/// ranges that the word step did not follow there.
///
/// There is one line for each lost entry that the release before did not
/// lack too, in the reading's order. A line that the member added and the
/// release does not hold, a line the member removed that the release holds
/// again, a path read whole, an executable bit, a path the reading cannot
/// read for its unresolved conflict, and a file the member adds that the
/// release changed are each named with their path; the lines of a range that
/// the word step did not follow are named once, by the range.
///
/// This is the one renderer of a member's lacking lines, which `members
/// --verify`, the audit of a cut and the composition gate print under the
/// row that names the member (`--carries` and `--census` name no line);
/// [`held_by_words_lines`] names the lines it holds only by their words.
/// Each text is read from the repository, so it is escaped.
pub fn lost_lines(
    (entries, word_step_skipped): (&[Lost], &[SkippedRange]),
    indent: &str,
) -> Vec<String> {
    use crate::ledger::inline_human_text;
    let mut named_ranges = Vec::new();
    let mut out = Vec::new();
    for lost in entries.iter().filter(|lost| !lost.carried_forward) {
        let path = inline_human_text(&lost.path);
        let text = lost
            .text
            .as_deref()
            .map_or_else(String::new, inline_human_text);
        let at = lost
            .line
            .map_or_else(String::new, |line| format!(":{line}"));
        let named = match lost.kind {
            LostKind::Added => format!("{path}{at}: added line lost ‹{text}›"),
            LostKind::Removed => format!("{path}{at}: removed line put back ‹{text}›"),
            LostKind::File => format!("{path}: file differs from the member's ({text})"),
            LostKind::Mode => format!("{path}: mode differs from the member's ({text})"),
            LostKind::Conflict => format!("{path}: unresolved conflict {text}"),
            LostKind::AddedFileChanged => format!(
                "{path}: the member adds this file, and the release changed it; read the \
                 change (a line the member's history removed may be back)"
            ),
            LostKind::WordLimit => {
                let skipped = word_step_skipped.iter().enumerate().find(|(_, range)| {
                    range.path == lost.path
                        && lost.line.is_some_and(|line| {
                            (range.first_line..=range.last_line).contains(&line)
                        })
                });
                if skipped.is_some_and(|(index, _)| named_ranges.contains(&index)) {
                    continue;
                }
                named_ranges.extend(skipped.map(|(index, _)| index));
                let span = skipped.map_or(at, |(_, range)| {
                    format!(":{}-{}", range.first_line, range.last_line)
                });
                format!(
                    "{path}{span}: the word step did not run (more than {} words); its lines \
                     count as lost",
                    crate::own_lines::WORD_LIMIT
                )
            }
        };
        out.push(format!("{indent}{named}"));
    }
    out
}

/// The lines that name each line of `lines`, one member's reading against a
/// release, that the release holds only by its words, each after `lead`.
///
/// Each names the member's line, and each line of the release's replaced
/// range that holds its words, so that a person sees the words another
/// change put around the member's own. Such a line does not make the member
/// read missing ([`lost_lines`]). Each text is read from the repository, so
/// it is escaped.
pub fn held_by_words_lines(lines: &MemberLines, lead: &str) -> Vec<String> {
    use crate::ledger::inline_human_text;
    use std::fmt::Write as _;
    lines
        .held_by_words
        .iter()
        .map(|held| {
            let mut named = format!(
                "{lead}{}:{} held only by its words ‹{}›",
                inline_human_text(&held.path),
                held.line,
                inline_human_text(&held.text)
            );
            for line in &held.release_lines {
                let _ = write!(
                    named,
                    "; release line {} ‹{}›",
                    line.line,
                    inline_human_text(&line.text)
                );
            }
            named
        })
        .collect()
}

/// [`held_by_words_lines`] after the member's label, as a report that names
/// several members prints them, after its rows.
pub fn labelled_words_lines(lines: &MemberLines) -> Vec<String> {
    let lead = format!("  {}: ", crate::ledger::inline_human_text(&lines.label));
    held_by_words_lines(lines, &lead)
}

/// Create and name a fresh cut for direct callers that do not need an audit.
///
/// A fresh merge replaces nothing, so it has no earlier write to hide, and no
/// event records it, so it is published nowhere: its stage lands at once.
pub fn cut(repo: &Path, request: &Cut, scheme: &ReleaseScheme) -> anyhow::Result<CommitId> {
    let candidate = candidate_cut(repo, request, None)?;
    let mut stage = jj::Stage::new(repo);
    let staged = stage_cut(candidate, &mut stage, (&request.name, scheme), (&[], None))?;
    let landing = stage
        .finish()
        .ok_or_else(|| anyhow::anyhow!("cut {} staged no operation", request.name))?;
    if let Err(moved) = landing.land(&cut_operation(&request.name))? {
        let changes: Vec<String> = moved.iter().map(jj::Moved::line).collect();
        anyhow::bail!(
            "cut {} was not made: the repository changed while it was written: {}",
            request.name,
            changes.join("; ")
        );
    }
    Ok(staged.facts.commit)
}

/// A member the composition gate's baseline records, as the gate names it.
#[derive(Debug, PartialEq, Eq)]
pub struct RecordedMember {
    /// The recorded commit. An unverified one is carried into the new cut
    /// event's evidence, so the next gate rechecks it.
    pub commit: CommitId,
    /// Rendered for a human: the branch still holding the commit when one does.
    pub name: String,
}

/// A recorded member that the subject lacks a line of, read against the
/// newest recorded write that lists it, which this repository does not
/// hold and which is not the newest write ([`member_reference`]).
///
/// No stand-in proves that write's composition.
#[derive(Debug, PartialEq, Eq)]
pub struct UnreadMember {
    pub member: RecordedMember,
    /// The release of the write that lists the member, a ledger entry's
    /// subject.
    pub release: String,
    /// That write: the newest recorded write that lists the member.
    pub write: RecordedWrite,
}

/// A recorded member whose drop nothing in this repository proves.
///
/// The subject lacks a line of it, no member of the release being checked
/// is it, stands for it or holds it, and whether the write that left it out
/// is an edit that composes afresh needs a commit this repository does not
/// hold ([`CompositionBaseline::left_out`], [`LeftOut::Unknown`]): a member
/// parent of the first write after the newest that lists the member that no
/// member parent this repository holds shows kept it. Nothing here can tell
/// whether that commit's history holds the member, so nothing here can tell
/// whether that write left it out.
#[derive(Debug, PartialEq, Eq)]
pub struct UnprovenDrop {
    pub member: RecordedMember,
    /// The release of that write, a ledger entry's subject.
    pub release: String,
    /// That write: the one whose member parent is to be fetched.
    pub write: RecordedWrite,
    /// That member parent, which this repository does not hold, a ledger
    /// entry's evidence: what to fetch.
    pub parent: CommitId,
}

/// A member whose lines the subject lacks and whose commit it merges.
///
/// It merges the member as a parent, or through a carrier or another member
/// ([`CompositionCheck::lost`]). Its lines are lost, not the member: a cut
/// records each line with the release that lost it where `--allow-loss`
/// gives the reason, keeps the member, and names no drop. A fixed release
/// branch's cut keeps it in its evidence; a dated or series cut, whose
/// member parents never are such a member, keeps it as a loss reference
/// ([`crate::ledger::Entry::loss_references`]). A line of a fix by hand that
/// the subject lacks and that the member's own commits change is charged to
/// the member the same way ([`LostLine::fix`], [`jj::ReferenceHold::Lost`]).
#[derive(Debug, PartialEq, Eq)]
pub struct LostMember {
    /// The member, as a refusal and the cut event name it.
    pub member: RecordedMember,
    /// The actual newest listing write used for carry-forward, not the loss
    /// point; `None` where no write lists the member, or where only lines
    /// of a fix by hand are charged to it.
    pub reference: Option<ListingReference>,
    /// This member's line comparison used qualified same-name supersession.
    /// Only an accepted line loss with this provenance adds a loss reference.
    pub supersession: bool,
    /// Each line, or path, of the member that the subject lacks and that
    /// the write it was read against held ([`Lost::carried_forward`]), in
    /// the reading's order, and each line of a fix by hand charged to it.
    pub lines: Vec<LostLine>,
    /// Each replaced range of the member's change that the word step did
    /// not follow, which [`lost_lines`] names once for its lines.
    pub word_step_skipped: Vec<SkippedRange>,
}

/// The newest recorded write that lists a member, with its release: what
/// the member's lines are read against
/// ([`CompositionBaseline::listing_write`], [`read_against_text`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingReference {
    /// The write's release, a ledger entry's subject.
    pub release: String,
    /// The write.
    pub write: RecordedWrite,
}

impl ListingReference {
    /// The listing reference that `write`, a write of the series, is.
    pub fn of(write: &RecordedCut) -> Self {
        Self {
            release: write.name.clone(),
            write: write.as_write(),
        }
    }
}

/// Report data only, never a ledger event: qualified W/R/P identities,
/// deduplicated by release and full W, and each member's effective reference.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SupersessionEvidence {
    pub superseded: Vec<crate::release_model::PublishedSupersession>,
    pub references: Vec<SupersessionReading>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SupersessionReading {
    pub member: CommitId,
    pub listing: CommitId,
    pub reference: SupersessionReference,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum SupersessionReference {
    Held { release: String, commit: CommitId },
    Unread { release: String, commit: CommitId },
    Zero,
}

impl SupersessionEvidence {
    pub const fn is_empty(&self) -> bool {
        self.superseded.is_empty()
    }

    pub fn extend_writes(
        &mut self,
        writes: impl IntoIterator<Item = crate::release_model::PublishedSupersession>,
    ) {
        for write in writes {
            if !self
                .superseded
                .iter()
                .any(|seen| seen.release == write.release && seen.write == write.write)
            {
                self.superseded.push(write);
            }
        }
    }

    pub fn extend(&mut self, other: Self) {
        self.extend_writes(other.superseded);
        for reading in other.references {
            if !self.references.contains(&reading) {
                self.references.push(reading);
            }
        }
    }

    pub fn record(&mut self, member: &CommitId, resolved: SupersededReference<'_>) {
        let reference = match resolved.effective {
            EffectiveReference::Held(write) => SupersessionReference::Held {
                release: write.name.clone(),
                commit: write.commit.clone(),
            },
            EffectiveReference::StandIn(stand_in) => SupersessionReference::Held {
                release: stand_in.held.name.clone(),
                commit: stand_in.held.commit.clone(),
            },
            EffectiveReference::Absent(write) => SupersessionReference::Unread {
                release: write.name.clone(),
                commit: write.commit.clone(),
            },
            EffectiveReference::Zero => SupersessionReference::Zero,
        };
        self.extend_writes(resolved.skipped);
        let reading = SupersessionReading {
            member: member.clone(),
            listing: resolved.listing.commit.clone(),
            reference,
        };
        if !self.references.contains(&reading) {
            self.references.push(reading);
        }
    }

    pub fn used_for(&self, member: &CommitId) -> bool {
        self.references
            .iter()
            .any(|reading| reading.member == *member)
    }

    /// The one formatter used by cut, audit, edit, adopt and correction.
    pub fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .superseded
            .iter()
            .map(|write| {
                format!(
                    "  {}: recorded write {} superseded by published {} on the same release",
                    inline_human_text(&write.release),
                    inline_human_text(write.write.short()),
                    inline_human_text(write.published.short()),
                )
            })
            .collect();
        for reading in &self.references {
            let member = inline_human_text(reading.member.short());
            lines.push(match &reading.reference {
                SupersessionReference::Held { release, commit } => format!(
                    "  {member}: effective reference {} of {}",
                    inline_human_text(commit.short()),
                    inline_human_text(release),
                ),
                SupersessionReference::Unread { release, commit } => format!(
                    "  {member}: unread older reference {} of {}",
                    inline_human_text(commit.short()),
                    inline_human_text(release),
                ),
                SupersessionReference::Zero => {
                    format!("  {member}: zero carried-forward lines: no older listing reference")
                }
            });
        }
        lines
    }
}

/// Preserve a writer's references and append only accepted lost members
/// whose own comparison used qualified supersession.
pub fn append_supersession_losses<'a>(
    references: &mut Vec<CommitId>,
    lost: impl IntoIterator<Item = &'a LostMember>,
) {
    for lost in lost {
        if lost.supersession && !references.contains(&lost.member.commit) {
            references.push(lost.member.commit.clone());
        }
    }
}

/// One line of a [`LostMember`], with the release that lost it.
#[derive(Debug, PartialEq, Eq)]
pub struct LostLine {
    pub lost: Lost,
    /// The oldest published release in the subject's history, after the
    /// newest recorded write that lists the member, whose tree lacks the
    /// line; the subject itself where no such release lacks it. `None` for
    /// a subject that is no commit yet, a candidate, which is then that
    /// release, and for a line of a fix by hand, which the subject lost.
    pub release: Option<CommitId>,
    /// The fix by hand whose line this is, where it is no line of the
    /// member's own: the subject lacks that line of the fix, and the
    /// member's own commits change it ([`jj::ReferenceHold::Lost`]).
    pub fix: Option<LostFix>,
}

/// The fix by hand that a [`LostLine`] is a line of: the release its adopt
/// recorded and the adopt's commit, as [`LackedFix`] names a fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LostFix {
    /// The release the adopt recorded.
    pub name: String,
    /// The adopt's commit.
    pub commit: CommitId,
}

/// How a candidate cut relates to the recorded composition it is held
/// against.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CompositionCheck {
    /// Recorded members whose own lines the candidate does not carry. A cut,
    /// of a fixed release branch, a dated release or a series, moves each
    /// one that it merges to [`Self::lost`], except a drop
    /// ([`Self::removed`]).
    pub dropped: Vec<RecordedMember>,
    /// The members of [`Self::dropped`] that are drops for the release being
    /// checked: a recorded member of the previous cut or of the newest
    /// recorded write that no member of that release is, stands for as a
    /// rewrite, or holds in its history, and that an edit that composes the
    /// release afresh left out ([`ledger_drop`]). Each is a drop for every
    /// subject, which `--allow-drop` states, though a carrier's history holds
    /// it, and none is read against a write that lists it.
    pub removed: Vec<CommitId>,
    /// Recorded members whose lines the subject lacks and that it merges
    /// ([`LostMember`]), each with its lost lines and the release that lost
    /// each: no drop, so no `--allow-drop` names one. They refuse the
    /// subject unless `--allow-loss` gives the reason, and the cut event
    /// then records each line as lost and keeps the member. Every cut, and
    /// every record of a commit that `cut --at` records, sorts them out of
    /// [`Self::dropped`] on every scheme. A member of the release being
    /// checked whose own commits change a line of a fix by hand that the
    /// subject lacks is here too, with that line ([`fix_findings`]). Each
    /// member is here once ([`Self::add_lost`]).
    pub lost: Vec<LostMember>,
    /// Recorded members whose own path holds an unresolved conflict, in the
    /// candidate or at the member's tip, and which lack nothing else:
    /// unanswerable either way, exactly as the audit reports it.
    pub inconclusive: Vec<RecordedMember>,
    /// Recorded members carried by a parent of the subject with exactly
    /// their tree: the member rendered for a human, and the twin.
    pub twins: Vec<(String, CommitId)>,
    /// Whether this repository does not hold the newest recorded write
    /// ([`CompositionBaseline::newest_write`]). Nothing here can tell what
    /// that write carries, so the subject is refused as one that lacks it,
    /// as a recorded member this repository cannot resolve is.
    pub absent_write: bool,
    /// The recorded members that the subject lacks a line of and that are
    /// read against a recorded write this repository does not hold, the
    /// newest that lists each, where that write is not the newest write
    /// ([`member_reference`]): nothing here can tell whether that write
    /// already lacked the line, and no older write stands in for it, so the
    /// subject is refused, naming each such write and its fetch. No
    /// `--allow-drop` names one: none is a drop.
    pub unread: Vec<UnreadMember>,
    /// Evidence lines for members read through a proven stand-in.
    pub stand_ins: Vec<String>,
    /// One line for each recorded member whose lines the subject lacks by
    /// their reading but whose own change, from the base the gate reads it
    /// from, replays onto the subject with no change
    /// ([`CutSubject::git_replay_outcome`]), for the cut to print: the
    /// subject holds its change, so it is carried.
    pub replayed: Vec<String>,
    /// One line for each recorded member whose lost lines a member of the
    /// release being checked replaced by a commit of its own, naming both
    /// and the recorded write that commit sits on
    /// ([`read_carried_rewrites`]), for the cut to print: those lines are
    /// carried.
    pub rewritten: Vec<String>,
    /// Typed evidence for every qualified reference or structural fallback.
    pub supersessions: SupersessionEvidence,
    /// The recorded members that the subject lacks a line of, that no member
    /// of the release being checked is, stands for or holds, and whose drop
    /// nothing here proves, as whether a write left each out needs a member
    /// parent of that write that this repository does not hold
    /// ([`UnprovenDrop`]): the subject is refused, naming that write and the
    /// fetch of that commit, and no `--allow-drop` names one.
    pub unproven: Vec<UnprovenDrop>,
    /// The fixes by hand that the series holds and the subject lacks at one
    /// of their files or more ([`CompositionDelta::fixes`]), each with the
    /// files it lacks. A file that the subject leaves conflicted is here too,
    /// unless the newest recorded write is conflicted there as well
    /// ([`Self::inconclusive_fixes`]).
    pub dropped_fixes: Vec<LackedFix>,
    /// The fixes by hand that the series holds at a file that the subject
    /// and the newest recorded write both leave conflicted, each with those files: unanswerable until the
    /// conflict is resolved, as for a member whose path is conflicted
    /// ([`Self::inconclusive`]). A knives cut then goes ahead with the
    /// conflict for the person to resolve in place and `adopt`; the write
    /// it makes is no reference of those files, so the fix stays held.
    pub inconclusive_fixes: Vec<LackedFix>,
    /// The fixes by hand that the series holds at a file whose carriage
    /// nothing here reads, off the two fast paths, each with those files and
    /// why ([`jj::Undecided`], [`fix_lacks`]): no order of the changes there
    /// is clean, none shows the fix undone and, for a cut, the unique-result
    /// proof does not carry it; their clean orders give different files; or
    /// more members than knives orders change it. The subject may hold the fix,
    /// so none is a drop: it refuses the subject whatever `--allow-drop`
    /// names or `--allow-loss` gives, and nothing states or records it. Only
    /// a decision record of the release, bound to the file's exact bytes at
    /// the commit a cut records, takes a file out of it
    /// ([`apply_decision_records`]).
    pub undecided_fixes: Vec<UndecidedFix>,
    /// The cut whose undecided files a decision record may decide, where the
    /// cut records a commit ([`apply_decision_records`]): what a refusal
    /// over an undecided file fills `knives release decide` in with. `None`
    /// for a candidate, which is no commit yet, and for every check that is
    /// not a cut's.
    pub decidable: Option<DecidableCut>,
    /// One line for each file of a fix by hand that a decision record
    /// decided ([`apply_decision_records`]), for the cut to print.
    pub decided: Vec<String>,
    /// Each `adopt` of a release of the series whose commit this repository
    /// does not hold ([`CompositionDelta::absent`]): nothing here can tell
    /// what its fix by hand changed, so it holds nothing and refuses
    /// nothing, and the gate names it.
    pub absent_adopts: Vec<AbsentAdopt>,
    /// The lines of each recorded member that the check read against the
    /// subject, carried or not ([`jj::Repo::member_lines`]): what a refusal
    /// names under each member the subject lacks, and the lines it holds
    /// only by their words.
    pub members: Vec<MemberLines>,
    /// The recorded members, none of them a parent of the subject nor
    /// superseded, that the subject carries: by ancestry, through a rewrite
    /// that stands for one, by a twin, or by their own lines. A record of a
    /// published commit keeps each one in its event, so the next gate holds
    /// the commit's successor to it too.
    pub held: Vec<CommitId>,
    /// Listing references actually used for member-line carry-forward.
    pub references: Vec<(CommitId, ListingReference)>,
}

impl CompositionCheck {
    /// Whether the check finds what refuses the subject: a recorded member
    /// it lacks, a fix by hand it lacks at a file, or a newest write that
    /// this repository does not hold, unless `--allow-drop` names each
    /// drop; a line of a member it merges, unless `--allow-loss` gives the
    /// reason ([`Self::lost`]); or a member read against a write that this
    /// repository does not hold, a member whose drop nothing here proves,
    /// or a fix by hand whose carriage nothing here reads at a file
    /// ([`Self::undecided_fixes`]), which nothing waives.
    pub const fn refuses(&self) -> bool {
        !self.dropped.is_empty()
            || !self.lost.is_empty()
            || self.absent_write
            || !self.dropped_fixes.is_empty()
            || !self.unread.is_empty()
            || !self.unproven.is_empty()
            || !self.undecided_fixes.is_empty()
    }

    /// Whether the check could not answer for a member or a fix by hand,
    /// as the subject leaves a conflict: no refusal, but no clean result.
    pub const fn is_inconclusive(&self) -> bool {
        !self.inconclusive.is_empty() || !self.inconclusive_fixes.is_empty()
    }

    /// The lines that name what the recorded member at `commit` lacks, to
    /// print under its row ([`lost_lines`]); none for a member the check
    /// did not read.
    pub fn lost_lines_of(&self, commit: &CommitId) -> Vec<String> {
        self.members
            .iter()
            .find(|lines| lines.commit == *commit)
            .map_or_else(Vec::new, |lines| {
                lost_lines((&lines.lost, &lines.word_step_skipped), LOST_LINE_INDENT)
            })
    }

    /// Each line of every recorded member that the subject holds only by
    /// its words, to print after the rows ([`labelled_words_lines`]).
    pub fn words_lines(&self) -> Vec<String> {
        self.members.iter().flat_map(labelled_words_lines).collect()
    }

    /// Add `lost` to [`Self::lost`]; where a member there is the same
    /// commit, add its lines to that member's instead, so that a member
    /// whose own lines and a fix's lines the subject lacks is named once.
    pub fn add_lost(&mut self, lost: LostMember) {
        match self
            .lost
            .iter_mut()
            .find(|known| known.member.commit == lost.member.commit)
        {
            Some(known) => {
                if known.reference.is_none() {
                    known.reference = lost.reference;
                }
                known.supersession |= lost.supersession;
                known.lines.extend(lost.lines);
                known.word_step_skipped.extend(lost.word_step_skipped);
            }
            None => self.lost.push(lost),
        }
    }
}

/// A fix by hand that the series holds and the cut subject lacks, or
/// leaves inconclusive, at the files it names
/// ([`CompositionCheck::dropped_fixes`],
/// [`CompositionCheck::inconclusive_fixes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LackedFix {
    /// The release the adopt recorded.
    pub name: String,
    /// The adopt's commit.
    pub commit: CommitId,
    /// The files of the fix that the subject does not carry
    /// ([`fix_lacks`]), each with the write it was held against.
    pub files: Vec<HeldFile>,
}

/// A fix by hand that the series holds and whose carriage the cut subject
/// leaves undecided at the files it names
/// ([`CompositionCheck::undecided_fixes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndecidedFix {
    /// The release the adopt recorded.
    pub name: String,
    /// The adopt's commit.
    pub commit: CommitId,
    /// The files of the fix whose carriage nothing here reads
    /// ([`fix_lacks`]).
    pub files: Vec<UndecidedFile>,
}

/// A file of a fix by hand whose carriage nothing here reads, and why
/// ([`UndecidedFix`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndecidedFile {
    /// The file, a repository path.
    pub path: String,
    /// Why, with the members that change the file, each by its name
    /// ([`release_member_name`]).
    pub why: jj::Undecided,
    /// What the commit a cut records holds at this file, and the decision
    /// records of the release that name the file there and decide nothing
    /// ([`apply_decision_records`]); `None` where the cut records no commit,
    /// as for a candidate, and for every check that is not a cut's.
    pub at_cut: Option<FileAtCut>,
}

/// An undecided file as the commit a cut records holds it, with the decision
/// records of the cut's release that name it at that commit, none of whose
/// SHA-256 is the file's there ([`UndecidedFile::at_cut`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAtCut {
    /// The SHA-256 of the file's bytes at the cut's commit; `None` where the
    /// commit holds no one regular file there (absent, a symlink, a
    /// directory, a conflict), which no decision record can bind.
    pub held: Option<String>,
    /// Each SHA-256 that the records naming the file at that commit give,
    /// once, in the ledger's order; empty where no record names it.
    pub recorded: Vec<String>,
}

/// A cut that records a commit, whose undecided files a decision record may
/// decide ([`apply_decision_records`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecidableCut {
    /// The release the cut records, the subject of its decision records.
    pub release: String,
    /// The commit the cut records, whole.
    pub commit: CommitId,
}

/// The SHA-256 of `bytes` in lowercase hex, as a decision record gives a
/// file's ([`crate::ledger::DecidedFile::sha256`]).
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let digest: [u8; 32] = sha2::Sha256::digest(bytes).into();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Decide by `ledger`'s decision records each file of `check`'s undecided
/// fixes by hand ([`CompositionCheck::undecided_fixes`]) that `cut` leaves
/// undecided, whatever the cause ([`jj::Undecided`]).
///
/// A file is decided, read as carried, only where an event of `ledger`
/// whose subject is `cut`'s release holds a decided file
/// ([`crate::ledger::DecidedFile`]) that names exactly `cut`'s full commit
/// and exactly that path, and the SHA-256 of the file's bytes at that commit
/// is the record's. It leaves `check`'s undecided fixes without that file,
/// and a line in [`CompositionCheck::decided`] that says so. Each file that
/// stays undecided keeps what the commit holds there and the SHA-256 of
/// each record that names it there ([`UndecidedFile::at_cut`]): a record
/// with another SHA-256 decides nothing, and nor does any record where the
/// commit holds no one regular file. Nothing else in `check` changes: a
/// lacked file of a fix, a member, a loss and every other file read as
/// before, and a record of another release, another commit or another path
/// decides nothing. `check` keeps `cut` ([`CompositionCheck::decidable`]),
/// which a refusal over a file still undecided fills `knives release
/// decide` in with. Only a cut that records a commit reads decision
/// records: never a candidate, an `adopt` or an edit.
pub fn apply_decision_records(
    repo: &Repo,
    ledger: &[Entry],
    cut: DecidableCut,
    check: &mut CompositionCheck,
) -> Result<(), jj::JjError> {
    let records: Vec<(&Entry, &crate::ledger::DecidedFile)> = ledger
        .iter()
        .filter(|entry| {
            entry.kind.is_event() && entry.subject.as_deref() == Some(cut.release.as_str())
        })
        .flat_map(|entry| entry.decided_files.iter().map(move |file| (entry, file)))
        .filter(|(_, file)| file.cut == cut.commit.as_str())
        .collect();
    for fix in &mut check.undecided_fixes {
        let mut undecided = Vec::new();
        for mut file in std::mem::take(&mut fix.files) {
            let held = repo
                .file_bytes(&cut.commit, &file.path)?
                .map(|bytes| sha256_hex(&bytes));
            let named: Vec<&(&Entry, &crate::ledger::DecidedFile)> = records
                .iter()
                .filter(|(_, record)| record.path == file.path)
                .collect();
            let matched = named
                .iter()
                .find(|(_, record)| held.as_deref() == Some(record.sha256.as_str()));
            if let Some((entry, record)) = matched {
                check
                    .decided
                    .push(decided_line((&cut, fix), (entry, record)));
                continue;
            }
            let mut recorded: Vec<String> = Vec::new();
            for (_, record) in &named {
                if !recorded.contains(&record.sha256) {
                    recorded.push(record.sha256.clone());
                }
            }
            file.at_cut = Some(FileAtCut { held, recorded });
            undecided.push(file);
        }
        fix.files = undecided;
    }
    check.undecided_fixes.retain(|fix| !fix.files.is_empty());
    check.decidable = Some(cut);
    Ok(())
}

/// The line of [`CompositionCheck::decided`] for `record`, the decided file
/// of `entry` that decided a file of `fix` at `cut`: `  <path>: decided at
/// <commit> by a decision record of <release> (<owner>, <ts>; evidence
/// <evidence>): sha256 <hex> is the file's there, so the cut reads the fix
/// by hand of <fix release>'s adopt <fix commit> as carried there`, where
/// `<commit>` is the cut's, short, `<release>` the cut's release,
/// `<evidence>` the record's evidence joined by `, `, and `<fix release>`
/// and `<fix commit>` the adopt's release and commit, short. Every value is
/// the ledger's or the repository's, so each is escaped
/// ([`inline_human_text`]).
fn decided_line(
    (cut, fix): (&DecidableCut, &UndecidedFix),
    (entry, record): (&Entry, &crate::ledger::DecidedFile),
) -> String {
    let evidence: Vec<String> = entry
        .evidence
        .iter()
        .map(|item| inline_human_text(item))
        .collect();
    format!(
        "  {}: decided at {} by a decision record of {} ({}, {}; evidence {}): sha256 {} is the \
         file's there, so the cut reads the fix by hand of {}'s adopt {} as carried there",
        inline_human_text(&record.path),
        cut.commit.short(),
        inline_human_text(&cut.release),
        inline_human_text(&entry.owner),
        inline_human_text(&entry.ts),
        evidence.join(", "),
        inline_human_text(&record.sha256),
        inline_human_text(&fix.name),
        inline_human_text(fix.commit.short()),
    )
}

/// An `adopt` of a release of the series whose commit this repository does
/// not hold ([`adopted_fixes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsentAdopt {
    /// The release the adopt recorded.
    pub name: String,
    /// The adopt's commit.
    pub commit: CommitId,
}

/// A file of a fix by hand that the series holds, and the recorded write
/// that it is held against ([`FixReferences::of`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldFile {
    /// The file, a repository path.
    pub path: String,
    /// What the file is held against: its reference, or why it has none.
    pub reference: FixReference,
    /// Whether the adopt's change against its baseline changes the file: a
    /// subject then carries the file where that change replays empty onto
    /// it there ([`fix_lacks`]).
    pub replayed: bool,
}

/// What a file of a fix by hand that the series holds is held against
/// ([`FixReferences::of`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixReference {
    /// The file's reference: the newest recorded write of the series that
    /// holds the file with no conflict, nothing there included. A write that
    /// leaves the file conflicted is no reference.
    Write(CommitId),
    /// No reference here: the write where the walk for the reference
    /// stopped, a recorded write of the release `name` that this repository
    /// does not hold. Each newer write leaves the file conflicted, and
    /// nothing here can read what this one holds there, so a fetch of it
    /// may bring the reference.
    Unread {
        /// The release that the write wrote.
        name: String,
        /// The write's commit.
        commit: CommitId,
    },
    /// No reference at all: every recorded write leaves the file conflicted.
    Conflicted,
}

/// A fix by hand that the series holds: what an `adopt` of one of its
/// releases recorded, at each file where its hold has not ended
/// ([`adopted_fixes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptedFix {
    /// The release the adopt recorded.
    name: String,
    /// The adopt's commit.
    commit: CommitId,
    /// The files of the fix that the series holds, each on its own and with
    /// its reference: those that the adopt's change against its baseline
    /// changes and whose reference still holds that change
    /// ([`HeldFile::replayed`]), then those that its adopt event names
    /// beyond them ([`adopted_fix`]).
    files: Vec<HeldFile>,
    /// What the fix is measured against.
    measure: FixBaseline,
}

/// What a fix by hand is measured against: as `adopt` measured it, or the
/// carrier of the record of a release of plain commits.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FixBaseline {
    /// An `adopt`'s fix ([`fix_baseline`]).
    Adopted {
        /// The write the adopt replaced and what that write composes, where
        /// it is the baseline ([`baseline_write`]).
        replaced: Option<(CommitId, Vec<CommitId>)>,
        /// What the adopt composes: its members
        /// ([`crate::release_model::ReleaseReading::members`]).
        composition: Vec<CommitId>,
    },
    /// The fix of the record of a release of plain commits
    /// ([`crate::release_model::plain_commits_carrier`]): the change of
    /// those commits over this carrier's own tree.
    Carrier(CommitId),
}

impl FixBaseline {
    /// The replaced write rebuilt on the adopt's composition, or an
    /// automerge of that composition where the replaced write is not the
    /// baseline ([`resolution_baseline`]); or the carrier itself.
    fn baseline(&self) -> jj::ResolutionBaseline<'_> {
        match self {
            Self::Adopted {
                replaced,
                composition,
            } => resolution_baseline(
                replaced
                    .as_ref()
                    .map(|(write, composed)| (write, composed.as_slice())),
                composition,
            ),
            Self::Carrier(carrier) => jj::ResolutionBaseline::Written(carrier),
        }
    }
}

/// What `write`, the write that a resolution replaces, composes, where it
/// is the baseline that the resolution is measured against.
///
/// It is the baseline where this repository holds it and knives checked
/// the release it was written over: `event`, the ledger event that records
/// it, bears no `; unchecked:` mark
/// ([`crate::release_model::unchecked_mark`]). What it composes is read
/// with `writes`, the release's earlier writes ([`write_composition`]).
/// `None` where it is not the baseline, and the baseline is an automerge
/// instead ([`resolution_baseline`]). `adopt` measures a resolution so, and
/// the gate measures an adopted fix as `adopt` measured it
/// ([`fix_baseline`]).
pub fn baseline_write(
    repo: &Repo,
    (writes, (event, write)): (&EarlierWrites, (&Entry, &CommitId)),
) -> Result<Option<Vec<CommitId>>, jj::JjError> {
    if repo.resolve_commit(write.as_str()).is_err()
        || crate::release_model::unchecked_mark(event).is_some()
    {
        return Ok(None);
    }
    write_composition(repo, (writes, write)).map(Some)
}

/// The baseline of a resolution of a commit that composes `composition`.
///
/// It is `replaced`, the write that the resolution replaces and what that
/// write composes, where that write is the baseline ([`baseline_write`]),
/// rebuilt on `composition`; else an automerge of `composition`.
pub const fn resolution_baseline<'a>(
    replaced: Option<(&'a CommitId, &'a [CommitId])>,
    composition: &'a [CommitId],
) -> jj::ResolutionBaseline<'a> {
    match replaced {
        Some((write, composed)) => jj::ResolutionBaseline::Rebuilt {
            write,
            composed,
            members: composition,
        },
        None => jj::ResolutionBaseline::Automerge(composition),
    }
}

/// The fixes by hand that the series holds ([`SeriesFixes`]), release by
/// release, from the last name to the first, each release's newest adopt
/// first.
///
/// There is one for each `adopt` that the ledger records of a release of
/// `entry`'s series, before or after that release's cut, whose hold has not
/// ended at one file or more, and one for each record of a release of plain
/// commits on a recorded write that lists the files of a fix
/// ([`crate::release_model::plain_commits_carrier`], [`Entry::fix_files`]),
/// whose fix is the change of those commits over that write's tree: a
/// record of commits that change no file of it holds no fix.
/// `writes` are the series' recorded writes, newest first
/// ([`crate::release_model::series_writes`]): the first is the baseline's
/// [`CompositionBaseline::newest_write`], the newest release's newest
/// recorded write. An adopt holds a fix when its event records one
/// ([`crate::release_model::adopted_fix_replaces`]).
///
/// Each file of a fix is held on its own, against its reference: the
/// newest of `writes` that holds the file with no conflict
/// ([`FixReferences::of`]). A write that leaves the file conflicted neither
/// ends its hold nor holds what a subject must hold there. The hold on a
/// file ends where its reference no longer holds the adopt's content there
/// ([`adopted_fix`]). So a fix that a later cut or edit kept stays held,
/// however many releases later, and a later write that removes the fix
/// from one file, or changes the fix's lines there again, ends the hold on
/// that file alone. Where this repository does not hold the newest write,
/// nothing here can tell what that write holds: no fix is held, and the
/// gate refuses for that write ([`CompositionCheck::absent_write`]).
///
/// An adopt or a record whose commit this repository does not hold holds
/// nothing, nor does a record whose carrier it does not hold: no reading
/// here can tell what its fix changed, so it counts neither for nor against
/// a subject, and the gate names it ([`SeriesFixes::absent`]).
pub fn adopted_fixes(
    repo: &Repo,
    entry: &RepoEntry,
    (ledger, tips): (&[Entry], &BookmarkTips),
    writes: &[SeriesWrite<'_>],
) -> anyhow::Result<SeriesFixes> {
    let mut found = SeriesFixes::default();
    if writes
        .first()
        .is_none_or(|newest| repo.resolve_commit(newest.commit.as_str()).is_err())
    {
        return Ok(found);
    }
    let mut references = FixReferences {
        writes,
        found: BTreeMap::new(),
    };
    let names = crate::release_model::recorded_release_names(ledger, &entry.release_scheme());
    for name in names.into_iter().rev() {
        let events: Vec<(&Entry, RecordedWrite)> =
            crate::release_model::recorded_write_events(ledger, name).collect();
        // The carrier of a record of a release of plain commits that holds a
        // fix: one whose commits change a file of that carrier.
        let fix_carrier = |event: &Entry| {
            crate::release_model::plain_commits_carrier(event, name)
                .filter(|_| !event.fix_files.is_empty())
        };
        let holds_fix = |event: &Entry| {
            fix_carrier(event).is_some()
                || crate::release_model::adopted_fix_replaces(event, name).is_some()
        };
        if !events.iter().any(|(event, _)| holds_fix(event)) {
            continue;
        }
        let published = tips.get(&BookmarkRef::Remote {
            branch: BranchName::new(name),
            remote: RemoteName::new(entry.publish_remote()),
        });
        let earlier = EarlierWrites::read(repo, name, ledger, published)?;
        for (at, (event, adopt)) in events.iter().enumerate() {
            let carrier = fix_carrier(event);
            let replaced = crate::release_model::adopted_fix_replaces(event, name);
            if carrier.is_none() && replaced.is_none() {
                continue;
            }
            if repo.resolve_commit(adopt.commit.as_str()).is_err()
                || carrier
                    .as_ref()
                    .is_some_and(|carrier| repo.resolve_commit(carrier.as_str()).is_err())
            {
                found.absent.push(AbsentAdopt {
                    name: name.to_owned(),
                    commit: adopt.commit.clone(),
                });
                continue;
            }
            let measure = match (carrier, replaced) {
                (Some(carrier), _) => FixBaseline::Carrier(carrier),
                (None, replaced) => {
                    let replaced = replaced.and_then(|replaced| {
                        events
                            .iter()
                            .skip(at + 1)
                            .find(|(_, older)| older.commit.short() == replaced)
                    });
                    fix_baseline(repo, &earlier, &adopt.commit, replaced)?
                }
            };
            let recorded = (*event, &adopt.commit);
            if let Some(fix) = adopted_fix(repo, measure, (name, recorded), &mut references)? {
                found.fixes.push(fix);
            }
        }
    }
    Ok(found)
}

/// What [`adopted_fixes`] reads of the series' fixes by hand.
#[derive(Debug, Default)]
pub struct SeriesFixes {
    /// Each fix by hand that the series holds at one file or more.
    pub fixes: Vec<AdoptedFix>,
    /// Each adopt whose commit this repository does not hold, which holds
    /// nothing.
    pub absent: Vec<AbsentAdopt>,
}

/// The reference of each file of a fix by hand ([`HeldFile::reference`]),
/// found once for each file.
struct FixReferences<'a> {
    /// The series' recorded writes, newest first
    /// ([`crate::release_model::series_writes`]).
    writes: &'a [SeriesWrite<'a>],
    /// Each file found so far, with its reference.
    found: BTreeMap<String, FixReference>,
}

impl FixReferences<'_> {
    /// The reference of `file`, a repository path: the newest of
    /// [`Self::writes`] that holds it with no conflict, a file, a symlink, a
    /// directory or nothing. A knives write that leaves the file conflicted
    /// is no reference: it neither removes a fix there nor holds what a
    /// subject must hold. The walk stops at a write that this repository
    /// does not hold, which nothing here can read, and names it
    /// ([`FixReference::Unread`]).
    fn of(&mut self, repo: &Repo, file: &str) -> Result<FixReference, jj::JjError> {
        if let Some(found) = self.found.get(file) {
            return Ok(found.clone());
        }
        let mut reference = FixReference::Conflicted;
        for write in self.writes {
            if repo.resolve_commit(write.commit.as_str()).is_err() {
                reference = FixReference::Unread {
                    name: write.name.to_owned(),
                    commit: write.commit.clone(),
                };
                break;
            }
            if !repo.conflicted_at(&write.commit, file)? {
                reference = FixReference::Write(write.commit.clone());
                break;
            }
        }
        self.found.insert(file.to_owned(), reference.clone());
        Ok(reference)
    }
}

/// The fix by hand that `adopt`, a commit that `event`, an `adopt` event of
/// `name` or the cut event of a release of plain commits, recorded, holds
/// against `measure`: the write an adopt's event replaced, with its event,
/// when the ledger still records it ([`fix_baseline`]), or the carrier of
/// the release of plain commits. That is each file of it whose hold has not
/// ended, with its reference, which `references` finds. `None` where the
/// hold has ended at every file. This repository holds `adopt`
/// ([`adopted_fixes`]).
///
/// Its files are those of the adopt's change and those that `event` names
/// beyond them ([`measured_fix_files`]). A deletion is content: the file's
/// absence is the fix there.
///
/// Where `measure` is an automerge of the adopt's composition, which stands
/// in for the write the adopt replaced where that write is no baseline here
/// ([`fix_baseline`]), only the files that `event` names are files of the
/// fix. The adopt measured its fix against that write, which carries each
/// earlier fix by hand of the release, and the automerge carries none of
/// them, so the change against it also holds those earlier fixes. They are
/// the earlier adopts' own fixes, each held as its own adopt holds it, never
/// this adopt's: so a clone without the replaced write charges this adopt
/// with the files it fixed, as one that holds the write does. `event` names
/// those files ([`AdoptedFixText::names`]): a `fix_files` list holds each
/// one, and an older event's text holds each one whole, as a run of its
/// pieces, so the match reads a wide path too, not only one the capped
/// enumeration of its named files gives back. The one path it cannot read is
/// one that holds `, `, which the text names no better than its pieces: the
/// match keeps a piece of it, so a stand-in clone refuses rather than lose a
/// fix, and the record names the piece.
///
/// An event without its `fix_files` list, as an older knives writes it,
/// names its files in its text alone, which gives back a path that holds a
/// separator in pieces ([`crate::release_model::AdoptedFixFiles::from_text`]).
/// The adopt's change gives its real files, so a path that the text may name
/// is a file of the fix only where the adopt's own tree holds it: a piece
/// such as `y.txt` of `x, y.txt` is no file of it. A string that is no
/// repository path, as a peer's ledger may carry, is no file of the fix
/// ([`jj::is_repository_path`]).
fn adopted_fix(
    repo: &Repo,
    measure: FixBaseline,
    (name, (event, adopt)): (&str, (&Entry, &CommitId)),
    references: &mut FixReferences<'_>,
) -> Result<Option<AdoptedFix>, jj::JjError> {
    let fix_text = crate::release_model::adopted_fix_text(event, name);
    let named = fix_text.files();
    let from_text = named.from_text;
    let named: Vec<String> = named
        .files
        .into_iter()
        .filter(|file| jj::is_repository_path(file))
        .collect();
    let named = if from_text {
        repo.held_paths(adopt, &named)?
    } else {
        named
    };
    // In a stand-in clone, the change against the automerge holds this adopt's
    // fix and every earlier fix the replaced write carried, so hold the change
    // to the files this adopt's event names ([`AdoptedFixText::names`]). The
    // match reads a path whole, so it keeps a wide path a text event cannot
    // enumerate, and drops an inherited file the event does not name.
    let stand_in = matches!(measure, FixBaseline::Adopted { replaced: None, .. });
    let filter = stand_in.then_some(&fix_text);
    let files = measured_fix_files(
        repo,
        (measure.baseline(), adopt),
        (named, filter),
        references,
    )?;
    Ok((!files.is_empty()).then(|| AdoptedFix {
        name: name.to_owned(),
        commit: adopt.clone(),
        files,
        measure,
    }))
}

/// The files of the fix by hand of `adopt`, which this repository measures
/// against `baseline`, whose hold has not ended, each with its reference
/// ([`FixReferences::of`]) and whether the adopt's change changes it
/// ([`HeldFile::replayed`]).
///
/// The hold on a file of the adopt's change lasts while the change replays
/// empty onto the file's reference there
/// ([`jj::Repo::uncarried_resolution_paths`]), replayed once for each
/// reference. So the hold on a file that the fix deleted lasts while the
/// reference holds nothing there, and ends where it holds the file again.
/// A file of `named`, the files that the adopt's event names, each once,
/// that the change leaves out is one that nothing here measures: its hold
/// lasts while its reference holds there what the adopt holds, nothing at
/// both included. A file with no reference stays held. With `filter`, this
/// adopt's event ([`AdoptedFixText`]) in a stand-in clone, a file of the
/// change the event does not name is no file of the fix: it is an earlier
/// fix the replaced write carried, held by its own adopt ([`adopted_fix`]).
fn measured_fix_files(
    repo: &Repo,
    (baseline, adopt): (jj::ResolutionBaseline<'_>, &CommitId),
    (named, filter): (
        Vec<String>,
        Option<&crate::release_model::AdoptedFixText<'_>>,
    ),
    references: &mut FixReferences<'_>,
) -> Result<Vec<HeldFile>, jj::JjError> {
    let changes = jj::resolution_changes(repo, baseline, adopt)?;
    let touched: Vec<String> = changes
        .resolved
        .into_iter()
        .chain(changes.beyond)
        .filter(|path| filter.is_none_or(|fix| fix.names(path)))
        .collect();
    let mut uncarried: Vec<(CommitId, Vec<String>)> = Vec::new();
    let mut files = Vec::new();
    for path in &touched {
        let reference = references.of(repo, path)?;
        let held = match &reference {
            FixReference::Unread { .. } | FixReference::Conflicted => true,
            FixReference::Write(write) => {
                if let Some((_, paths)) = uncarried.iter().find(|(onto, _)| onto == write) {
                    !paths.contains(path)
                } else {
                    let paths = repo.uncarried_resolution_paths(baseline, adopt, write)?;
                    let held = !paths.contains(path);
                    uncarried.push((write.clone(), paths));
                    held
                }
            }
        };
        if held {
            files.push(HeldFile {
                path: path.clone(),
                reference,
                replayed: true,
            });
        }
    }
    let touched: HashSet<&str> = touched.iter().map(String::as_str).collect();
    for path in named {
        if touched.contains(path.as_str()) {
            continue;
        }
        let reference = references.of(repo, &path)?;
        let held = match &reference {
            FixReference::Unread { .. } | FixReference::Conflicted => true,
            FixReference::Write(write) => repo.same_path_value(write, adopt, &path)?,
        };
        if held {
            files.push(HeldFile {
                path,
                reference,
                replayed: false,
            });
        }
    }
    Ok(files)
}

/// What the fix by hand of `adopt`, a commit this repository holds, is
/// measured against, as `adopt` measured it ([`adopted_fix`]): the write
/// that the adopt replaced, `replaced`, rebuilt on the adopt's composition,
/// where that write is the baseline ([`baseline_write`]); else an automerge
/// of that composition.
fn fix_baseline(
    repo: &Repo,
    writes: &EarlierWrites,
    adopt: &CommitId,
    replaced: Option<&(&Entry, RecordedWrite)>,
) -> Result<FixBaseline, jj::JjError> {
    let reading = read_release(repo, (writes, adopt))?;
    let replaced = match replaced {
        Some((event, older)) => baseline_write(repo, (writes, (*event, &older.commit)))?
            .map(|composed| (older.commit.clone(), composed)),
        None => None,
    };
    Ok(FixBaseline::Adopted {
        replaced,
        composition: reading.members,
    })
}

/// What the composition gate compares: the cut's parents against the members
/// its baseline records, the previous cut's and the newest write's.
#[derive(Debug)]
pub struct CompositionDelta<'a> {
    pub baseline: &'a CompositionBaseline<'a>,
    pub pins: &'a crate::release_pins::Pins,
    /// The cut's parents, for identity, rewrite and same-tree fast paths.
    pub parents: &'a [CommitId],
    /// Every member of the release being checked, by the rule of the
    /// members of the release in hand
    /// ([`crate::release_model::read_release_in_hand`]): its member parents,
    /// then each member that its record keeps through its carrier, or, for a
    /// release that no event records yet, each member that its carriers list
    /// and that is not still removed; for the record of a release of plain
    /// commits, its carrier's members; for a candidate, its own member
    /// parents and those its carrier's record keeps. A carrier is none of
    /// them. The drop rule reads these as the members of the release being
    /// checked ([`ledger_drop`]): a recorded member that one of them is,
    /// stands for as a rewrite or holds in its history is no drop, and it is
    /// then read line by line, so a carrier's ancestry alone cancels no drop
    /// and excuses no lost line. The fix check reads them too ([`fix_lacks`]).
    pub members: &'a [CommitId],
    /// The audit's base: what every current member forks from, the one base
    /// that every reader of the members reads ([`members_base`]). A recorded
    /// member that is an ancestor of it entered the cut through the base — how
    /// a merge-landed member reads as carried after a rebase.
    pub base: &'a CommitId,
    /// The upstream trunk tip. A member reachable from it but not from the
    /// base, and no member of the release being checked
    /// ([`Self::members`]), landed upstream past what the cut ships: the
    /// trunk carries it, this cut does not, and that is a drop.
    pub trunk: &'a CommitId,
    pub tips: &'a BookmarkTips,
    /// The fixes by hand that the series holds ([`adopted_fixes`]): each
    /// adopt's fix, of any release of the series, at each file where its
    /// hold has not ended, with the file's reference. The subject must
    /// carry each such file ([`fix_lacks`]). Each adopt this repository
    /// does not hold is named, and holds nothing.
    pub fixes: &'a SeriesFixes,
}

/// Members the baseline records that the cut subject does not carry, and the
/// fixes by hand that the series holds that it lacks.
///
/// Identity accounts for a member that is still a parent or entered through
/// the cut's base. Ancestry through another member parent does not carry it:
/// the checks below read that member's own lines against the subject. A
/// member whose change was rewritten — `jj rebase` keeps the change id and
/// mints a new commit — is carried when a rewrite that stands for it is a
/// parent or the base reaches it ([`Repo::standing_rewrites_of`]); a rewrite
/// reached only through another parent, as under a landing built on it,
/// carries nothing, and the member's lines are read. The recorded commit
/// itself is never an ancestor again after a rebase. A commit that only
/// shares its change id, such as the older version a newer member replaced,
/// carries nothing for it here, and the checks below measure the member.
/// The one exception is the succession the ledger records: a member of the
/// previous cut whose change id a member of the newest write has is
/// superseded by that member, as `advance` recorded it, and is not held;
/// that member is. A member recreated outside jj, or reworded, with exactly
/// its tree is carried when that twin is a parent ([`Repo::same_tree`]), and
/// the twin is named. A twin under a parent carries nothing on its own: the
/// member's lines are read, and the twin then excuses one finding only, the
/// file the member adds that the subject changed, which no reading can
/// answer ([`Repo::same_tree_between`], [`LostKind::AddedFileChanged`]). A
/// member that lacks a line, or whose path is conflicted, is never excused.
/// A member that none of these account for is read by its own
/// lines against the subject ([`jj::Repo::member_lines`]), the same measure
/// [`audit_cut`] applies to current members, taken from the member's own
/// fork point so a moved base is never charged to the member: that accounts
/// for one that landed upstream as a squash, or one rewritten in another
/// clone. A member whose own path the subject leaves conflicted, or that is
/// conflicted at the member's tip, and that lacks nothing else, is
/// inconclusive. A member the trunk reaches that is no member of the
/// release being checked ([`CompositionDelta::members`]) is dropped without
/// a reading, as at knives 5.1.0 (spec R6): the trunk carries it, and this
/// subject does not; one that is such a member is read as any member is, so
/// a kept member that upstream merged after the base stays carried. Every
/// other member is read from the base the gate reads its own change from
/// ([`gate_member_base`]): its fork point with the trunk
/// ([`Repo::change_base`]) or its Historical pin, even where it is built on
/// an earlier recorded write, whose lines it then holds: no evidence below
/// narrows that base, so the lines it carries from that write stay its to
/// hold. One whose lines the subject lacks, but whose own change from that
/// base replays onto the subject with no change, is carried: the subject
/// holds its change ([`CutSubject::git_replay_outcome`],
/// [`CompositionCheck::replayed`]). One that lacks a
/// line, that no member of the release being checked is, stands for as a
/// rewrite or holds in its history, and that an edit that composes the
/// release afresh left out
/// ([`CompositionBaseline::left_out`]) is a drop ([`ledger_drop`],
/// [`CompositionCheck::removed`]): it is not read against a write that
/// lists it, and `--allow-drop` states it. Where whether that write left it
/// out needs a member parent of it that this repository does not hold,
/// nothing proves the drop ([`CompositionCheck::unproven`]). Every other
/// member that lacks a line, one that a member of that release brings back
/// among them, and one that no write left out, or that a cut or an `adopt`
/// left out, is read against the newest recorded write that lists it
/// ([`member_reference`]), whichever write the subject follows and whether
/// that write is the newest: a line that write already lacked is carried
/// forward, and a line it held that the subject lacks still drops the
/// member. Ancestry through another parent never stands in for that
/// reading ([`reaches_any`]), and a member that brings the member back ends
/// its drop without carrying any of its lines. A line that the reading
/// still lacks after that is carried only where a member of the release
/// being checked replaced that very line by a commit of its own, on a
/// recorded write that holds the recorded member, and the subject holds
/// that member's replacement ([`read_carried_rewrites`]). A line that no
/// member's commit replaced so, as where a merge's resolution wrote it
/// away, a member stacked on the recorded member dropped it, or a commit
/// changed the same text at another occurrence, or whose replacement the
/// subject does not hold, still drops the member.
/// A member that lacks a line where this repository does not hold that
/// write, and that write is not the newest one, is unread
/// ([`CompositionCheck::unread`]) unless the stand-in rule proves its
/// composition or a later published write of its name supersedes it
/// ([`MemberReference::Superseded`]). A recorded commit this repository cannot resolve counts as dropped:
/// unverifiable must not read as carried. So does the newest write itself:
/// a subject held against a write this repository does not hold is refused
/// ([`CompositionCheck::absent_write`]), never held to less.
///
/// Each fix by hand that the series holds ([`CompositionDelta::fixes`]) is
/// held file by file, each file against its reference and the members of
/// the release being checked ([`CompositionDelta::members`], [`fix_lacks`]),
/// each named as its local bookmark names it ([`release_member_name`]),
/// whatever the subject's ancestry. A fix the subject lacks at a file is
/// named by its adopt, with each file it lacks
/// ([`CompositionCheck::dropped_fixes`]); at a file that the subject leaves
/// conflicted, where the newest recorded write is conflicted there too, as
/// a knives cut over a conflicted write is, the fix is inconclusive instead,
/// before any order of the members' changes is read, and refuses nothing
/// ([`CompositionCheck::inconclusive_fixes`]), so the cut goes ahead with
/// the conflict for the person to resolve in place and `adopt`. A file the
/// subject leaves conflicted where the newest write is not, as on a
/// bookmark left behind a later adopt, is never carried: it is lacked, or
/// undecided where the order rule reads nothing. A file whose carriage
/// nothing here reads is undecided ([`CompositionCheck::undecided_fixes`]).
/// Each adopt this repository does not hold is named, and holds nothing
/// ([`CompositionCheck::absent_adopts`]).
pub fn uncarried_recorded_members(
    repo: &Repo,
    path: &Path,
    subject: &mut CutSubject<'_>,
    delta: &CompositionDelta<'_>,
) -> anyhow::Result<CompositionCheck> {
    let mut check = uncarried_recorded_fixes(
        (repo, &mut *subject),
        path,
        (delta.baseline, delta.members, delta.fixes),
        delta.tips,
    )?;
    // The newest write's members, by change id where this repository holds
    // them: what a member of the previous cut is superseded by.
    let newest = delta
        .baseline
        .newest_write
        .as_ref()
        .map_or(&[][..], |write| write.members.as_slice());
    let mut successors = Vec::new();
    for member in newest {
        if repo.resolve_commit(member.as_str()).is_ok() {
            successors.push(repo.change_id_of(member.as_str())?);
        }
    }
    let (additional, qualified) = delta.baseline.superseded_obligations(repo, |member| {
        Ok(!delta.parents.contains(member)
            && (repo.resolve_commit(member.as_str()).is_err()
                || !successors.contains(&repo.change_id_of(member.as_str())?)))
    })?;
    check.supersessions.extend_writes(qualified);
    let mut evidence = RewriteEvidence::of(repo, delta.baseline, delta.parents);
    for member in delta.baseline.members().chain(&additional) {
        if delta.parents.contains(member) {
            continue;
        }
        if repo.resolve_commit(member.as_str()).is_err() {
            check.dropped.push(RecordedMember {
                commit: member.clone(),
                name: format!("{} (not known to this repository)", member.short()),
            });
            continue;
        }
        if !newest.contains(member) && successors.contains(&repo.change_id_of(member.as_str())?) {
            continue;
        }
        if reaches_any(repo, member, delta)? {
            check.held.push(member.clone());
            continue;
        }
        if let Some(carried) = carried_by_rewrite_or_twin(repo, member, delta)? {
            if let Carriage::Twin(twin) = carried {
                check
                    .twins
                    .push((recorded_member_name(member, delta.tips), twin));
            }
            check.held.push(member.clone());
            continue;
        }
        if !delta.members.contains(member) && repo.is_ancestor(member, delta.trunk)? {
            check.dropped.push(recorded_member(member, delta.tips));
            continue;
        }
        let base = gate_member_base(repo, delta, member)?;
        let recorded = recorded_member(member, delta.tips);
        let mut lines = subject.member_lines(repo, &recorded.name, (&base, member))?;
        carry_replayed((repo, &*subject), (member, &base), &mut lines, &mut check)?;
        let (recorded, mut lines) = if lines.reading == Reading::Missing {
            let read = (recorded, lines);
            let at = (member, &base);
            match read_lacking_member((repo, delta), at, read, &mut check)? {
                Some(read) => read,
                None => continue,
            }
        } else {
            (recorded, lines)
        };
        if lines.reading == Reading::Missing {
            read_carried_rewrites(
                (repo, &*subject, delta),
                (member, &base),
                (&recorded, &mut lines),
                (&mut evidence, &mut check.rewritten),
            )?;
        }
        if let Some(twin) = excusing_twin(repo, (member, &lines), delta)? {
            check.twins.push((recorded.name, twin));
            check.held.push(member.clone());
            check.members.push(lines);
            continue;
        }
        match lines.reading {
            Reading::Carried | Reading::CarriedForward => check.held.push(member.clone()),
            Reading::Inconclusive => check.inconclusive.push(recorded),
            Reading::Missing => check.dropped.push(recorded),
        }
        check.members.push(lines);
    }
    Ok(check)
}

/// Carry every lost entry of `lines`, the reading of the recorded member at
/// `member` from `base`, where `git merge-tree --write-tree
/// --merge-base=<base> <subject> <member>` is clean and gives the subject's
/// own tree: the subject holds that change, whatever its lines read
/// ([`CutSubject::git_replay_outcome`]). A conflict git reports, by a merge
/// driver or `binary` in the subject's `.gitattributes` included, is never
/// read as empty, and a rename git finds counts as git counts it.
/// `check` then gets the line the cut prints ([`CompositionCheck::replayed`]).
fn carry_replayed(
    (repo, subject): (&Repo, &CutSubject<'_>),
    (member, base): (&CommitId, &CommitId),
    lines: &mut MemberLines,
    check: &mut CompositionCheck,
) -> anyhow::Result<()> {
    if lines.reading != Reading::Missing
        || subject.git_replay_outcome(repo, (base, member))? != RebaseOutcome::Empty
    {
        return Ok(());
    }
    let replayed = lines.clone();
    lines.carry_forward(&replayed);
    check.replayed.push(format!(
        "  {}: carried: its own change from {} replays onto this cut with no change",
        inline_human_text(&lines.label),
        inline_human_text(base.short()),
    ));
    Ok(())
}

/// The base that the composition gate reads the own change of `member`, a
/// commit this repository holds, from: its fork point with the trunk, or,
/// for a member of the release being checked that the trunk took in after
/// the base, where the trunk took it in ([`Repo::unpinned_member_base`]);
/// or the base a Historical record pins it to ([`Pins::member_base`]). A
/// recorded member built on an earlier recorded write is read from here
/// too, never from that write: the write's own record may no longer list
/// the members whose lines it holds, so the lines it carries are the
/// member's to hold. A member of the release being checked has its own
/// commits past this base too ([`read_carried_rewrites`]): no other base
/// is ever chosen for a member.
///
/// [`Pins::member_base`]: crate::release_pins::Pins::member_base
fn gate_member_base(
    repo: &Repo,
    delta: &CompositionDelta<'_>,
    member: &CommitId,
) -> anyhow::Result<CommitId> {
    let ordinary = repo.unpinned_member_base(member, delta.trunk, delta.parents)?;
    Ok(delta
        .pins
        .member_base(repo, (member, delta.trunk), &ordinary)?
        .unwrap_or(ordinary))
}

/// The recorded writes of the series that this repository holds
/// ([`CompositionBaseline::writes`]), newest first, with the members each
/// lists; the subject's parents it holds; and, read the first time a
/// recorded member's lost line asks for them ([`read_carried_rewrites`]):
/// the commits of each member of the release being checked that sit on
/// those writes ([`Repo::commits_on_writes`]), each candidate's descendants
/// within the subject's history, and whether the subject holds each
/// candidate's whole change. These depend on no recorded member, so each is
/// read once a gate.
struct RewriteEvidence {
    written: Vec<CommitId>,
    listed: Vec<Vec<CommitId>>,
    heads: Vec<CommitId>,
    candidates: Option<Vec<(CommitId, Vec<jj::CommitOnWrite>)>>,
    later: HashMap<CommitId, Vec<CommitId>>,
    whole: HashMap<CommitId, bool>,
}

impl RewriteEvidence {
    fn of(repo: &Repo, baseline: &CompositionBaseline<'_>, parents: &[CommitId]) -> Self {
        let (written, listed) = baseline
            .writes
            .iter()
            .filter_map(|write| {
                let commit = repo.resolve_commit(write.commit.as_str()).ok()?;
                Some((commit, write.members.clone()))
            })
            .unzip();
        Self {
            written,
            listed,
            heads: parents
                .iter()
                .filter_map(|parent| repo.resolve_commit(parent.as_str()).ok())
                .collect(),
            candidates: None,
            later: HashMap::new(),
            whole: HashMap::new(),
        }
    }

    /// The commits that descend from `commit` within the subject's history,
    /// every parent of every merge counted ([`Repo::descendants_within`]).
    fn later(&mut self, repo: &Repo, commit: &CommitId) -> anyhow::Result<Vec<CommitId>> {
        if let Some(later) = self.later.get(commit) {
            return Ok(later.clone());
        }
        let later = repo.descendants_within(commit, &self.heads)?;
        self.later.insert(commit.clone(), later.clone());
        Ok(later)
    }

    /// Whether the subject holds the whole change of `on`'s commit, from its
    /// parent to it, at every path that commit touched: that change, read
    /// afresh, lacks nothing against the subject, nor against each commit
    /// that descends from it within the subject's history and changes one
    /// of those paths, a merge included; and no line of it is held only by
    /// its words ([`MemberLines::held_by_words`]), as one a later commit
    /// turned into a comment: such a line is not held.
    fn whole_change_held(
        &mut self,
        (repo, subject): (&Repo, &CutSubject<'_>),
        on: &jj::CommitOnWrite,
        name: &str,
    ) -> anyhow::Result<bool> {
        if let Some(held) = self.whole.get(&on.commit) {
            return Ok(*held);
        }
        let wholly =
            |reading: &MemberLines| reading.lost.is_empty() && reading.held_by_words.is_empty();
        let touched = repo.changed_paths(&on.parent, &on.commit)?;
        let change = (&on.parent, &on.commit);
        let mut held = wholly(&subject.member_lines_at((repo, name), change, &touched)?);
        if held {
            let later = self.later(repo, &on.commit)?;
            for newer in repo.touching(&later, &touched)? {
                if !wholly(&repo.member_lines_at(name, change, (&newer, &touched))?) {
                    held = false;
                    break;
                }
            }
        }
        self.whole.insert(on.commit.clone(), held);
        Ok(held)
    }
}

/// Judge each line of `lines`, the reading against the subject of the
/// recorded member at `member` from `base`, that a member of the release
/// being checked replaced by a commit of its own, by that commit.
///
/// The candidates are each member's own commits
/// ([`CompositionDelta::members`], [`Repo::commits_on_writes`]): each with
/// one parent, past the base the gate reads that member from
/// ([`gate_member_base`]) and the trunk, through any parent of any merge,
/// whose parent holds a recorded write of the series that holds the
/// recorded member, the recorded member an ancestor of that write and not
/// that write. A merge is never one, since its change is its resolution,
/// and nor is a commit that a recorded write in that member's own history
/// already holds, as another member's commit in an older cut the member is
/// built on: that commit is the write's, not the member's. The paths read
/// are those of lines still lost where that parent holds a regular file and
/// the commit another value ([`Repo::changed_file_paths`]), so a parent that
/// holds the path as a symlink, a submodule, a conflict or nothing shows
/// nothing held.
///
/// Such a commit is evidence where the subject holds its whole change
/// ([`RewriteEvidence::whole_change_held`]): its own change, from its
/// parent to it, at every path it touched, read afresh, lacks nothing
/// against the subject nor against any commit that descends from it within
/// the subject's history and changes one of those paths, through any parent
/// of a merge, and holds none of its lines only by their words. So a move or
/// a rename whose destination the subject lacks, or that a later commit
/// undid or turned into a comment, carries nothing. Then the recorded
/// member's reading against that parent holds the line, and its readings
/// lack it against the commit, against every commit that descends from it
/// within the subject's history and changes the path, a merge included,
/// against each recorded write that holds the commit, and, where a recorded
/// write held the commit, against each newer recorded write that lists the
/// recorded member and does not hold the commit: the commit took the line
/// away and nothing on any way to the subject put it back, and a later
/// recorded write that holds the line again, as a cut that dropped the
/// commit's member and restored the line, overrules the commit. None of
/// this reads a merge's parent order, nor which of its ancestors the
/// subject also lists as parents.
///
/// The line is then carried forward, and `rewritten` gets one line for each
/// such commit that carried anything, naming the recorded member, the
/// count of its lines that commit carried, the first member, in the order
/// of the release being checked, whose history holds the commit, the commit
/// itself, and the recorded write the commit's parent holds (of the newest
/// that hold the recorded member, the first in commit id order).
///
/// Nothing else is evidence. A merge's resolution is no member's commit: a
/// landing made by merging a release with a branch, or a release made by
/// hand that a later one merges, carries nothing. A commit on the recorded
/// member itself or on its own commits, as one of a member stacked on it,
/// sits on no recorded write that holds the recorded member, unless that
/// member merged such a write first; nor does one on a write that the
/// recorded member is built on or beside, or on the trunk's own copy of the
/// same text: the same bytes at another occurrence are no line of the
/// recorded member's. A replacement the subject does not hold carries
/// nothing, as where an earlier write recorded that member's line there as
/// lost with a reason: that reason was given for the member's line, not
/// for the recorded member's. Each commit is read by its own change, so a
/// rename split across commits, one deleting the path and a later one
/// adding the destination, reads as a deletion, and a deletion is
/// evidence. Some refusals are made on purpose: a commit whose whole change
/// is not held carries nothing even where only an unrelated part of it is
/// gone, a commit whose replacement a later commit of the same member
/// changed again carries nothing, and where the line reading of the
/// commit's own change misses its replacement, as another change beside it
/// can make it do, nothing is carried either: a person reads such a line,
/// with `--allow-loss`. A line of a fix by hand that a member's own commits
/// change keeps its own rule, a loss that needs a reason ([`fix_findings`]).
fn read_carried_rewrites(
    (repo, subject, delta): (&Repo, &CutSubject<'_>, &CompositionDelta<'_>),
    (member, base): (&CommitId, &CommitId),
    (recorded, lines): (&RecordedMember, &mut MemberLines),
    (evidence, rewritten): (&mut RewriteEvidence, &mut Vec<String>),
) -> anyhow::Result<()> {
    if evidence.candidates.is_none() {
        let mut candidates = Vec::new();
        for rewriter in delta.members {
            if repo.resolve_commit(rewriter.as_str()).is_err() {
                continue;
            }
            let bases = [
                gate_member_base(repo, delta, rewriter)?,
                delta.trunk.clone(),
            ];
            let on = repo.commits_on_writes(&evidence.written, (&bases, rewriter))?;
            candidates.push((rewriter.clone(), on));
        }
        evidence.candidates = Some(candidates);
    }
    let candidates = evidence.candidates.take().unwrap_or_default();
    let mut read = HashSet::new();
    let mut result = Ok(());
    'members: for (rewriter, commits) in &candidates {
        let name = recorded_member_name(rewriter, delta.tips);
        for on in commits {
            if !read.insert(on.commit.clone()) {
                continue;
            }
            let lost: Vec<String> = lines
                .lost
                .iter()
                .filter(|lost| !lost.carried_forward && lost.rewritable())
                .map(|lost| lost.path.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(str::to_owned)
                .collect();
            if lost.is_empty() {
                break 'members;
            }
            match carry_one_rewrite(
                (repo, subject, &mut *evidence),
                (member, base, &name),
                on,
                (lines, &lost),
            ) {
                Ok(Some((count, write))) if count > 0 => rewritten.push(format!(
                    "  {}: {count} line(s) carried as rewritten by {}, whose own commit {} on {} \
                     deleted or replaced them",
                    inline_human_text(&recorded.name),
                    inline_human_text(&name),
                    inline_human_text(on.commit.short()),
                    inline_human_text(write.short()),
                )),
                Ok(_) => {}
                Err(error) => {
                    result = Err(error);
                    break 'members;
                }
            }
        }
    }
    evidence.candidates = Some(candidates);
    result
}

/// Carry forward each line of `lines` at `lost`, the paths of its lines
/// still lost, that `on`, a commit of the member `name`'s history on a
/// recorded write, replaced, by the rule of [`read_carried_rewrites`]; the
/// count it carried forward, with the recorded write the commit's parent
/// holds that holds the recorded member at `member`, or `None` where the
/// commit is no evidence for it.
fn carry_one_rewrite(
    (repo, subject, evidence): (&Repo, &CutSubject<'_>, &mut RewriteEvidence),
    (member, base, name): (&CommitId, &CommitId, &str),
    on: &jj::CommitOnWrite,
    (lines, lost): (&mut MemberLines, &[String]),
) -> anyhow::Result<Option<(usize, CommitId)>> {
    let mut holder = None;
    for write in &on.writes {
        if write != member && repo.is_ancestor(member, write)? {
            holder = Some(write.clone());
            break;
        }
    }
    let Some(write) = holder else {
        return Ok(None);
    };
    let paths = repo.changed_file_paths(&on.parent, &on.commit, lost)?;
    if paths.is_empty() || !evidence.whole_change_held((repo, subject), on, name)? {
        return Ok(None);
    }
    let later = evidence.later(repo, &on.commit)?;
    let read_at =
        |version: &CommitId| repo.member_lines_at(&lines.label, (base, member), (version, &paths));
    let held = read_at(&on.parent)?;
    let mut tips = vec![read_at(&on.commit)?];
    for newer in repo.touching(&later, &paths)? {
        tips.push(read_at(&newer)?);
    }
    let mut oldest_holding = None;
    for (index, written) in evidence.written.iter().enumerate() {
        if written != &on.commit && repo.is_ancestor(&on.commit, written)? {
            tips.push(read_at(written)?);
            oldest_holding = Some(index);
        }
    }
    // The writes are newest first: each write newer than one that held the
    // commit, that lists the recorded member and does not hold the commit,
    // dropped it, and where it holds the line the commit carries nothing.
    for (index, written) in evidence
        .written
        .iter()
        .enumerate()
        .take(oldest_holding.unwrap_or(0))
    {
        let listed = evidence
            .listed
            .get(index)
            .is_some_and(|members| members.contains(member));
        if listed && !repo.is_ancestor(&on.commit, written)? {
            tips.push(read_at(written)?);
        }
    }
    let tips: Vec<&MemberLines> = tips.iter().collect();
    Ok(Some((lines.carry_forward_rewritten((&held, &tips)), write)))
}

/// The existing file-by-file fix check, shared with writers that separately
/// check member lines and superseded tips. This does not classify any member.
pub fn uncarried_recorded_fixes(
    (repo, subject): (&Repo, &mut impl jj::CompositionTree),
    path: &Path,
    (baseline, members, fixes): (&CompositionBaseline<'_>, &[CommitId], &SeriesFixes),
    tips: &BookmarkTips,
) -> anyhow::Result<CompositionCheck> {
    let mut check = CompositionCheck::default();
    let conflicted = subject.conflicted_files(path)?;
    if let Some(write) = &baseline.newest_write {
        check.absent_write = repo.resolve_commit(write.commit.as_str()).is_err();
        let named: Vec<(String, CommitId)> = members
            .iter()
            .map(|member| (release_member_name(member, tips), member.clone()))
            .collect();
        for fix in &fixes.fixes {
            fix_findings(
                (repo, &mut *subject),
                (fix, &named),
                (&write.commit, &conflicted),
                (tips, &mut check),
            )?;
        }
        check.absent_adopts.clone_from(&fixes.absent);
    }
    Ok(check)
}

/// Read `recorded`, the recorded member at `member` whose reading `lines`
/// against the subject, from `base`, lacks a line, beyond that reading.
///
/// A member that the previous cut or the newest recorded write lists, that
/// no member of the release being checked is, stands for as a rewrite or
/// holds in its history, and that an edit that composes the release afresh
/// left out, is a drop, read against no write that lists it
/// ([`ledger_drop`], [`CompositionCheck::removed`]); where whether a write
/// left it out needs a commit this repository does not hold, nothing proves
/// the drop ([`CompositionCheck::unproven`]). That is asked before any other
/// reading here: a drop is read from the members of the release being
/// checked and from the writes' events, never from the subject's lines. Only
/// the replay runs before this ([`carry_replayed`]): a member whose own
/// change the subject holds is never asked. A line of any other member, one
/// that a member of that release brings back among them, that the newest
/// recorded write that lists it already lacked is that write's, carried
/// forward, as the audit carries it ([`audit_cut`]): a subject is held to
/// the members the writes recorded, never to more than the write
/// that last listed each held of it. Where this repository does not hold
/// that write and no stand-in proves its composition, the member is unread
/// ([`member_reference`]). `None` where `check` holds the member now;
/// otherwise the member and its reading, to be judged by that reading.
fn read_lacking_member(
    (repo, delta): (&Repo, &CompositionDelta<'_>),
    (member, base): (&CommitId, &CommitId),
    (recorded, mut lines): (RecordedMember, MemberLines),
    check: &mut CompositionCheck,
) -> anyhow::Result<Option<(RecordedMember, MemberLines)>> {
    let baseline = delta.baseline;
    match ledger_drop(repo, delta, member, &mut check.supersessions)? {
        LedgerDrop::NoDrop => {}
        LedgerDrop::Drop => {
            check.removed.push(member.clone());
            check.dropped.push(recorded);
            check.members.push(lines);
            return Ok(None);
        }
        LedgerDrop::Unproven { write, parent } => {
            check.unproven.push(UnprovenDrop {
                member: recorded,
                release: write.name.clone(),
                write: write.as_write(),
                parent: parent.clone(),
            });
            check.members.push(lines);
            return Ok(None);
        }
    }
    let reference = read_against_reference(repo, baseline, (member, base), &mut lines)?;
    if let Some(write) = reference.listing() {
        check
            .references
            .push((member.clone(), ListingReference::of(write)));
    }
    let unread = match reference {
        MemberReference::Absent(write) => Some(write),
        MemberReference::StandIn(stand_in) => {
            check.stand_ins.push(stand_in_line(member, stand_in));
            None
        }
        MemberReference::Superseded(resolved) => {
            let effective = resolved.effective;
            check.supersessions.record(member, resolved);
            match effective {
                EffectiveReference::Absent(write) => Some(write),
                EffectiveReference::StandIn(stand_in) => {
                    check.stand_ins.push(stand_in_line(member, stand_in));
                    None
                }
                EffectiveReference::Held(_) | EffectiveReference::Zero => None,
            }
        }
        // The gate refuses an absent newest write on its own.
        MemberReference::Held(_) | MemberReference::AbsentNewest(_) | MemberReference::Unlisted => {
            None
        }
    };
    if let Some(write) = unread {
        check.unread.push(UnreadMember {
            member: recorded,
            release: write.name.clone(),
            write: write.as_write(),
        });
        check.members.push(lines);
        return Ok(None);
    }
    Ok(Some((recorded, lines)))
}

/// Whether a recorded member that the subject lacks a line of is a drop for
/// the release being checked ([`ledger_drop`]).
enum LedgerDrop<'b> {
    /// A member of the release being checked is it, stands for it as a
    /// rewrite or holds it in its history; neither record that the gate
    /// holds the release to lists it; no write left it out; or a cut or an
    /// `adopt` did: no drop, and it is read against the newest recorded
    /// write that lists it ([`member_reference`]).
    NoDrop,
    /// The previous cut or the newest recorded write lists it, no member of
    /// the release being checked is it, stands for it as a rewrite or holds
    /// it in its history, and an edit that composes the release afresh left
    /// it out.
    Drop,
    /// As [`Self::Drop`], but whether `write`, the first write after the
    /// newest that lists it that no member parent this repository holds
    /// shows kept it, left it out needs the history of `parent`, a member
    /// parent of `write` that this repository does not hold
    /// ([`LeftOut::Unknown`]). Nothing proves the drop.
    Unproven {
        write: &'b RecordedCut,
        parent: &'b CommitId,
    },
}

/// Whether the recorded member at `member`, a commit this repository holds,
/// is a drop for the release being checked ([`LedgerDrop`]), read from the
/// members of that release ([`CompositionDelta::members`]) and from the
/// events of the series' writes, never from a bookmark and never by a rule
/// of its own.
///
/// The members it asks about are those the composition gate holds the
/// release to: a recorded member of the previous cut or of the newest
/// recorded write by the rule of the members of a release
/// ([`RecordedCut::lists`]: a member parent of that write, or a member its
/// record keeps through its carrier, read at `delta`'s base). A member that
/// only some other earlier write listed is not asked about, so a drop, an
/// `include` of a branch built on the member, and a drop of that branch
/// leave a drop of the member alone. The gate also holds the release to each
/// member listed only by an absent intermediate write that a later
/// published write of its name supersedes
/// ([`CompositionBaseline::superseded_obligations`]): neither record lists
/// it, so this answers [`LedgerDrop::NoDrop`] for it, and its lines and the
/// ordinary loss and drop rules decide it. It is a drop where no member of the
/// release being checked is it, stands for it as a rewrite
/// ([`Repo::standing_rewrites_of`]) or holds it in its history, such as a
/// branch built on it, and where the write that left it out
/// ([`CompositionBaseline::left_out`]) is an edit that composes the release
/// afresh: an `include`, `drop`, `advance` or `rebase`. A member that holds
/// it still carries it, so its lost line is a loss, and one that brings it
/// back has it read again line by line against the newest recorded write
/// that lists it ([`member_reference`]); so is a member that no write left
/// out, or that a cut or an `adopt` left out, whose lost line is a loss
/// that only `--allow-loss` records. A carrier is no member of the release
/// being checked: its history neither ends a drop that an edit made nor
/// proves that the member is carried. Each history is read in this
/// repository. Where it does not hold a member parent of a later write
/// whose history the answer needs, nothing proves the drop. A drop is
/// stated with `--allow-drop` in every clone, whether or not the clone holds
/// the writes that listed and left out the member.
fn ledger_drop<'b>(
    repo: &Repo,
    delta: &CompositionDelta<'b>,
    member: &CommitId,
    evidence: &mut SupersessionEvidence,
) -> Result<LedgerDrop<'b>, jj::JjError> {
    let baseline = delta.baseline;
    let mut listed = false;
    for write in baseline.previous_cut.iter().chain(&baseline.newest_write) {
        if write.lists(repo, Some(delta.base), member)? {
            listed = true;
            break;
        }
    }
    if !listed {
        return Ok(LedgerDrop::NoDrop);
    }
    for held in delta.members {
        if held == member
            || (repo.resolve_commit(held.as_str()).is_ok() && repo.is_ancestor(member, held)?)
        {
            return Ok(LedgerDrop::NoDrop);
        }
    }
    let rewrites = repo.standing_rewrites_of(member)?;
    if delta.members.iter().any(|held| rewrites.contains(held)) {
        return Ok(LedgerDrop::NoDrop);
    }
    let (left_out, qualified) =
        baseline.left_out_with_evidence(repo, (member, Some(delta.base)))?;
    evidence.extend_writes(qualified);
    Ok(match left_out {
        LeftOut::Kept | LeftOut::By { afresh: false, .. } => LedgerDrop::NoDrop,
        LeftOut::By { afresh: true, .. } => LedgerDrop::Drop,
        LeftOut::Unknown { write, parent } => LedgerDrop::Unproven { write, parent },
    })
}

/// What a recorded member's lost lines are read against
/// ([`member_reference`]), as [`read_against_reference`] read them.
#[derive(Debug)]
pub enum MemberReference<'b> {
    /// The newest recorded write that lists the member, which this
    /// repository holds: a line of the member that it already lacked is
    /// carried forward.
    Held(&'b RecordedCut),
    /// The absent listing write's composition proved from its event and a
    /// held write by the one seven-condition rule: a line of the member
    /// that the held write already lacked is carried forward, and the
    /// evidence is for the caller's report.
    StandIn(crate::release_model::StandIn<'b>),
    /// That write, which this repository does not hold, and which is not the
    /// newest write: nothing here can tell which of the member's lines it
    /// lacked, no older write stands in for it, and no later published write
    /// of its name supersedes it, so the member is unread and its reader
    /// refuses, naming that write.
    Absent(&'b RecordedCut),
    /// That write, the newest recorded write
    /// ([`CompositionBaseline::newest_write`]), which this repository does
    /// not hold: nothing is carried forward. The gate refuses it on its own
    /// ([`CompositionCheck::absent_write`]), so it reads nothing more of the
    /// member; an `advance` reads the member as unread and names that write.
    AbsentNewest(&'b RecordedCut),
    /// No recorded write lists the member: nothing is carried forward.
    Unlisted,
    /// Qualified earlier writes were skipped. This is not `Unlisted`: its
    /// evidenced zero outcome carries no lines forward and grants no allowance.
    Superseded(SupersededReference<'b>),
}

/// The selected listing, every qualified skipped write, and the effective
/// result of the same ordered reference rule on the next older listings.
#[derive(Debug)]
pub struct SupersededReference<'b> {
    pub listing: &'b RecordedCut,
    pub skipped: Vec<crate::release_model::PublishedSupersession>,
    pub effective: EffectiveReference<'b>,
}

/// A reference reached only after qualified supersession. An unqualified
/// absent older listing stays unread; running out of listings is distinct.
#[derive(Debug, Clone, Copy)]
pub enum EffectiveReference<'b> {
    Held(&'b RecordedCut),
    StandIn(crate::release_model::StandIn<'b>),
    Absent(&'b RecordedCut),
    Zero,
}

impl<'b> MemberReference<'b> {
    /// The held content reference, including an older held stand-in.
    pub const fn held(&self) -> Option<&'b RecordedCut> {
        match self {
            Self::Held(write) => Some(*write),
            Self::StandIn(stand_in) => Some(stand_in.held),
            Self::Superseded(superseded) => superseded.effective.held(),
            Self::Absent(_) | Self::AbsentNewest(_) | Self::Unlisted => None,
        }
    }

    /// The listing identity used by existing reports and loss attribution.
    /// Supersession uses the effective reference, never an absent skipped W.
    pub const fn listing(&self) -> Option<&'b RecordedCut> {
        match self {
            Self::Held(write) | Self::Absent(write) | Self::AbsentNewest(write) => Some(*write),
            Self::StandIn(stand_in) => Some(stand_in.listing),
            Self::Superseded(superseded) => superseded.effective.listing(),
            Self::Unlisted => None,
        }
    }
}

impl<'b> EffectiveReference<'b> {
    pub const fn held(self) -> Option<&'b RecordedCut> {
        match self {
            Self::Held(write) => Some(write),
            Self::StandIn(stand_in) => Some(stand_in.held),
            Self::Absent(_) | Self::Zero => None,
        }
    }

    pub const fn listing(self) -> Option<&'b RecordedCut> {
        match self {
            Self::Held(write) | Self::Absent(write) => Some(write),
            Self::StandIn(stand_in) => Some(stand_in.held),
            Self::Zero => None,
        }
    }
}

/// Resolve a member's newest listing, preserving the held, absent-newest and
/// seven-condition stand-in paths before consulting published supersession.
pub fn member_reference<'b>(
    repo: &Repo,
    baseline: &'b CompositionBaseline<'_>,
    member: &CommitId,
) -> Result<MemberReference<'b>, jj::JjError> {
    reference_from(repo, baseline, member, baseline.listing_write(member))
}

/// The same resolver at the horizon strictly older than `write`, for an
/// adopt's conflicted superseded tip.
pub fn member_reference_before<'b>(
    repo: &Repo,
    baseline: &'b CompositionBaseline<'_>,
    member: &CommitId,
    write: &CommitId,
) -> Result<MemberReference<'b>, jj::JjError> {
    reference_from(
        repo,
        baseline,
        member,
        baseline.listing_write_before(member, write),
    )
}

fn reference_from<'b>(
    repo: &Repo,
    baseline: &'b CompositionBaseline<'_>,
    member: &CommitId,
    listing: Option<&'b RecordedCut>,
) -> Result<MemberReference<'b>, jj::JjError> {
    let Some(listing) = listing else {
        return Ok(MemberReference::Unlisted);
    };
    let mut write = listing;
    let mut skipped = Vec::new();
    let effective = loop {
        let error = match repo.resolve_commit(write.commit.as_str()) {
            Ok(_) if skipped.is_empty() => return Ok(MemberReference::Held(write)),
            Ok(_) => break EffectiveReference::Held(write),
            Err(error) => error,
        };
        if baseline
            .newest_write
            .as_ref()
            .is_some_and(|newest| newest.commit == write.commit)
        {
            if skipped.is_empty() {
                return Ok(MemberReference::AbsentNewest(write));
            }
            break EffectiveReference::Absent(write);
        }
        if let Some(stand_in) = baseline.stand_in(repo, write)? {
            if skipped.is_empty() {
                return Ok(MemberReference::StandIn(stand_in));
            }
            break EffectiveReference::StandIn(stand_in);
        }
        let identity = baseline.write_identity(repo, &write.commit)?;
        if repo.held_commit(identity.as_str())?.is_some() {
            return Err(error);
        }
        let Some(qualified) = baseline.supersession(repo, write)? else {
            if skipped.is_empty() {
                return Ok(MemberReference::Absent(write));
            }
            break EffectiveReference::Absent(write);
        };
        if !skipped
            .iter()
            .any(|seen: &crate::release_model::PublishedSupersession| {
                seen.release == qualified.release && seen.write == qualified.write
            })
        {
            skipped.push(qualified);
        }
        let Some(at) = baseline
            .writes
            .iter()
            .position(|recorded| std::ptr::eq(recorded, write))
        else {
            break EffectiveReference::Absent(write);
        };
        let Some(older) = baseline.older_listing(member, at) else {
            break EffectiveReference::Zero;
        };
        write = older;
    };
    Ok(MemberReference::Superseded(SupersededReference {
        listing,
        skipped,
        effective,
    }))
}

/// Carry forward in `lines`, the reading of the recorded member at
/// `member` from `base` against a subject, each line that the member's
/// reference already lacked, and return that reference.
///
/// The reference is the newest recorded write of `baseline` that lists the
/// member, read from the same base ([`member_reference`],
/// [`MemberLines::carry_forward`]): a held write, the held write that
/// stands in for it, or the effective held reference that same-name
/// supersession reaches ([`MemberReference::held`]), carries lines
/// forward, and every other reference carries none. The one reading of a recorded member against its
/// reference: the composition gate reads each member that a subject lacks
/// a line of by it ([`read_lacking_member`]), and an `advance` reads the
/// old tip of each member that it replaces with a tip built on it by it, so
/// both are held to the same write.
pub fn read_against_reference<'b>(
    repo: &Repo,
    baseline: &'b CompositionBaseline<'_>,
    (member, base): (&CommitId, &CommitId),
    lines: &mut MemberLines,
) -> Result<MemberReference<'b>, jj::JjError> {
    let reference = member_reference(repo, baseline, member)?;
    let held = reference.held().map(|write| &write.commit);
    if let Some(held) = held {
        lines.carry_forward(&repo.member_lines(&lines.label, (base, member), held)?);
    }
    Ok(reference)
}

/// Why a missing listing write leaves a member's lines unread. The gate
/// and an advance's old-tip refusal give the same explanation.
pub const UNREAD_REFERENCE: &str = "this repository does not hold that commit, so it cannot \
    tell whether that write already lacked them, and no older write stands in for it";

/// One short evidence line for the cut's and advance's reading. All ids
/// come from the ledger or repository, so they are escaped as human text.
pub fn stand_in_line(member: &CommitId, stand_in: crate::release_model::StandIn<'_>) -> String {
    let fix = if stand_in.fix_checked {
        "recorded fix checked, no waiver"
    } else {
        "no replaced write needs a fix check"
    };
    format!(
        "  {} read against {} for absent listing cut {}: the cut's recorded parents equal \
         the held write's parents in order; {fix}",
        inline_human_text(member.short()),
        inline_human_text(stand_in.held.commit.short()),
        inline_human_text(stand_in.listing.commit.short()),
    )
}

/// What carries a recorded member that is neither a parent nor reached by
/// the base ([`carried_by_rewrite_or_twin`]).
enum Carriage {
    /// A rewrite that stands for it, which carries it unnamed.
    Rewrite,
    /// A parent with exactly its tree, which the report names.
    Twin(CommitId),
}

/// What carries the recorded member at `member`, where anything does.
///
/// A rewrite that stands for it ([`Repo::standing_rewrites_of`]) carries it
/// where it is a parent or the base reaches it; a twin, a commit with
/// exactly its tree ([`Repo::same_tree`]), where it is a parent. One
/// reached only through another parent, as under a landing built on it,
/// carries nothing here: the member's lines are read, and a twin under a
/// parent may then excuse the one finding no reading answers
/// ([`excusing_twin`]).
fn carried_by_rewrite_or_twin(
    repo: &Repo,
    member: &CommitId,
    delta: &CompositionDelta<'_>,
) -> anyhow::Result<Option<Carriage>> {
    for rewrite in &repo.standing_rewrites_of(member)? {
        if delta.parents.contains(rewrite) || reaches_any(repo, rewrite, delta)? {
            return Ok(Some(Carriage::Rewrite));
        }
    }
    for parent in delta.parents {
        if repo.same_tree(member, parent)? {
            return Ok(Some(Carriage::Twin(parent.clone())));
        }
    }
    Ok(None)
}

/// The twin that excuses the one finding of `lines`, the reading of the
/// recorded member at `member` against the subject, where it has one.
///
/// A commit with exactly the member's tree under a parent
/// ([`Repo::same_tree_between`]) excuses one finding and no other: the file
/// the member adds that the subject changed, which no reading can answer
/// ([`LostKind::AddedFileChanged`]). That is the recut shape, a member
/// recreated with its tree and then grown. The twin holds the member's tree
/// exactly, so that file is the member's content, and a subject that
/// carries the twin carries it. A member that lacks a line, or whose path
/// is conflicted, is never excused.
fn excusing_twin(
    repo: &Repo,
    (member, lines): (&CommitId, &MemberLines),
    delta: &CompositionDelta<'_>,
) -> anyhow::Result<Option<CommitId>> {
    if lines.reading != Reading::Inconclusive
        || !lines
            .lost
            .iter()
            .filter(|lost| !lost.carried_forward)
            .all(|lost| lost.kind == LostKind::AddedFileChanged)
    {
        return Ok(None);
    }
    Ok(repo.same_tree_between(member, delta.base, delta.parents)?)
}

/// Record what the subject lacks of `fix`, one of the fixes by hand that the
/// series holds, read with `members`, the members of the release being
/// checked, each with its name ([`CompositionDelta::members`]), file by
/// file ([`fix_lacks`]), in `check`: each file that the subject leaves
/// conflicted, of `conflicted`, where `newest`, the newest recorded write,
/// holds that conflict too, as inconclusive
/// ([`CompositionCheck::inconclusive_fixes`]): the conflict came from a
/// recorded write, and the person resolves it in place. Every other file
/// it lacks as dropped ([`CompositionCheck::dropped_fixes`]), refused with
/// the move to the newest write. Each file whose carriage nothing here
/// reads as undecided ([`CompositionCheck::undecided_fixes`]), refused
/// whatever the waivers. Each line of the fix that the subject lacks and a
/// member's own commits change as a lost line of that member, named as the
/// gate names a recorded member by `tips` ([`recorded_member`]): no drop,
/// refused unless `--allow-loss` gives the reason
/// ([`CompositionCheck::lost`]), whatever base the member is built on: a
/// fix by hand is a person's resolution that no member's change records,
/// so the rule that carries a recorded member's line that a member of the
/// release rewrote by its own change ([`read_carried_rewrites`]) does not
/// carry a line of the fix.
fn fix_findings(
    (repo, subject): (&Repo, &mut impl jj::CompositionTree),
    (fix, members): (&AdoptedFix, &[(String, CommitId)]),
    (newest, conflicted): (&CommitId, &[String]),
    (tips, check): (&BookmarkTips, &mut CompositionCheck),
) -> anyhow::Result<()> {
    let lacks = fix_lacks((repo, subject), (fix, members), (newest, conflicted))?;
    for (files, found) in [
        (lacks.lacked, &mut check.dropped_fixes),
        (lacks.open, &mut check.inconclusive_fixes),
    ] {
        if !files.is_empty() {
            found.push(LackedFix {
                name: fix.name.clone(),
                commit: fix.commit.clone(),
                files,
            });
        }
    }
    if !lacks.undecided.is_empty() {
        check.undecided_fixes.push(UndecidedFix {
            name: fix.name.clone(),
            commit: fix.commit.clone(),
            files: lacks.undecided,
        });
    }
    let of = LostFix {
        name: fix.name.clone(),
        commit: fix.commit.clone(),
    };
    for loss in lacks.lost {
        let lines = loss
            .lines
            .into_iter()
            .map(|lost| LostLine {
                lost,
                release: None,
                fix: Some(of.clone()),
            })
            .collect();
        check.add_lost(LostMember {
            member: recorded_member(&loss.commit, tips),
            reference: None,
            supersession: false,
            lines,
            word_step_skipped: Vec::new(),
        });
    }
    Ok(())
}

/// What the cut subject lacks of a fix by hand, file by file
/// ([`fix_lacks`]).
#[derive(Debug, Default)]
struct FixLacks {
    /// The files it does not carry ([`CompositionCheck::dropped_fixes`]).
    lacked: Vec<HeldFile>,
    /// The files it leaves conflicted where the newest recorded write is
    /// conflicted too ([`CompositionCheck::inconclusive_fixes`]).
    open: Vec<HeldFile>,
    /// The files whose carriage nothing here reads
    /// ([`CompositionCheck::undecided_fixes`]).
    undecided: Vec<UndecidedFile>,
    /// The lines of the fix it lacks that members' own commits change, each
    /// with the member charged ([`jj::ReferenceHold::Lost`]).
    lost: Vec<jj::FixLineLoss>,
}

/// What the cut subject makes of the files of `fix`, one of the fixes by
/// hand that the series holds ([`AdoptedFix`]), each judged on its own
/// against its reference ([`HeldFile::reference`]) and `members`, the
/// members of the release being checked, each with its name
/// ([`CompositionDelta::members`]).
///
/// Two fast paths carry a file first, and no order is read there: the
/// adopt's change replays empty onto the subject there
/// ([`HeldFile::replayed`]), so a member that changes other lines of a file
/// whose lines the fix changed leaves the fix there, or, where the
/// reference is a write ([`FixReference::Write`]), the subject holds
/// exactly what the reference holds there, nothing at both included: a
/// later write may change a file of the fix, a later adopt that refines it
/// or an `include` of a member that touches it, and the replay then
/// conflicts, as it does for any other content at a file the fix added.
/// Each member's lines are read by the member-line reading, as for any
/// release ([`jj::Repo::member_lines`]). Then a file that the subject
/// leaves conflicted, of `conflicted`, where `newest`, the newest recorded
/// write, is conflicted there too, is inconclusive ([`FixLacks::open`]),
/// before any order is read. A file with no reference here
/// ([`FixReference::Unread`], [`FixReference::Conflicted`]) is otherwise
/// lacked, as the replay alone holds it. So a subject that holds a file
/// that the fix deleted lacks the fix there.
///
/// Every other file is read by the order rule
/// ([`CutSubject::reference_hold`]): the reference's file counts, not the
/// adopt's own, as later writes may have changed the file beside the fix.
/// The changes there of the members whose tip the reference's history does
/// not hold are applied one at a time to the reference's file, in every
/// order their stacking allows: where the clean orders all give one file,
/// the subject carries it where it holds that file and each line of the
/// fix, so a member that adds a line beside the fix's lines, those of a
/// conflict resolved by hand included, leaves the fix there, and lacks it
/// where it holds another file. A line of the fix, read as a member's own
/// line is, that such a subject lacks is lost where a member's own commits
/// change it ([`FixLacks::lost`]), and the fix lacked where no member's do
/// ([`jj::Repo::cut_reference_hold`]). Where no order
/// is clean, the fix is shown undone, and lacked, only where exactly one
/// member that the reference does not hold changes the file: its change
/// applies cleanly onto a baseline file of the adopt that differs from the
/// adopt's own file and gives the subject's
/// file exactly, and it does not touch the fix's lines, read against that
/// baseline file ([`crate::own_lines::touches_change`]): the fix's lines in
/// the subject are then the baseline's own, reverted whole. Otherwise the
/// cut-specific reader may prove the fix carried by enumerating contextual
/// placements and member orders, after graph evidence proves each member
/// base's origin. Every result must be the subject's exact file. Where no
/// order is clean and
/// neither proof decides the file, where two clean orders give different files,
/// or where more than [`jj::MAX_ORDERED_MEMBERS`] members change it, the file
/// is undecided:
/// the subject may hold the fix, and nothing here reads whether it does.
///
/// Only the subject's own tree counts: the candidate a cut builds, or the
/// commit a record names. A subject with the adopt on its first-parent line
/// carries nothing for it, as its own merge may undo the fix.
fn fix_lacks(
    (repo, subject): (&Repo, &mut impl jj::CompositionTree),
    (fix, members): (&AdoptedFix, &[(String, CommitId)]),
    (newest, conflicted): (&CommitId, &[String]),
) -> anyhow::Result<FixLacks> {
    let uncarried = if fix.files.iter().any(|file| file.replayed) {
        subject.uncarried_resolution_paths(repo, fix.measure.baseline(), &fix.commit)?
    } else {
        Vec::new()
    };
    let mut lacks = FixLacks::default();
    for file in &fix.files {
        if file.replayed && !uncarried.contains(&file.path) {
            continue;
        }
        let reference = match &file.reference {
            FixReference::Write(reference) => {
                if subject.same_path_value(repo, reference, &file.path)? {
                    continue;
                }
                Some(reference)
            }
            FixReference::Unread { .. } | FixReference::Conflicted => None,
        };
        if conflicted.contains(&file.path) && repo.conflicted_at(newest, &file.path)? {
            lacks.open.push(file.clone());
            continue;
        }
        let Some(reference) = reference else {
            lacks.lacked.push(file.clone());
            continue;
        };
        let adopt = (&fix.commit, fix.measure.baseline());
        match subject.reference_hold(repo, (reference, members), (&file.path, adopt))? {
            jj::ReferenceHold::Carried => {}
            jj::ReferenceHold::Lacked => lacks.lacked.push(file.clone()),
            jj::ReferenceHold::Lost(losses) => lacks.lost.extend(losses),
            jj::ReferenceHold::Undecided(why) => {
                let path = file.path.clone();
                lacks.undecided.push(UndecidedFile {
                    path,
                    why,
                    at_cut: None,
                });
            }
        }
    }
    Ok(lacks)
}

/// `commit` as the gate names it ([`recorded_member_name`]).
fn recorded_member(commit: &CommitId, tips: &BookmarkTips) -> RecordedMember {
    RecordedMember {
        commit: commit.clone(),
        name: recorded_member_name(commit, tips),
    }
}

/// Whether the cut's base reaches `commit`.
///
/// A member's ancestry through another parent is not evidence that the
/// subject retained the member's lines. The own-line reading below decides
/// that case, so a landing on a release cannot hide a loss in that release.
fn reaches_any(
    repo: &Repo,
    commit: &CommitId,
    delta: &CompositionDelta<'_>,
) -> anyhow::Result<bool> {
    Ok(repo.is_ancestor(commit, delta.base)?)
}

/// `feat/gamma@a9a6c3e8ad93` when a local bookmark still holds the commit,
/// otherwise the commit alone.
fn recorded_member_name(commit: &CommitId, tips: &BookmarkTips) -> String {
    local_bookmark(commit, tips).map_or_else(
        || commit.short().to_owned(),
        |branch| format!("{branch}@{}", commit.short()),
    )
}

/// A member of the release being checked as an undecided fix by hand names
/// it ([`UndecidedFile::why`]): `feat/gamma` when a local bookmark holds
/// the commit, otherwise the commit alone, short.
fn release_member_name(commit: &CommitId, tips: &BookmarkTips) -> String {
    local_bookmark(commit, tips).unwrap_or_else(|| commit.short().to_owned())
}

/// The first local bookmark that holds `commit`, if one does.
fn local_bookmark(commit: &CommitId, tips: &BookmarkTips) -> Option<String> {
    tips.iter().find_map(|(reference, tip)| match reference {
        BookmarkRef::Local(branch) if tip == commit => Some(branch.to_string()),
        BookmarkRef::Local(_) | BookmarkRef::Remote { .. } => None,
    })
}

#[cfg(test)]
mod cut_tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::*;
    use crate::ledger::{Entry, Kind};
    use crate::release_model::last_recorded_cut;

    fn sample() -> Cut {
        Cut {
            name: "release/2026-07-30".to_owned(),
            parents: vec![CommitId::new("aaaa"), CommitId::new("bbbb")],
            provenance: vec![
                (CommitId::new("aaaa"), "pull/10/head".to_owned()),
                (CommitId::new("bbbb"), "feat/beta".to_owned()),
            ],
        }
    }

    #[test]
    fn the_message_records_where_every_parent_came_from() {
        // The block records where each parent came from, a parent that was
        // never our branch included; `adopt`, `members --verify` and a cut
        // that records a commit read it against the commit's parents.
        let message = sample().message();
        assert!(message.contains("release/2026-07-30"));
        assert!(message.contains("parent aaaa from pull/10/head"));
        assert!(message.contains("parent bbbb from feat/beta"));
    }

    #[test]
    fn a_recorded_branchs_workspace_with_nothing_left_is_identified() {
        let workspaces = vec![
            "default".to_owned(),
            "feat-alpha".to_owned(),
            "feat-beta".to_owned(),
        ];
        let recorded = vec!["feat/alpha".to_owned(), "feat/beta".to_owned()];
        let live = vec!["feat/beta".to_owned()];
        assert_eq!(
            workspaces_to_clean(&workspaces, &recorded, &live),
            vec!["feat-alpha".to_owned()]
        );
    }

    #[test]
    fn a_workspace_knives_never_recorded_or_something_holds_is_never_named() {
        // Naming the default workspace would delete the checkout the operator
        // stands in; naming a held or foreign one, another agent's work.
        let workspaces = vec![
            "default".to_owned(),
            "scratch".to_owned(),
            "release-2026-08-04".to_owned(),
        ];
        let recorded = vec!["default".to_owned(), "release/2026-08-04".to_owned()];
        let live = vec!["release/2026-08-04".to_owned()];
        assert_eq!(
            workspaces_to_clean(&workspaces, &recorded, &live),
            Vec::<String>::new()
        );
    }

    /// A cut event of `subject` recording `created` on `members`, as
    /// `release_cut::cut_event` builds one: its text begins `cut <subject> as`,
    /// and its evidence is the commit, then the members.
    pub(super) fn cut_event(subject: &str, created: &str, members: &[&str]) -> Entry {
        let mut evidence = vec![created.to_owned()];
        evidence.extend(members.iter().map(|sha| (*sha).to_owned()));
        Entry {
            ts: "2026-08-15T00:00:00Z".to_owned(),
            owner: "an-agent".to_owned(),
            email: None,
            subject: Some(subject.to_owned()),
            kind: Kind::Event,
            disposition: None,
            statement: None,
            text: format!(
                "cut {subject} as {} with {} parent(s)",
                crate::ids::short_id(created),
                members.len()
            ),
            evidence,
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
            historical: None,
            inherited_predecessor: None,
        }
    }

    #[test]
    fn the_newest_cut_event_is_the_recorded_composition() {
        // Given: two cut events; the newer one is the composition in hand.
        let entries = vec![
            cut_event("release/2026-08-14", "aaaa", &["1111", "2222", "3333"]),
            cut_event("release/2026-08-15", "bbbb", &["1111", "2222"]),
        ];
        // When/Then: the newest wins, and evidence splits into created + members.
        let recorded = last_recorded_cut(&entries, None).expect("a recorded cut");
        assert_eq!(recorded.commit, CommitId::new("bbbb"));
        assert_eq!(
            recorded.members,
            vec![CommitId::new("1111"), CommitId::new("2222")]
        );
    }

    #[test]
    fn a_note_or_foreign_prose_is_never_a_recorded_cut() {
        // Given: a note whose prose merely resembles a cut event, and an event
        // about something else entirely.
        let mut note = cut_event("release/2026-08-15", "aaaa", &["1111"]);
        note.kind = Kind::Note;
        let mut other = cut_event("feat/alpha", "bbbb", &["2222"]);
        other.text = "synced feat/alpha".to_owned();
        // When/Then: neither reads as a recorded composition.
        assert_eq!(last_recorded_cut(&[note, other], None), None);
    }

    #[test]
    fn a_cut_event_without_member_evidence_is_not_a_baseline() {
        // A cut always records created + members; anything thinner cannot say
        // what the previous composition was and must not pretend to.
        let thin = cut_event("release/2026-08-15", "aaaa", &[]);
        assert_eq!(last_recorded_cut(std::slice::from_ref(&thin), None), None);
        assert_eq!(last_recorded_cut(&[thin], None), None);
    }
}

/// Whether a cut kept at least as many tests as a single contributing branch.
///
/// A total below one branch's own count means the merge dropped that branch's
/// tests, which is silent: everything still compiles and the suite still passes,
/// just with less in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestCountCheck {
    NotConfigured,
    Kept { merged: u32, branch: u32 },
    Dropped { merged: u32, branch: u32 },
}

impl TestCountCheck {
    pub const fn compare(merged: u32, branch: u32) -> Self {
        if merged < branch {
            Self::Dropped { merged, branch }
        } else {
            Self::Kept { merged, branch }
        }
    }

    pub fn render(self) -> String {
        match self {
            Self::NotConfigured => {
                "  test count: not configured for this repo, so not checked".to_owned()
            }
            Self::Kept { merged, branch } => {
                format!("  test count: {merged} merged against {branch} on one branch, kept")
            }
            Self::Dropped { merged, branch } => format!(
                "  test count: {merged} merged is BELOW {branch} on a single branch, \
                 so the cut dropped that branch's tests"
            ),
        }
    }
}

/// Extract a count from a test command's output: the last number it prints.
pub fn parse_test_count(output: &str) -> Option<u32> {
    output
        .split(|c: char| !c.is_ascii_digit())
        .rfind(|piece| !piece.is_empty())
        .and_then(|piece| piece.parse().ok())
}

#[cfg(test)]
mod test_count_tests {
    use super::*;

    #[test]
    fn a_merged_total_below_one_branch_is_a_dropped_suite() {
        // Silent failure: everything compiles, the suite passes, there is just
        // less of it.
        assert_eq!(
            TestCountCheck::compare(40, 55),
            TestCountCheck::Dropped {
                merged: 40,
                branch: 55
            }
        );
        assert!(TestCountCheck::compare(40, 55).render().contains("BELOW"));
    }

    #[test]
    fn an_equal_or_greater_total_is_kept() {
        assert!(matches!(
            TestCountCheck::compare(55, 55),
            TestCountCheck::Kept { .. }
        ));
        assert!(matches!(
            TestCountCheck::compare(90, 55),
            TestCountCheck::Kept { .. }
        ));
    }

    #[test]
    fn an_unconfigured_check_never_renders_as_passed() {
        // Not looking must not read as looking and finding nothing wrong.
        let text = TestCountCheck::NotConfigured.render();
        assert!(text.contains("not checked"));
        assert!(!text.contains("kept"));
    }

    #[test]
    fn a_count_is_read_from_the_last_number_a_runner_prints() {
        assert_eq!(
            parse_test_count("test result: ok. 115 passed; 0 failed"),
            Some(0)
        );
        assert_eq!(parse_test_count("Ran 19 tests"), Some(19));
        assert_eq!(parse_test_count("no numbers here"), None);
    }
}

/// Did the cut keep at least as many tests as one contributing branch?
///
/// Runs the repo's configured test command at the cut and at one parent, in
/// throwaway workspaces. Absent configuration reports "not checked", never
/// "passed": counting tests has no portable form, so the command is per repo.
pub fn check_test_count(fork: &Fork<'_>, cut: &CommitId, parent: &CommitId) -> TestCountCheck {
    let Some(command) = fork.entry.test_count_command.as_deref() else {
        return TestCountCheck::NotConfigured;
    };
    let root = fork.workspace_root();
    let path = &fork.checkout.path;
    let merged = crate::jj::output_at_revision(path, root, cut.as_str(), command)
        .ok()
        .and_then(|out| parse_test_count(&out));
    let single = crate::jj::output_at_revision(path, root, parent.as_str(), command)
        .ok()
        .and_then(|out| parse_test_count(&out));
    match (merged, single) {
        (Some(merged), Some(single)) => TestCountCheck::compare(merged, single),
        _ => TestCountCheck::NotConfigured,
    }
}

/// What a release write resolved itself, what it left conflicted, and what to
/// do about the rest.
///
/// knives writes one resolution itself: the union of `CHANGELOG.md` and
/// `RELEASE_NOTES.md` where every side only inserted its own block
/// ([`crate::changelog_union`]). That resolution is the same every time, so a
/// person writing it by hand adds nothing. Each unioned file is named with the
/// first line of every block, in the order written: the union never
/// renumbers, so two blocks claiming one version read as two such lines, and
/// settling that is a person's. Where the blocks at a place are not plain
/// `### ` lists in a file's one `[Unreleased]` section, the union writes each
/// of them whole, and one line for the file names each `### ` heading that
/// two of them leave in one section, for a person to join.
///
/// Every other conflict stays a person's. Independent branches that each
/// append a config key land in the same regions, so a real cut carries real
/// conflicts: one ten-parent cut had a four-sided conflict in one file and a
/// three-sided one in another. Resolving those correctly is a semantic
/// judgement about the config, which a tool cannot make. Saying exactly where
/// they are, and what shape the resolution takes, is the part a tool can do.
/// An edit reports the same way. It keeps a resolution only where the same
/// conflict comes back, so what is left is the conflict the edit itself
/// brought in, or the plain merge's conflict where it wrote that merge. A
/// resolution by hand is a change knives did not write, and every write over
/// the release refuses until `knives release adopt <release>` records it, so
/// the guidance names that step for `release`.
pub fn conflict_guidance(release: &str, files: &[String], unions: &[jj::UnionedFile]) -> String {
    use crate::ledger::inline_human_text;
    let mut lines = union_guidance(unions);
    if files.is_empty() {
        lines.push(if unions.is_empty() {
            "  no conflicts in this release".to_owned()
        } else {
            "  no other conflicts in this release".to_owned()
        });
        return lines.join("\n");
    }
    lines.push(format!(
        "  {} conflicted file(s) left for a person:",
        files.len()
    ));
    // The paths are jj's, named by the conflict it reports.
    lines.extend(
        files
            .iter()
            .map(|file| format!("    {}", inline_human_text(file))),
    );
    lines.push(
        "  resolve as a union: keep every branch's addition, keep any shared helper \
         defined exactly once, and land each config key in every loader"
            .to_owned(),
    );
    lines.push("  then re-check the parent count and the test count before publishing".to_owned());
    // The release is a name read from the repository, inside a command.
    lines.push(format!(
        "  after resolving them by hand, run `knives release adopt {}` before the next write, \
         which refuses until then",
        crate::ledger::shell_word(release)
    ));
    lines.join("\n")
}

/// The lines of [`conflict_guidance`] that name each release log written as
/// the union of its sides, with each block's first line; none where the
/// write unioned no log.
fn union_guidance(unions: &[jj::UnionedFile]) -> Vec<String> {
    use crate::ledger::inline_human_text;
    let mut lines = Vec::new();
    if !unions.is_empty() {
        lines.push(format!(
            "  {} release log(s) written as the union of their sides, each block named by its \
             first line, in this order:",
            unions.len()
        ));
        // A path read from the tree, and each block's first line as a
        // member's file holds it.
        for union in unions {
            lines.push(format!("    {}", inline_human_text(&union.path)));
            lines.extend(
                union
                    .first_lines
                    .iter()
                    .map(|line| format!("      {}", inline_human_text(line))),
            );
        }
        lines.push(
            "  knives never renumbers: blocks that claim one version stay as each wrote it; \
             renumber by hand and record it with `knives release adopt --why`"
                .to_owned(),
        );
        // A path read from the tree, and each heading as a member's file
        // holds it.
        for union in unions.iter().filter(|union| !union.left_twice.is_empty()) {
            let headings: Vec<String> = union
                .left_twice
                .iter()
                .map(|heading| format!("`{}`", inline_human_text(heading)))
                .collect();
            lines.push(format!(
                "  {}: left {} twice: knives joins only plain `### ` lists in a file's one \
                 [Unreleased] section; join them by hand",
                inline_human_text(&union.path),
                headings.join(", ")
            ));
        }
    }
    lines
}

/// Run the steps of a command that writes the release, then print the
/// repeated `### ` headings of its last write once (README.md, "Release workflow").
///
/// `steps` gets the slot for the command's last write ([`ReportedWrite`]).
/// A step that prints a write's report with its headings takes the write out
/// of the slot. After the steps, whether they end or fail, the write still
/// in the slot prints its headings, and the steps' result is returned as it
/// is.
pub fn with_last_write_headings<T>(
    steps: impl FnOnce(&mut Option<ReportedWrite>) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let mut last = None;
    let finished = steps(&mut last);
    if let Some(last) = &last {
        last.report_headings();
    }
    finished
}

/// What a cut prints about the tree it wrote.
///
/// That tree is `written`'s, written under `release` with `unions` and read
/// through the one opening made after the write ([`ReportedWrite`]): the
/// conflict report ([`conflict_report`]), then a line for each `### `
/// heading that a release log of the tree holds more than once in its one
/// `[Unreleased]` section ([`report_repeated_headings`]). The cut takes its
/// write out of the slot of [`with_last_write_headings`] to print it, so
/// those headings print here and not again.
pub fn written_report(
    written: &ReportedWrite,
    release: &str,
    unions: &[jj::UnionedFile],
) -> String {
    let mut report = conflict_report(release, written.conflicts(), unions);
    for line in written.heading_lines() {
        report.push('\n');
        report.push_str(&line);
    }
    report
}

/// A release a command wrote, read through one opening of the repository as
/// soon as the write is done.
///
/// The opening lists the files its tree leaves conflicted when they are
/// asked for, which the write's own report prints ([`conflict_report`]),
/// and reads its repeated `### ` headings ([`with_last_write_headings`]).
/// Each release write is read through it as soon as it is written; when
/// those headings print is README.md's rule ("Release workflow").
#[derive(Debug)]
pub struct ReportedWrite {
    /// The opening and the commit read through it, or the error that the
    /// opening gave.
    reading: Result<(Repo, CommitId), jj::JjError>,
    /// The files the tree leaves conflicted, listed through the opening
    /// the first time they are asked for, or the error jj gave.
    conflicts: std::cell::OnceCell<Result<Vec<String>, jj::JjError>>,
}

impl ReportedWrite {
    /// Open the repository at `path` once, after the write of `commit`.
    pub fn read(path: &Path, commit: CommitId) -> Self {
        Self {
            reading: Repo::open(path).map(|opened| (opened, commit)),
            conflicts: std::cell::OnceCell::new(),
        }
    }

    /// The write of `commit` read through `opened`, an opening made after
    /// it: a release rebase reads each write it stages so, through the
    /// stage ([`jj::Stage::opened`]), since the head does not hold it yet.
    pub const fn of(opened: Repo, commit: CommitId) -> Self {
        Self {
            reading: Ok((opened, commit)),
            conflicts: std::cell::OnceCell::new(),
        }
    }

    /// The repository as the write left it, or the error its reading gave.
    pub fn opened(&self) -> Result<&Repo, &jj::JjError> {
        self.reading.as_ref().map(|(opened, _)| opened)
    }

    /// The files the tree leaves conflicted, or the error jj gave.
    pub fn conflicts(&self) -> Result<&[String], &jj::JjError> {
        let (opened, commit) = self.reading.as_ref()?;
        self.conflicts
            .get_or_init(|| opened.conflicted_files(commit.as_str()))
            .as_deref()
    }

    /// Print a line for each `### ` heading that a release log of the tree
    /// holds more than once in its one `[Unreleased]` section, read through
    /// the same opening.
    fn report_headings(&self) {
        for line in self.heading_lines() {
            crate::say!("{line}");
        }
    }

    /// The lines [`Self::report_headings`] prints ([`heading_report`]).
    fn heading_lines(&self) -> Vec<String> {
        match &self.reading {
            Ok((opened, commit)) => {
                heading_report(opened.repeated_headings(commit.as_str()).as_deref())
            }
            Err(error) => heading_report(Err(error)),
        }
    }
}

/// The lines a release write prints about the files its tree leaves
/// conflicted.
///
/// They are `conflicts` as jj read them, in [`conflict_guidance`]'s words,
/// or the error jj gave. The error is escaped: it quotes jj, the store and
/// the paths in the tree.
pub fn conflict_report(
    release: &str,
    conflicts: Result<&[String], &jj::JjError>,
    unions: &[jj::UnionedFile],
) -> String {
    match conflicts {
        Ok(files) => conflict_guidance(release, files, unions),
        Err(error) => format!(
            "  could not list conflicts: {}",
            crate::ledger::problem_human_text(&error.to_string())
        ),
    }
}

/// A member that a rebase moved and left conflicted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictedMember {
    /// Its name in the release's description ([`parent_sources`]): its
    /// branch, or its short commit id where no bookmark holds it.
    pub name: String,
    /// The files its rebased tip leaves conflicted.
    pub files: Vec<String>,
}

/// [`conflict_report`] for a write of `knives release rebase`: the rebase's
/// own, or the write of the landed-member drop that follows it.
///
/// After the release's own lines comes one line for each of `members`, the
/// members the rebase moved and left conflicted, with the files of each.
/// `no conflicts in this release`, and its union form, say that nothing is
/// left to resolve. So where a member is conflicted and the release commit
/// is not, the release's line says only that the release commit holds no
/// conflicted file. A member's name and files are read from the repository,
/// so they reach the terminal escaped.
pub fn rebase_conflict_report(
    (repo, release): (&RepoName, &str),
    conflicts: Result<&[String], &jj::JjError>,
    unions: &[jj::UnionedFile],
    members: &[ConflictedMember],
) -> String {
    use crate::ledger::inline_human_text;
    let mut lines = match conflicts {
        Ok([]) if !members.is_empty() => {
            let mut lines = union_guidance(unions);
            lines.push(format!("{repo}: no conflicted file in the release commit"));
            lines
        }
        _ => vec![conflict_report(release, conflicts, unions)],
    };
    for member in members {
        let files: Vec<String> = member
            .files
            .iter()
            .map(|file| inline_human_text(file))
            .collect();
        lines.push(format!(
            "{repo}: member {} holds {} conflicted file(s) after the rebase: {}; resolve them \
             on its branch",
            inline_human_text(&member.name),
            member.files.len(),
            files.join(", ")
        ));
    }
    lines.join("\n")
}

/// Print one line for each `### ` heading that a release log of `commit`'s
/// tree holds more than once in its one `[Unreleased]` section.
///
/// `adopt` and the record of a published composition call it after they
/// recorded that tree ([`jj::repeated_headings`]); a command that writes
/// the release prints the same lines for its last write
/// ([`with_last_write_headings`]). Every release log in the tree is read,
/// changed or not, and whoever placed its lines: a clean merge, a member or
/// a person. A heading that the union's own line names as left twice inside
/// that one `[Unreleased]` section is named here too. knives changes no line
/// for it: a person joins the lists before the release is pushed.
pub fn report_repeated_headings(path: &Path, commit: &CommitId) {
    for line in heading_report(jj::repeated_headings(path, commit.as_str()).as_deref()) {
        crate::say!("{line}");
    }
}

/// The lines [`report_repeated_headings`] prints: those of `repeated` as jj
/// read them ([`repeated_heading_lines`]), or the error jj gave, escaped as
/// [`conflict_report`] escapes it.
fn heading_report(repeated: Result<&[jj::RepeatedHeadings], &jj::JjError>) -> Vec<String> {
    match repeated {
        Ok(repeated) => repeated_heading_lines(repeated),
        Err(error) => vec![format!(
            "  could not read the release logs for repeated headings: {}",
            crate::ledger::problem_human_text(&error.to_string())
        )],
    }
}

/// The lines [`report_repeated_headings`] prints, one for each file and
/// heading. The path is read from the tree and the heading from the file, so
/// each reaches the terminal escaped.
fn repeated_heading_lines(repeated: &[jj::RepeatedHeadings]) -> Vec<String> {
    use crate::ledger::inline_human_text;
    repeated
        .iter()
        .flat_map(|file| {
            file.headings.iter().map(|(heading, count)| {
                let times = if *count == 2 {
                    "twice".to_owned()
                } else {
                    format!("{count} times")
                };
                format!(
                    "  {}: [Unreleased] holds `{}` {times}; knives changed no line for it; join \
                     them by hand before you push",
                    inline_human_text(&file.path),
                    inline_human_text(heading)
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod consumer_scope_tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::*;

    #[test]
    fn a_siblings_pin_does_not_answer_this_repos_question() {
        // These forks cut releases on one dated scheme, so the same release name exists
        // in several of them. Unscoped, a sibling's pin was attributed to this repo,
        // which reads as "pinned at the newest cut" when this repo is not pinned at all.
        let _environment = crate::config::test_support::environment_lock();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("uv.lock"),
            "source = { git = \"https://forge.invalid/org/sandbox-runner.git?rev=release/2026-07-20\" }\n\
             source = { git = \"https://forge.invalid/org/sandbox-tools.git?rev=release/2026-07-28.2\" }\n",
        )
        .unwrap();

        let ours = scan_consumer_for(dir.path(), Some("sandbox-runner"), &ReleaseScheme::Dated);
        assert_eq!(ours.pins.len(), 1, "only our own pin: {:?}", ours.pins);
        assert_eq!(ours.pins[0].reference, "release/2026-07-20");
        assert_eq!(
            ours.notes,
            vec![format!(
                "{}: not a repository; pins read from the working copy",
                dir.path().display()
            )]
        );
        assert_eq!(ours.problems, Vec::<String>::new());

        let unscoped = scan_consumer_for(dir.path(), None, &ReleaseScheme::Dated);
        assert_eq!(unscoped.pins.len(), 2, "without a slug, every pin is kept");
    }

    #[test]
    fn consumer_notes_render_with_the_alert_prefix() {
        let plan = Plan {
            notes: vec!["consumer checkout is 1 commit behind its origin/main".to_owned()],
            ..Plan::default()
        };

        assert_eq!(
            render(&plan),
            "! consumer checkout is 1 commit behind its origin/main"
        );
    }
}

#[cfg(test)]
mod conflict_tests {
    use super::*;

    #[test]
    fn a_clean_cut_says_so_rather_than_staying_silent() {
        assert!(conflict_guidance("release/2026-08-30", &[], &[]).contains("no conflicts"));
    }

    #[test]
    fn a_conflict_left_for_a_person_names_the_adopt_that_records_its_resolution() {
        // Given: a release write that left one file conflicted.
        // When: its guidance is rendered.
        let rendered = conflict_guidance("release/2026-08-30", &["shared.txt".to_owned()], &[]);
        // Then: it says to adopt the release by name once the file is
        // resolved by hand, before the next write.
        assert!(
            rendered.contains(
                "  after resolving them by hand, run `knives release adopt release/2026-08-30` \
                 before the next write, which refuses until then"
            ),
            "{rendered}"
        );
    }

    #[test]
    fn a_heading_left_twice_is_named_with_its_file_and_escaped() {
        // Given: a release log that a write unioned whole, which leaves in two
        // blocks of one section a heading with a control character, and a
        // release log whose lists the write joined.
        let left = jj::UnionedFile {
            path: "CHANGELOG.md".to_owned(),
            first_lines: vec!["### Fixed\u{1b}[2J".to_owned(); 2],
            left_twice: vec!["### Fixed\u{1b}[2J".to_owned()],
        };
        let joined = jj::UnionedFile {
            path: "RELEASE_NOTES.md".to_owned(),
            first_lines: vec!["### Fixed".to_owned()],
            left_twice: Vec::new(),
        };

        // When: its guidance is rendered.
        let rendered = conflict_guidance("release/2026-08-30", &[], &[left, joined]);

        // Then: one line names the first file and its heading, escaped, and
        // no line names the joined file so.
        assert!(
            rendered.contains(
                "\n  CHANGELOG.md: left `### Fixed\u{fffd}[2J` twice: knives joins only plain \
                 `### ` lists in a file's one [Unreleased] section; join them by hand\n"
            ),
            "{rendered}"
        );
        assert!(!rendered.contains('\u{1b}'), "{rendered}");
        assert_eq!(rendered.matches(" twice: ").count(), 1, "{rendered}");
    }

    #[test]
    fn a_repeated_heading_is_named_once_for_each_file_and_heading_escaped() {
        // Given: a changelog whose `[Unreleased]` section holds `### Added`
        // twice and a heading with a control character three times, and
        // release notes that hold `### Fixed` twice.
        let repeated = [
            jj::RepeatedHeadings {
                path: "CHANGELOG.md".to_owned(),
                headings: vec![
                    ("### Added".to_owned(), 2),
                    ("### Fixed\u{1b}[2J".to_owned(), 3),
                ],
            },
            jj::RepeatedHeadings {
                path: "docs/RELEASE_NOTES.md".to_owned(),
                headings: vec![("### Fixed".to_owned(), 2)],
            },
        ];

        // When: its lines are rendered.
        let lines = repeated_heading_lines(&repeated);

        // Then: one line names each file and heading, with how many times,
        // escaped.
        assert_eq!(
            lines,
            [
                "  CHANGELOG.md: [Unreleased] holds `### Added` twice; knives changed no line for \
                 it; join them by hand before you push",
                "  CHANGELOG.md: [Unreleased] holds `### Fixed\u{fffd}[2J` 3 times; knives changed \
                 no line for it; join them by hand before you push",
                "  docs/RELEASE_NOTES.md: [Unreleased] holds `### Fixed` twice; knives changed no \
                 line for it; join them by hand before you push",
            ]
        );
    }

    #[test]
    fn a_jj_error_in_the_conflict_report_reaches_the_terminal_escaped() {
        // Given: an error jj gave, whose text holds an escape sequence and a
        // bell, as the store's text or a path in the tree may.
        let error = jj::JjError::Revision {
            revision: "release/2026-08-30".to_owned(),
            detail: "no such commit\u{1b}[2J\u{7}".to_owned(),
        };

        // When: the conflict report and the repeated-heading lines name it.
        let conflicts = conflict_report("release/2026-08-30", Err(&error), &[]);
        let headings = heading_report(Err(&error));

        // Then: each names the error with its control characters escaped.
        let shown =
            "could not resolve revision `release/2026-08-30`: no such commit\u{fffd}[2J\u{fffd}";
        assert_eq!(conflicts, format!("  could not list conflicts: {shown}"));
        assert_eq!(
            headings,
            [format!(
                "  could not read the release logs for repeated headings: {shown}"
            )]
        );
    }

    #[test]
    fn a_rebase_with_no_conflicted_member_reports_as_every_write_does() {
        // Given: a rebased release commit, clean or conflicted, and no
        // conflicted member.
        let repo = RepoName::new("demo");
        let files = ["shared.txt".to_owned()];
        for conflicts in [&[][..], &files[..]] {
            // When: the rebase's report is rendered.
            let rendered =
                rebase_conflict_report((&repo, "release/2026-08-30"), Ok(conflicts), &[], &[]);

            // Then: it is the conflict report of any other write.
            assert_eq!(
                rendered,
                conflict_report("release/2026-08-30", Ok(conflicts), &[])
            );
        }
    }

    #[test]
    fn a_conflicted_member_is_named_and_the_release_no_longer_says_no_conflicts() {
        // Given: a clean release commit, one release log unioned, and one
        // moved member whose name and file hold control characters.
        let repo = RepoName::new("demo");
        let union = jj::UnionedFile {
            path: "CHANGELOG.md".to_owned(),
            first_lines: vec!["### Fixed".to_owned()],
            left_twice: Vec::new(),
        };
        let member = ConflictedMember {
            name: "feat/d\u{1b}[2J".to_owned(),
            files: vec!["f".to_owned(), "a\u{7}b".to_owned()],
        };

        // When: the rebase's report is rendered, with and without the union.
        let plain = rebase_conflict_report(
            (&repo, "release/2026-08-30"),
            Ok(&[]),
            &[],
            std::slice::from_ref(&member),
        );
        let unioned = rebase_conflict_report(
            (&repo, "release/2026-08-30"),
            Ok(&[]),
            std::slice::from_ref(&union),
            &[member],
        );

        // Then: the release's line says only that its commit holds no
        // conflicted file, and the member's line names it and its files,
        // escaped.
        let member_line = "demo: member feat/d\u{fffd}[2J holds 2 conflicted file(s) after the \
                           rebase: f, a\u{fffd}b; resolve them on its branch";
        assert_eq!(
            plain,
            format!("demo: no conflicted file in the release commit\n{member_line}")
        );
        assert!(
            unioned.starts_with("  1 release log(s) written as the union of their sides"),
            "{unioned}"
        );
        assert!(
            unioned.ends_with(&format!(
                "\ndemo: no conflicted file in the release commit\n{member_line}"
            )),
            "{unioned}"
        );
        assert!(!unioned.contains("conflicts in this release"), "{unioned}");
    }
}

#[cfg(test)]
mod members_tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]

    use super::cut_tests::cut_event;
    use super::*;
    use crate::config::test_support::run_jj;

    fn row(commit: &str, held_by: &[&str], advanced: &[&str], base_parent: bool) -> MemberRow {
        MemberRow {
            commit: CommitId::new(commit),
            held_by: held_by.iter().map(ToString::to_string).collect(),
            advanced: advanced.iter().map(ToString::to_string).collect(),
            base_parent,
            carrier: false,
        }
    }

    fn report(audit: Option<CutAudit>) -> MembersReport {
        MembersReport {
            repo: "demo".to_owned(),
            release: "release/2026-08-30".to_owned(),
            commit: CommitId::new("rrrrrrrrrrrrrrrr"),
            parent_count: 4,
            members: vec![
                row("aaaaaaaaaaaaaaaa", &["feat/alpha"], &[], false),
                row(
                    "bbbbbbbbbbbbbbbb",
                    &[],
                    &["feat/beta advanced to cccccccccccc"],
                    false,
                ),
                row("dddddddddddddddd", &[], &[], false),
                row("eeeeeeeeeeeeeeee", &["main@upstream"], &[], true),
            ],
            audit,
            false_parent_lines: Vec::new(),
            notes: Vec::new(),
            problems: Vec::new(),
        }
    }

    #[test]
    fn members_render_holders_advances_bare_bases_and_audit_buckets() {
        let audit = CutAudit {
            carried: vec!["feat/alpha@aaaaaaaaaaaa".to_owned()],
            missing: vec!["dddddddddddd".to_owned()],
            unexplained: vec!["Cargo.lock".to_owned()],
            inconclusive: Vec::new(),
            members: Vec::new(),
            unresolved: Vec::new(),
            unread: Vec::new(),
            stand_ins: Vec::new(),
            supersessions: super::SupersessionEvidence::default(),
            references: Vec::new(),
        };

        let rendered = render_members(&report(Some(audit)));
        assert_eq!(
            rendered,
            concat!(
                "release/2026-08-30 @ rrrrrrrrrrrr — 4 parents\n",
                "- aaaaaaaaaaaa feat/alpha\n",
                "- bbbbbbbbbbbb feat/beta advanced to cccccccccccc\n",
                "- dddddddddddd bare commit — nothing holds it\n",
                "- eeeeeeeeeeee main@upstream (base parent)\n",
                "  feat/alpha@aaaaaaaaaaaa: carried from the previous release, which lacked the same lines\n",
                "  feat/beta@bbbbbbbbbbbb: carried (replay empty)\n",
                "  !! dddddddddddd: the cut tree is missing or diverges from the member's content\n",
                "  !! Cargo.lock: changed between the previous release and this cut with no member or trunk explaining it"
            )
        );
        // And: nothing in it calls an unmeasured divergence a recorded
        // resolution carried forward.
        assert!(!rendered.contains("carried forward"), "{rendered}");
        assert!(!rendered.contains("recorded resolution"), "{rendered}");
    }

    #[test]
    fn a_carried_row_names_how_the_release_in_hand_stands() {
        // Given: a member whose divergence the release held against already
        // has.
        let member = "feat/alpha@aaaaaaaaaaaa";

        // When/Then: held against a recorded write, the row says the release
        // in hand is one; against an unchecked one, that it is unrecorded;
        // against a release the ledger records no write of, that nothing
        // measured the divergence, so a person checks it by hand.
        assert_eq!(
            carried_row(member, CarriedFrom::Recorded),
            "  feat/alpha@aaaaaaaaaaaa: diverges where the release in hand (a recorded write) \
             already does; carried forward"
        );
        assert_eq!(
            carried_row(member, CarriedFrom::Unchecked),
            "  feat/alpha@aaaaaaaaaaaa: diverges where the unrecorded in-hand release already \
             does; record it with `knives release adopt` and cut again"
        );
        let unledgered = carried_row(member, CarriedFrom::Unledgered);
        assert_eq!(
            unledgered,
            "  feat/alpha@aaaaaaaaaaaa: the ledger records no write of the release in hand, so \
             nothing measured its divergence from this member; check that divergence by hand"
        );
        // And: it has neither the carried rows' `diverges where` shape nor
        // their `carried forward`, says nothing is a recorded resolution, and
        // names no `adopt`, which refuses a release with no recorded write.
        assert!(!unledgered.contains("diverges where"), "{unledgered}");
        assert!(!unledgered.contains("carried forward"), "{unledgered}");
        assert!(!unledgered.contains("recorded resolution"), "{unledgered}");
        assert!(!unledgered.contains("adopt"), "{unledgered}");
    }

    #[test]
    fn members_report_serializes_the_jj_parent_count() {
        let serialized = serde_json::to_value(report(None)).expect("report serializes");

        assert_eq!(serialized["parent_count"], serde_json::json!(4));
        assert!(serialized.get("audit").is_none());
        assert_eq!(serialized["false_parent_lines"], serde_json::json!([]));
    }

    #[test]
    fn audit_labels_keep_two_parents_advanced_by_one_branch_distinct() {
        let report = MembersReport {
            repo: "demo".to_owned(),
            release: "release/2026-08-30".to_owned(),
            commit: CommitId::new("rrrrrrrrrrrrrrrr"),
            parent_count: 2,
            members: vec![
                row(
                    "aaaaaaaaaaaaaaaa",
                    &[],
                    &["feat/shared advanced to ssssssssssss"],
                    false,
                ),
                row(
                    "bbbbbbbbbbbbbbbb",
                    &[],
                    &["feat/shared advanced to ssssssssssss"],
                    false,
                ),
            ],
            audit: Some(CutAudit {
                missing: vec!["feat/shared@aaaaaaaaaaaa".to_owned()],
                unexplained: Vec::new(),
                inconclusive: Vec::new(),
                carried: Vec::new(),
                members: Vec::new(),
                unresolved: Vec::new(),
                unread: Vec::new(),
                stand_ins: Vec::new(),
                supersessions: super::SupersessionEvidence::default(),
                references: Vec::new(),
            }),
            false_parent_lines: Vec::new(),
            notes: Vec::new(),
            problems: Vec::new(),
        };

        let rendered = render_members(&report);
        assert!(rendered.contains(
            "!! feat/shared@aaaaaaaaaaaa: the cut tree is missing or diverges from the member's content"
        ));
        assert!(rendered.contains("feat/shared@bbbbbbbbbbbb: carried (replay empty)"));
    }

    #[test]
    fn members_render_holders_and_advances_together() {
        let report = MembersReport {
            repo: "demo".to_owned(),
            release: "release/2026-08-30".to_owned(),
            commit: CommitId::new("rrrrrrrrrrrrrrrr"),
            parent_count: 1,
            members: vec![row(
                "aaaaaaaaaaaaaaaa",
                &["keep/alpha"],
                &["feat/alpha advanced to bbbbbbbbbbbb"],
                false,
            )],
            audit: None,
            false_parent_lines: Vec::new(),
            notes: Vec::new(),
            problems: Vec::new(),
        };

        assert!(
            render_members(&report)
                .contains("- aaaaaaaaaaaa keep/alpha, feat/alpha advanced to bbbbbbbbbbbb")
        );
    }

    #[test]
    fn member_parent_count_ignores_parent_shaped_commit_message_prose() {
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test repository");
        let repository = directory.path().join("repo");
        let repository_text = repository.display().to_string();
        run_jj(directory.path(), &["git", "init", &repository_text]);

        run_jj(&repository, &["new", "-r", "root()", "-m", "member alpha"]);
        run_jj(
            &repository,
            &["bookmark", "create", "feat/alpha", "-r", "@"],
        );
        run_jj(&repository, &["new", "-r", "root()", "-m", "member beta"]);
        run_jj(&repository, &["bookmark", "create", "feat/beta", "-r", "@"]);
        run_jj(
            &repository,
            &[
                "new",
                "-r",
                "feat/alpha",
                "-r",
                "feat/beta",
                "-m",
                "release: release/2026-08-30\n\n^parent prose-one\n^parent prose-two\n^parent prose-three",
            ],
        );
        run_jj(
            &repository,
            &["bookmark", "create", "release/2026-08-30", "-r", "@"],
        );

        let entry = RepoEntry::new("upstream", "origin");
        let fork = Fork::at("demo", &entry, &repository);
        let opened = Repo::open(&repository).expect("open test repository");
        let members = gather_members(&opened, &fork, "release/2026-08-30", (&[], false))
            .expect("gather members");

        assert_eq!(members.parent_count, 2);
    }

    #[test]
    fn a_release_bookmark_does_not_make_a_bare_parent_advanced() {
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test repository");
        let repository = directory.path().join("repo");
        let repository_text = repository.display().to_string();
        run_jj(directory.path(), &["git", "init", &repository_text]);
        run_jj(&repository, &["new", "-r", "root()", "-m", "bare parent"]);
        run_jj(&repository, &["new", "-r", "@", "-m", "release"]);
        run_jj(
            &repository,
            &["bookmark", "create", "release/2026-08-30", "-r", "@"],
        );

        let entry = RepoEntry::new("upstream", "origin");
        let fork = Fork::at("demo", &entry, &repository);
        let opened = Repo::open(&repository).expect("open test repository");
        let members = gather_members(&opened, &fork, "release/2026-08-30", (&[], false))
            .expect("gather members");

        assert_eq!(members.members.len(), 1);
        assert_eq!(members.members[0].held_by, Vec::<String>::new());
        assert_eq!(members.members[0].advanced, Vec::<String>::new());
        assert!(render_members(&members).contains("bare commit — nothing holds it"));
    }

    #[test]
    fn a_release_in_hand_is_recorded_by_its_tree_unrecorded_unmatched_or_has_no_record() {
        // Given: a release commit knives recorded on one member, the same
        // commit reworded (a metadata rewrite), a new commit on that member
        // holding exactly the recorded tree, and then the release's tree
        // edited by hand, which keeps the change id and moves the bookmark.
        let _environment = crate::config::test_support::environment_lock();
        let directory = tempfile::tempdir().expect("create test repository");
        let repository = directory.path().join("repo");
        let repository_text = repository.display().to_string();
        let name = "release/2026-08-30";
        let at = |repository: &Path, revision: &str| {
            Repo::open(repository)
                .expect("open test repository")
                .resolve_commit(revision)
                .expect("resolve a fixture commit")
        };
        run_jj(directory.path(), &["git", "init", &repository_text]);
        run_jj(&repository, &["new", "-r", "root()", "-m", "member"]);
        std::fs::write(repository.join("member.txt"), "member\n").expect("write the member");
        run_jj(
            &repository,
            &["bookmark", "create", "feat/member", "-r", "@"],
        );
        run_jj(&repository, &["new", "-r", "feat/member", "-m", "release"]);
        run_jj(&repository, &["bookmark", "create", name, "-r", "@"]);
        let (member, written) = (at(&repository, "feat/member"), at(&repository, name));
        run_jj(
            &repository,
            &["new", "-r", "feat/member", "-m", "the same tree"],
        );
        run_jj(&repository, &["bookmark", "create", "same-tree", "-r", "@"]);
        let same_tree = at(&repository, "same-tree");
        run_jj(
            &repository,
            &["describe", "-r", name, "-m", "release, reworded"],
        );
        let reworded = at(&repository, name);
        run_jj(&repository, &["edit", name]);
        std::fs::write(repository.join("resolved.txt"), "by hand\n").expect("edit by hand");
        run_jj(&repository, &["new"]);
        let edited = at(&repository, name);
        let opened = Repo::open(&repository).expect("open test repository");
        let ledger = [cut_event(name, written.as_str(), &[member.as_str()])];
        let standing = |ledger: &[Entry], commit: &CommitId| {
            let writes = EarlierWrites::read(&opened, name, ledger, None).expect("read writes");
            in_hand_write(&InHand {
                repo: &opened,
                ledger,
                name,
                commit,
                writes: &writes,
                published: None,
            })
            .expect("read the standing")
        };
        let recorded_cut = |commit: &CommitId| RecordedWrite {
            kind: crate::release_model::RecordedWriteKind::Cut,
            commit: commit.clone(),
        };

        // When/Then: the recorded write, its reworded copy, and a commit
        // holding its tree on its member are recorded.
        assert_eq!(standing(&ledger, &written), InHandWrite::Recorded);
        assert_eq!(standing(&ledger, &reworded), InHandWrite::Recorded);
        assert_eq!(standing(&ledger, &same_tree), InHandWrite::Recorded);
        // And: the hand edit is unrecorded, measured against the write.
        assert_eq!(
            standing(&ledger, &edited),
            InHandWrite::Unrecorded {
                write: recorded_cut(&written),
            }
        );
        // And: a matched write this repository does not hold leaves the edit
        // unchecked, the write absent.
        let absent = CommitId::new("f".repeat(40));
        let elsewhere = [cut_event(name, absent.as_str(), &[member.as_str()])];
        assert_eq!(
            standing(&elsewhere, &edited),
            InHandWrite::Unchecked(Unchecked::WriteAbsent(recorded_cut(&absent)))
        );
        // And: a write recorded on other members matches nothing, which is
        // unchecked too.
        let other = [cut_event(name, absent.as_str(), &[absent.as_str()])];
        assert_eq!(
            standing(&other, &edited),
            InHandWrite::Unchecked(Unchecked::NoMatch(NoMatch::Members))
        );
        // And: a name the ledger records no write of has no record.
        assert_eq!(standing(&[], &edited), InHandWrite::NoRecord);
    }
}
