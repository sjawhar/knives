//! Spec R11: an edit of a release (`include`, `drop` or `advance`), built
//! in a scratch transaction by R11's rule ([`edit_candidate`],
//! [`ruled_tree`]), and R11's check of that candidate before anything is
//! written ([`EditCandidate::lost_lines`]).
//!
//! The edit is reached through [`edit_candidate`] and
//! [`super::duplicated_release`]. The module also supplies [`materialized`]
//! for member-line reads against conflict sides. It stays in [`super`],
//! the one module that opens a repository.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::Path;

use jj_lib::backend::{BackendError, CommitId as JjCommitId, MergedTreeValue, TreeValue};
use jj_lib::conflict_labels::ConflictLabels;
use jj_lib::conflicts::{
    ConflictMarkerStyle, ConflictMaterializeOptions, MaterializedFileConflictValue,
    MaterializedTreeValue, choose_materialized_conflict_marker_len, extract_as_single_hunk,
    materialize_merge_result_to_bytes, materialize_tree_value,
};
use jj_lib::diff::{CompareBytesExactly, ContentDiff, DiffHunkKind, find_line_ranges};
use jj_lib::files::{MergeOptions, MergeResult, merge_hunks};
use jj_lib::matchers::{EverythingMatcher, PrefixMatcher};
use jj_lib::merge::Merge;
use jj_lib::merge_contributions::{
    ConflictRegion, MemberToken, MergeContributions, PathContributions, RegionContent, RegionSide,
    Split,
};
use jj_lib::merged_tree::MergedTree;
use jj_lib::merged_tree_builder::MergedTreeBuilder;
use jj_lib::repo::Repo as _;
use jj_lib::repo_path::{RepoPath, RepoPathBuf};
use jj_lib::rewrite::{merge_commit_trees, merge_commit_trees_with_contributions};
use jj_lib::transaction::Transaction;

use super::{
    BuiltRelease, JjError, PlainMergedFile, ReleaseWrite, ReleaseWritten, Repo, Stage, UnionedFile,
    WriteFacts, Writing, block_on, collect_stream, commit_id, duplicated_from, finished_release,
    own_value, regular_file_content, regular_files, resolved_parents, store_error, stored_value,
    validate_parents,
};
use crate::changelog_union;
use crate::ids::CommitId;
use crate::own_lines::{self, Lost, SkippedRange};

/// A member's own change: each path where the trees of its base by spec R6
/// and its tip differ, with the two values there.
type ChangeValues = BTreeMap<RepoPathBuf, (MergedTreeValue, MergedTreeValue)>;

impl Repo {
    /// Each path where the trees of `base` and `tip` differ, read with no
    /// copy records, with the values there: a member's own change, as
    /// [`Self::member_lines`] reads it.
    fn change_values(&self, (base, tip): (&CommitId, &CommitId)) -> Result<ChangeValues, JjError> {
        let base_tree = self.commit(base.as_str())?.tree();
        let tip_tree = self.commit(tip.as_str())?.tree();
        let mut change = BTreeMap::new();
        for entry in collect_stream(base_tree.diff(&tip_tree, &EverythingMatcher)) {
            let values = entry.values.map_err(|error| store_error(&error))?;
            change.insert(entry.path, (values.before, values.after));
        }
        Ok(change)
    }

    /// Each line of the change `tip` makes from `base` at `path`
    /// ([`own_lines::change_lines`]).
    fn change_lines_at(
        &self,
        path: &RepoPath,
        (base, tip): (&CommitId, &CommitId),
    ) -> Result<Vec<Lost>, JjError> {
        let store = self.repo.store();
        let value_at = |commit: &CommitId| -> Result<own_lines::Value, JjError> {
            let tree = self.commit(commit.as_str())?.tree();
            let value = block_on(tree.path_value(path)).map_err(|error| store_error(&error))?;
            own_value(store, path, &value)
        };
        Ok(own_lines::change_lines(
            path.as_internal_file_string(),
            &value_at(base)?,
            &value_at(tip)?,
        ))
    }
}

/// An uncommitted release edit checked before anything is written.
///
/// The scratch transaction lets spec R11 check `include`, `drop` and `advance`
/// candidates with [`EditCandidate::lost_lines`].
///
/// The candidate is [`super::write_release`]'s commit written by spec R11's
/// rule ([`ruled_tree`]). A `CHANGELOG.md` or `RELEASE_NOTES.md` whose
/// conflict the release-log union joins keeps what the duplicate writes
/// there. So does a file whose every conflict hunk the release still leaves
/// open, with the sides it had. Any other file whose conflict the release
/// resolved keeps that resolution where the plain merge of the new parents
/// leaves the same conflict there, region by region, with the same text or
/// deletions that two or more members contribute to each side
/// ([`RuleTrees::ruled`]). Elsewhere it is written as that
/// plain merge, and the edit names the file where that changed it
/// ([`EditCandidate::stage`]). Then the release-log union runs, as on
/// every write.
/// [`EditCandidate::stage`] rebuilds it with the user's signing settings,
/// refuses if the rebuilt tree differs from the checked one, and stores an
/// unpublished operation. [`super::Staged::land`] makes it visible only after
/// publication and the second pass's checks. A candidate that is
/// dropped writes nothing: the operation log and every bookmark stay as they
/// were.
pub struct EditCandidate<'w> {
    repo: Repo,
    tx: Transaction,
    write: &'w ReleaseWrite<'w>,
    /// The write's source, the release in hand, which [`edit_candidate`]
    /// checked the write names.
    source: &'w CommitId,
    /// What the edit's record says of its parents.
    record: EditRecord<'w>,
    /// What the scratch transaction holds.
    built: BuiltEdit,
}

impl std::fmt::Debug for EditCandidate<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EditCandidate")
            .field("write", self.write)
            .field("commit", self.built.written.id())
            .finish_non_exhaustive()
    }
}

/// Build an edit's `write` in a scratch transaction, for spec R11's check
/// ([`EditCandidate`]), with what the edit's `record` says of its parents.
///
/// The reading replays ([`Repo::open_to_replay`]): the candidate and every
/// commit and tree its check builds go to the scratch store, so the
/// repository gains none of them and no `refs/jj/keep/` ref for them.
///
/// An edit duplicates the release in hand, so the write must name its
/// source: one that names none is refused before anything is built, as an
/// empty or repeated parent set is.
pub fn edit_candidate<'w>(
    repo: &Path,
    write: &'w ReleaseWrite<'w>,
    record: EditRecord<'w>,
) -> Result<EditCandidate<'w>, JjError> {
    validate_parents(write.source, write.parents)?;
    let Some(source) = write.source else {
        return Err(JjError::Revision {
            revision: "a fresh merge".to_owned(),
            detail: "an edit duplicates the release in hand, and this write names none".to_owned(),
        });
    };
    let repo = Repo::open_to_replay(repo)?;
    let mut tx = repo.repo.start_transaction();
    let built = built_edit(&repo, &mut tx, write, (source, record))?;
    Ok(EditCandidate {
        repo,
        tx,
        write,
        source,
        record,
        built,
    })
}

/// A remaining member of an edited release, as spec R11's check reads it
/// ([`EditCandidate::lost_lines`]).
#[derive(Debug, Clone)]
pub struct EditMember<'a> {
    /// How the report names the member.
    pub label: &'a str,
    /// Its own change: from its base by spec R6 to its tip, the base read
    /// from the release in hand's other parents where the trunk holds the
    /// member on its first-parent line.
    pub change: (CommitId, CommitId),
    /// What of that change this edit brings into the release.
    pub brought: Brought,
}

/// What of a member's change an edit brings into the release (spec R11's
/// second condition).
#[derive(Debug, Clone)]
pub enum Brought {
    /// Nothing: the release in hand holds the member at this tip.
    Nothing,
    /// Every line: an included member.
    Whole,
    /// The lines that its change has more often than the change of its old
    /// tip, from that tip's base (the first id) to that tip (the second),
    /// compared by path, kind and text: an advanced member.
    Since(CommitId, CommitId),
}

/// The lines of one member's change that an edit loses at one path, as
/// spec R11's check counts them ([`EditCandidate::lost_lines`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditLoss {
    /// The repository-internal path, `/`-separated.
    pub path: String,
    /// The member, as the report names it ([`EditMember::label`]).
    pub label: String,
    /// Each line counted.
    pub lost: Vec<Lost>,
    /// Each range at the path that the word step did not follow.
    pub word_step_skipped: Vec<SkippedRange>,
}

impl EditCandidate<'_> {
    /// The scratch candidate's checked parents, tree and message.
    pub fn facts(&self) -> WriteFacts {
        WriteFacts::of(&self.built.written)
    }

    /// The release logs this candidate unioned; the event compares these again.
    pub fn unions(&self) -> &[UnionedFile] {
        &self.built.unions
    }

    /// The files R11 wrote as the new parents' plain merge.
    pub fn plain_merged(&self) -> &[PlainMergedFile] {
        &self.built.plain_merged
    }

    /// Spec R11's check of the candidate: each line of a remaining member's
    /// change that the edit loses, by path, then by member in `members`'
    /// order.
    ///
    /// The paths read are each path where the candidate differs from the
    /// release in hand, and each path that the change of an included or
    /// advanced member touches. Each member whose own change touches such a
    /// path is read there in three versions: the candidate, the release in
    /// hand and the plain merge of the new parents, each with its conflicts
    /// written out in jj's snapshot style ([`placing`],
    /// [`own_lines::place`]). A line counts where all three conditions hold
    /// ([`counted_lines`]).
    pub fn lost_lines(&self, members: &[EditMember<'_>]) -> Result<Vec<EditLoss>, JjError> {
        let (release, candidate) = (self.built.source.tree(), self.built.written.tree());
        let mut paths = BTreeSet::new();
        for entry in collect_stream(release.diff(&candidate, &EverythingMatcher)) {
            entry.values.map_err(|error| store_error(&error))?;
            paths.insert(entry.path);
        }
        let mut changes = Vec::with_capacity(members.len());
        for member in members {
            let (base, tip) = &member.change;
            let change = self.repo.change_values((base, tip))?;
            if !matches!(member.brought, Brought::Nothing) {
                paths.extend(change.keys().cloned());
            }
            changes.push(change);
        }
        let mut losses = Vec::new();
        for path in &paths {
            let mut versions = PathVersions::new(&release, &candidate);
            for (member, change) in members.iter().zip(&changes) {
                let Some(values) = change.get(path) else {
                    continue;
                };
                losses.extend(self.lost_at((path, values), member, &mut versions)?);
            }
        }
        Ok(losses)
    }

    /// The lines of `member`'s change at `path`, from its base's value to
    /// its tip's, that the edit loses ([`Self::lost_lines`]); `None`
    /// where it loses none. `versions` keeps what this path holds in each
    /// version once a member at the path read it.
    fn lost_at(
        &self,
        (path, (before, after)): (&RepoPath, &(MergedTreeValue, MergedTreeValue)),
        member: &EditMember<'_>,
        versions: &mut PathVersions<'_>,
    ) -> Result<Option<EditLoss>, JjError> {
        let store = self.repo.repo.store();
        let value_at = |tree: &MergedTree| {
            block_on(tree.path_value(path)).map_err(|error| store_error(&error))
        };
        let in_candidate = read_once(&mut versions.in_candidate, || {
            value_at(versions.candidate_tree)
        })?;
        if after.is_resolved() && in_candidate == after {
            return Ok(None);
        }
        let name = path.as_internal_file_string();
        let (fork, tip) = (
            own_value(store, path, before)?,
            own_value(store, path, after)?,
        );
        let read = |version: &own_lines::Version| own_lines::place(name, (&fork, &tip), version);
        let candidate = read_once(&mut versions.candidate, || {
            placing(store, path, in_candidate.clone())
        })?;
        let own_lines::Placed::Lines {
            lost,
            word_step_skipped,
        } = read(candidate)
        else {
            return Ok(None);
        };
        if lost.iter().all(|line| line.at_conflict) {
            return Ok(None);
        }
        let release = read(read_once(&mut versions.release, || {
            placing(store, path, value_at(versions.release_tree)?)
        })?);
        let plain = read(read_once(&mut versions.plain, || {
            placing(store, path, value_at(&self.built.plain)?)
        })?);
        let brought = match &member.brought {
            Brought::Nothing => BroughtLines::Nothing,
            Brought::Whole => BroughtLines::Whole,
            Brought::Since(old_base, old_tip) => BroughtLines::Since {
                old: self.repo.change_lines_at(path, (old_base, old_tip))?,
                new: own_lines::change_lines(name, &fork, &tip),
            },
        };
        let counted = counted_lines(lost, (&release, &plain), &brought);
        if counted.is_empty() {
            return Ok(None);
        }
        Ok(Some(EditLoss {
            path: name.to_owned(),
            label: member.label.to_owned(),
            lost: counted,
            word_step_skipped,
        }))
    }

    /// [`Repo::member_lines`] with the candidate as the release, read from
    /// its tree in its scratch transaction, as [`super::Candidate::member_lines`]
    /// reads a cut's candidate: what an `advance` reads the old tip of a
    /// member it replaces against, as the composition gate reads a recorded
    /// member. `label` names the member in the reading.
    pub fn member_lines(
        &self,
        label: &str,
        (fork_point, tip): (&CommitId, &CommitId),
    ) -> Result<own_lines::MemberLines, JjError> {
        self.repo.member_lines_in(
            label,
            (fork_point, tip),
            (&self.built.written.tree(), &EverythingMatcher),
        )
    }

    /// Rebuild the checked edit with the user's signing settings, refusing a
    /// changed tree, then stage its write, retention decisions and signed facts.
    /// Neither an operation head nor an exported branch changes here.
    pub fn stage(
        self,
        stage: &mut Stage,
    ) -> Result<(ReleaseWritten, Vec<PlainMergedFile>, WriteFacts), JjError> {
        let Self {
            repo: _,
            tx,
            write,
            source,
            record,
            built: checked,
        } = self;
        // The checked scratch evaporates before anything real is written.
        drop(tx);
        let writing = Writing::Staged(stage);
        let repo = writing.open()?;
        let mut tx = repo.repo.start_transaction();
        let BuiltEdit {
            written,
            source: release,
            unions,
            plain_merged,
            ..
        } = built_edit(&repo, &mut tx, write, (source, record))?;
        if written.tree_ids() != checked.written.tree_ids() {
            return Err(JjError::Revision {
                revision: commit_id(checked.written.id()).as_str().to_owned(),
                detail: "the rebuilt edit's tree differs from the checked candidate".to_owned(),
            });
        }
        let built = BuiltRelease {
            // The facts describe the signed rebuild that is eventually recorded.
            written,
            source: Some(release),
            unions,
        };
        let facts = WriteFacts::of(&built.written);
        Ok((
            finished_release(writing, &repo, tx, write, built)?,
            plain_merged,
            facts,
        ))
    }
}

impl super::CompositionTree for EditCandidate<'_> {
    fn conflicted_files(&mut self, _repo: &Path) -> Result<Vec<String>, JjError> {
        super::conflicted_paths(&self.built.written.tree())
    }

    fn uncarried_resolution_paths(
        &mut self,
        _repo: &Repo,
        baseline: super::ResolutionBaseline<'_>,
        resolution: &CommitId,
    ) -> Result<Vec<String>, JjError> {
        let resolution = self.repo.commit(resolution.as_str())?;
        let base = super::baseline_tree(&self.repo, baseline)?;
        super::uncarried_change(&mut self.tx, (base, &resolution), &self.built.written)
    }

    fn same_path_value(&self, _repo: &Repo, other: &CommitId, path: &str) -> Result<bool, JjError> {
        let path = super::internal_path(path)?;
        let theirs = self.repo.commit(other.as_str())?.tree();
        Ok(super::path_value_at(&self.built.written.tree(), path)?
            == super::path_value_at(&theirs, path)?)
    }

    fn reference_hold(
        &self,
        _repo: &Repo,
        reference: (&CommitId, &[(String, CommitId)]),
        (path, adopt): (&str, (&CommitId, super::ResolutionBaseline<'_>)),
    ) -> Result<super::ReferenceHold, JjError> {
        let path = super::internal_path(path)?;
        let held = super::path_value_at(&self.built.written.tree(), path)?;
        self.repo.hold_of(&held, reference, (path, adopt))
    }
}

/// What [`built_edit`] wrote in a transaction.
struct BuiltEdit {
    written: jj_lib::commit::Commit,
    /// The release in hand: the write's source.
    source: jj_lib::commit::Commit,
    unions: Vec<UnionedFile>,
    /// The plain merge of the new parents, with no release-log union.
    plain: MergedTree,
    /// The files spec R11's rule wrote as that plain merge.
    plain_merged: Vec<PlainMergedFile>,
}

/// The release commit an edit's `write` describes, written into `tx` and
/// not yet named: the duplicate of `source`, the release in hand, onto the
/// write's parents, written by spec R11's rule with what the edit's `record`
/// says of its parents ([`ruled_tree`]), with the release-log union, as
/// [`super::built_release`] writes any other duplicate.
fn built_edit(
    repo: &Repo,
    tx: &mut Transaction,
    write: &ReleaseWrite<'_>,
    (source, record): (&CommitId, EditRecord<'_>),
) -> Result<BuiltEdit, JjError> {
    let (parent_commits, parent_ids) = resolved_parents(repo, write.parents)?;
    let source = repo.commit(source.as_str())?;
    let measured = write.measured.parents(repo, &source)?;
    let plain = block_on(merge_commit_trees(tx.repo(), &parent_commits))
        .map_err(|error| store_error(&error))?;
    let ruling = Ruling::read(repo, plain, record)?;
    let (written, unions, plain_merged) = duplicated_from(
        tx,
        (&source, write.message),
        measured,
        (&parent_ids, Some(&ruling)),
    )?;
    Ok(BuiltEdit {
        written,
        source,
        unions,
        plain: ruling.new,
        plain_merged,
    })
}

/// One path, as spec R11's check reads it in each version
/// ([`EditCandidate::lost_at`]): each value is read the first time a member
/// at the path needs it, and kept for the path's other members.
struct PathVersions<'t> {
    /// The trees of the release in hand and of the candidate.
    release_tree: &'t MergedTree,
    candidate_tree: &'t MergedTree,
    /// The candidate's value at the path.
    in_candidate: Option<MergedTreeValue>,
    /// The candidate, the release in hand and the plain merge of the new
    /// parents at the path, each as [`placing`] reads it.
    candidate: Option<own_lines::Version>,
    release: Option<own_lines::Version>,
    plain: Option<own_lines::Version>,
}

impl<'t> PathVersions<'t> {
    /// A path of which nothing is read yet.
    const fn new(release_tree: &'t MergedTree, candidate_tree: &'t MergedTree) -> Self {
        Self {
            release_tree,
            candidate_tree,
            in_candidate: None,
            candidate: None,
            release: None,
            plain: None,
        }
    }
}

/// What `slot` holds, read with `read` where it holds nothing yet.
fn read_once<T>(
    slot: &mut Option<T>,
    read: impl FnOnce() -> Result<T, JjError>,
) -> Result<&T, JjError> {
    let value = slot.take().map_or_else(read, Ok)?;
    Ok(slot.insert(value))
}

/// What `value`, one tree's value at `path`, holds as spec R11 places a
/// member's lines in it ([`own_lines::place`]).
///
/// A resolved value is what [`own_value`] reads, as R9 reads it: a file is
/// its content, an absent path or a directory holds no file, and a symlink
/// or a submodule is what it is, which gives no place. A conflict between
/// files is written out in jj's snapshot style
/// ([`ConflictMarkerStyle::Snapshot`], [`conflict_text`]), with its conflict
/// regions. Any other conflict, and a value the store refuses to read
/// ([`BackendError::ReadAccessDenied`]), is [`own_lines::Value::Conflict`],
/// which gives no place.
fn placing(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    value: MergedTreeValue,
) -> Result<own_lines::Version, JjError> {
    let conflict = || own_lines::Version {
        value: own_lines::Value::Conflict,
        regions: Vec::new(),
        conflicted: true,
    };
    if value.is_resolved() {
        return match stored_value(store, path, &value) {
            Ok(value) => Ok(own_lines::Version {
                value,
                regions: Vec::new(),
                conflicted: false,
            }),
            Err(BackendError::ReadAccessDenied { .. }) => Ok(conflict()),
            Err(error) => Err(store_error(&error)),
        };
    }
    Ok(match materialized(store, path, value)? {
        MaterializedTreeValue::FileConflict(file) => {
            let (content, marker_len) = conflict_text(store, &file, ConflictMarkerStyle::Snapshot);
            own_lines::Version {
                regions: own_lines::conflict_regions(&content, marker_len),
                value: own_lines::Value::File {
                    executable: file.executable.unwrap_or_default(),
                    content,
                },
                conflicted: true,
            }
        }
        // A value that is not resolved materializes as a conflict between
        // files, any other conflict, or a conflict the store refuses to read.
        _ => conflict(),
    })
}

/// `value`, one tree's value at `path`, as jj materializes it
/// ([`materialize_tree_value`]).
pub(super) fn materialized(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    value: MergedTreeValue,
) -> Result<MaterializedTreeValue, JjError> {
    block_on(materialize_tree_value(
        store,
        path,
        value,
        &ConflictLabels::unlabeled(),
    ))
    .map_err(|error| store_error(&error))
}

/// The text of `file`, a conflict between files, as jj writes it with its
/// conflict markers in `style`, and the length of those markers, which jj
/// chooses longer than any marker-like line of the terms
/// ([`choose_materialized_conflict_marker_len`]).
fn conflict_text(
    store: &jj_lib::store::Store,
    file: &MaterializedFileConflictValue,
    style: ConflictMarkerStyle,
) -> (Vec<u8>, usize) {
    let marker_len = choose_materialized_conflict_marker_len(&file.contents);
    let options = ConflictMaterializeOptions {
        marker_style: style,
        marker_len: Some(marker_len),
        merge: store.merge_options().clone(),
    };
    let content = Vec::from(materialize_merge_result_to_bytes(
        &file.contents,
        &file.labels,
        &options,
    ));
    (content, marker_len)
}

/// What of a member's change an edit brings in, read at one path
/// ([`Brought`]).
enum BroughtLines {
    Nothing,
    Whole,
    /// An advanced member's lines at the path, of its old tip's change and
    /// of its new tip's ([`own_lines::change_lines`]).
    Since {
        old: Vec<Lost>,
        new: Vec<Lost>,
    },
}

impl BroughtLines {
    /// Whether the edit brings `lost` in: every line of an included member,
    /// and, of an advanced one, a line whose path, kind and text its new
    /// change has more often than its old one.
    fn brings(&self, lost: &Lost) -> bool {
        match self {
            Self::Nothing => false,
            Self::Whole => true,
            Self::Since { old, new } => {
                let count = |lines: &[Lost]| {
                    lines
                        .iter()
                        .filter(|line| {
                            line.path == lost.path
                                && line_kind(line.kind) == line_kind(lost.kind)
                                && line.text == lost.text
                        })
                        .count()
                };
                count(new) > count(old)
            }
        }
    }
}

/// A lost entry's kind as spec R11 tells lines apart: a line in a range
/// that the word step did not follow is an added line.
const fn line_kind(kind: own_lines::LostKind) -> own_lines::LostKind {
    match kind {
        own_lines::LostKind::WordLimit => own_lines::LostKind::Added,
        other => other,
    }
}

/// Whether `one` and `other` are one line of a member's change: the same
/// path, kind ([`line_kind`]) and line. The readings are of one change at
/// one tip, so two lines of the same text stay apart.
fn same_line(one: &Lost, other: &Lost) -> bool {
    one.path == other.path && line_kind(one.kind) == line_kind(other.kind) && one.line == other.line
}

/// Whether `placed`, a member's change read in one version, holds `lost`
/// there or has it at a conflict.
fn held_or_at_conflict(placed: &own_lines::Placed, lost: &Lost) -> bool {
    match placed {
        own_lines::Placed::AtConflict => true,
        own_lines::Placed::Lines { lost: lines, .. } => !lines
            .iter()
            .any(|line| !line.at_conflict && same_line(&line.lost, lost)),
    }
}

/// Spec R11's count: each line of `candidate`, a member's change read in
/// the candidate, that the edit loses. A line counts where all three hold:
/// it is lost in the candidate at no conflict there; `release`, the release
/// in hand, holds it or has it at a conflict, or the edit brings it in
/// (`brought`); and `plain`, the plain merge of the new parents, holds it or
/// has it at a conflict. A line the release in hand already lacked is not
/// this edit's loss, and one the plain merge lacks with no conflict there
/// is the members' own change.
fn counted_lines(
    candidate: Vec<own_lines::PlacedLost>,
    (release, plain): (&own_lines::Placed, &own_lines::Placed),
    brought: &BroughtLines,
) -> Vec<Lost> {
    candidate
        .into_iter()
        .filter(|line| !line.at_conflict)
        .map(|line| line.lost)
        .filter(|lost| {
            (held_or_at_conflict(release, lost) || brought.brings(lost))
                && held_or_at_conflict(plain, lost)
        })
        .collect()
}

/// What an edit's own record says of its parents beside its write
/// ([`edit_candidate`]), which spec R11's rule reads to tell their members
/// apart and what history no member wrote ([`ruled_tree`]).
#[derive(Debug, Clone, Copy)]
pub struct EditRecord<'a> {
    /// Each parent the edit brings in, with the parent of the release in
    /// hand it replaces where it is an `advance`'s new tip: the two are one
    /// member.
    pub brought: &'a [(CommitId, Option<CommitId>)],
    /// The upstream trunk commit the edit reads its members against: history
    /// no member contributed. `None` where the edit reads none.
    pub trunk: Option<&'a CommitId>,
}

/// What spec R11's rule reads of an edit beside the release in hand and its
/// duplicate ([`ruled_tree`]).
pub(super) struct Ruling {
    /// The plain merge of the new parents.
    pub(super) new: MergedTree,
    /// Each `advance`'s new tip with the parent of the release in hand it
    /// replaces ([`EditRecord::brought`]).
    replaced: Vec<(JjCommitId, JjCommitId)>,
    /// The upstream trunk commit the edit reads ([`EditRecord::trunk`]).
    trunk: Option<jj_lib::commit::Commit>,
}

impl Ruling {
    /// What spec R11's rule reads of an edit whose record is `record`, with
    /// `new` the plain merge of its new parents.
    fn read(repo: &Repo, new: MergedTree, record: EditRecord<'_>) -> Result<Self, JjError> {
        let id = |commit: &CommitId| {
            JjCommitId::try_from_hex(commit.as_str()).ok_or_else(|| JjError::Revision {
                revision: commit.as_str().to_owned(),
                detail: "not a hex commit id".to_owned(),
            })
        };
        let replaced = record
            .brought
            .iter()
            .filter_map(|(tip, old)| Some((tip, old.as_ref()?)))
            .map(|(tip, old)| Ok((id(tip)?, id(old)?)))
            .collect::<Result<_, JjError>>()?;
        let trunk = record
            .trunk
            .map(|trunk| repo.commit(trunk.as_str()))
            .transpose()?;
        Ok(Self {
            new,
            replaced,
            trunk,
        })
    }
}

/// `duplicate`, the duplicate of `source` onto the new parents, written by
/// spec R11's rule for an edit, and each path the rule wrote as the plain
/// merge of the new parents, `ruling.new`, with whether a hand change was
/// left out there.
///
/// The rule reads the plain merge of `source`'s own parents, the release in
/// hand's members (its carriers left out, [`super::duplicated_from`]), and
/// acts on each path where that merge leaves a conflict: there the release's
/// own change answers the conflict. The gates come first ([`RuleTrees::gated`]):
/// a release log the union joins, and a conflict the release answered none of,
/// keep the duplicate's value. For each other path it reads what each member
/// contributes to the conflict from jj's own merge of each parent set
/// ([`contributions`]), and keeps the resolution where the new parents'
/// merge leaves the same conflict there, region by region, with the same
/// hidden duplicates ([`RuleTrees::ruled`]): it writes the resolution
/// re-applied to the new merge ([`reapplied`]), or keeps the duplicate's
/// value where that is the same or cannot be had. Where the new merge makes
/// an ancestor of such paths a conflict between a directory and something
/// else, it judges them together at that ancestor ([`RuleTrees::ruled_at`]).
/// Otherwise it sets the value of the new merge there, conflicted, clean or
/// absent, and names the path. Every other path keeps the duplicate's value.
/// Both merges are
/// jj's own, as `jj new` makes them, with no release-log union: the union
/// runs over the tree written here, as on every write
/// ([`super::duplicated_release`]).
pub(super) fn ruled_tree(
    repo: &dyn jj_lib::repo::Repo,
    (source, duplicate): (&jj_lib::commit::Commit, &jj_lib::commit::Commit),
    ruling: &Ruling,
) -> Result<(MergedTree, Vec<(RepoPathBuf, bool)>), JjError> {
    let old_parents = block_on(source.parents()).map_err(|error| store_error(&error))?;
    let old =
        block_on(merge_commit_trees(repo, &old_parents)).map_err(|error| store_error(&error))?;
    if !old.has_conflict() {
        return Ok((duplicate.tree(), Vec::new()));
    }
    let mut conflicts = old.conflicts();
    let trees = RuleTrees {
        release: source.tree(),
        old_parents: old_parents
            .iter()
            .map(jj_lib::commit::Commit::tree)
            .collect(),
        new: ruling.new.clone(),
        duplicate: duplicate.tree(),
    };
    let mut open = Vec::new();
    while let Some((path, value)) =
        block_on(std::future::poll_fn(|cx| conflicts.as_mut().poll_next(cx)))
    {
        let value = value.map_err(|error| store_error(&error))?.simplify();
        if let Some(answered) = trees.gated(&path, &value)? {
            open.push((path, answered));
        }
    }
    if open.is_empty() {
        return Ok((trees.duplicate, Vec::new()));
    }
    let paths: Vec<RepoPathBuf> = open.iter().map(|(path, _)| path.clone()).collect();
    let new_parents = block_on(duplicate.parents()).map_err(|error| store_error(&error))?;
    let (old_answers, new_answers) =
        contributions(repo, (&old_parents, &new_parents), ruling, &paths)?;
    let mut overrides = Vec::new();
    let mut inside: BTreeMap<&RepoPath, Vec<(RepoPathBuf, Answered)>> = BTreeMap::new();
    for ((path, answered), ((_, old_answer), (_, new_answer))) in open
        .into_iter()
        .zip(old_answers.paths.iter().zip(&new_answers.paths))
    {
        if let PathContributions::InsideConflict(ancestor) = new_answer {
            inside
                .entry(ancestor.as_ref())
                .or_default()
                .push((path, answered));
            continue;
        }
        match trees.ruled(&path, answered, (old_answer, new_answer))? {
            Ruled::Kept => {}
            Ruled::Reapplied(kept) => overrides.push((path, kept, None)),
            Ruled::Written(plain, hand_change_left_out) => {
                overrides.push((path, plain, Some(hand_change_left_out)));
            }
        }
    }
    for (ancestor, roots) in inside {
        if let Some((plain, hand_change_left_out)) =
            trees.ruled_at(&old_answers.tree, ancestor, roots)?
        {
            overrides.push((ancestor.to_owned(), plain, Some(hand_change_left_out)));
        }
    }
    if overrides.is_empty() {
        return Ok((trees.duplicate, Vec::new()));
    }
    // Widen the duplicate to the largest replacement before setting terms.
    let mut duplicate = trees.duplicate;
    let original_sides = duplicate.tree_ids().num_sides();
    let sides = overrides
        .iter()
        .fold(original_sides, |sides, (_, value, _)| {
            sides.max(value.num_sides())
        });
    if sides > original_sides {
        let store = duplicate.store().clone();
        let mut ids = duplicate.into_tree_ids();
        ids.pad_to(sides, store.empty_tree_id());
        duplicate = MergedTree::new(store, ids, ConflictLabels::unlabeled());
    }
    let mut builder = MergedTreeBuilder::new(duplicate);
    let mut written = Vec::new();
    for (path, value, report) in overrides {
        builder
            .set_or_remove_terms(path.clone(), padded(value, sides))
            .map_err(|error| store_error(&BackendError::Other(error.into())))?;
        if let Some(hand_change_left_out) = report {
            written.push((path, hand_change_left_out));
        }
    }
    let tree = block_on(builder.write_tree_resolved()).map_err(|error| store_error(&error))?;
    Ok((tree, written))
}

/// What each member contributes at `paths` in jj's own merge of `old`, the
/// parents of the release in hand, and of `new`, the edit's
/// ([`merge_commit_trees_with_contributions`]), each in the order asked.
///
/// Each parent is a member ([`member_tokens`]). Each call names, beside the
/// parents it merges, the other set's parents it lacks, and below them the
/// trunk the edit reads: those only decide what each commit's change is
/// measured against, so a member keeps what it wrote whichever members the
/// edit drops. An error of the API, a merge its reading does not explain,
/// fails the edit with its message.
fn contributions(
    repo: &dyn jj_lib::repo::Repo,
    (old, new): (&[jj_lib::commit::Commit], &[jj_lib::commit::Commit]),
    ruling: &Ruling,
    paths: &[RepoPathBuf],
) -> Result<(MergeContributions, MergeContributions), JjError> {
    let (old_tokens, new_tokens) = member_tokens(old, new, &ruling.replaced);
    let old: Vec<_> = old.iter().cloned().zip(old_tokens).collect();
    let new: Vec<_> = new.iter().cloned().zip(new_tokens).collect();
    let lacking = |from: &[(jj_lib::commit::Commit, MemberToken)],
                   beside: &[(jj_lib::commit::Commit, MemberToken)]| {
        from.iter()
            .filter(|(commit, _)| !beside.iter().any(|(other, _)| other.id() == commit.id()))
            .cloned()
            .collect::<Vec<_>>()
    };
    let read = |commits: &[(jj_lib::commit::Commit, MemberToken)],
                reference: &[(jj_lib::commit::Commit, MemberToken)]| {
        let merged = block_on(merge_commit_trees_with_contributions(
            repo,
            commits,
            reference,
            ruling.trunk.as_slice(),
            paths,
        ))
        .map_err(|error| JjError::Read {
            what: "what each member contributes to the conflicts spec R11 compares".to_owned(),
            detail: error.to_string(),
        })?;
        if merged.paths.len() == paths.len() {
            Ok(merged)
        } else {
            Err(JjError::Read {
                what: "what each member contributes to the conflicts spec R11 compares".to_owned(),
                detail: format!("{} answers for {} paths", merged.paths.len(), paths.len()),
            })
        }
    };
    Ok((
        read(&old, &lacking(&new, &old))?,
        read(&new, &lacking(&old, &new))?,
    ))
}

/// Give each old parent its own token. A new parent uses the token of the
/// member it replaces, or the token of an unchanged parent. Keep the maps
/// separate: the same commit can be the old tip of one member and the new tip
/// of another. A single new tip shared by multiple advances has one token.
fn member_tokens(
    old: &[jj_lib::commit::Commit],
    new: &[jj_lib::commit::Commit],
    replaced: &[(JjCommitId, JjCommitId)],
) -> (Vec<MemberToken>, Vec<MemberToken>) {
    let old_ids: BTreeMap<_, _> = old
        .iter()
        .enumerate()
        .map(|(index, commit)| (commit.id(), MemberToken(index)))
        .collect();
    let mut successors = BTreeMap::new();
    for (tip, parent) in replaced {
        if let Some(&token) = old_ids.get(parent) {
            successors.entry(tip).or_insert(token);
        }
    }
    let new_tokens = new
        .iter()
        .enumerate()
        .map(|(index, commit)| {
            successors
                .get(commit.id())
                .or_else(|| old_ids.get(commit.id()))
                .copied()
                .unwrap_or(MemberToken(old.len() + index))
        })
        .collect();
    ((0..old.len()).map(MemberToken).collect(), new_tokens)
}

/// The trees spec R11's rule reads at a path ([`ruled_tree`]).
struct RuleTrees {
    /// The release in hand's own tree.
    release: MergedTree,
    /// The trees of the release in hand's own parents, in its order.
    old_parents: Vec<MergedTree>,
    /// The plain merge of the new parents.
    new: MergedTree,
    /// The duplicate of the release onto the new parents.
    duplicate: MergedTree,
}

/// What spec R11's rule does at a path where the old merge leaves a
/// conflict ([`RuleTrees::ruled`]).
enum Ruled {
    /// The duplicate's value stays.
    Kept,
    /// The release's resolution re-applied to the new parents' plain merge
    /// ([`reapplied`]) replaces the duplicate's value; nothing is named.
    Reapplied(MergedTreeValue),
    /// The new parents' plain merge is written and named, with whether the
    /// release had changed lines outside the conflict
    /// ([`Answered::hand_change_left_out`]).
    Written(MergedTreeValue, bool),
}

impl RuleTrees {
    /// What the rule does at `path`, where the plain merge of the release in
    /// hand's own parents leaves `answered`, a conflict no gate keeps
    /// ([`Self::gated`]), and the members contribute `old_answer` there and
    /// `new_answer` in the new parents' plain merge.
    ///
    /// The rule keeps the
    /// resolution where the two merges leave the same conflict there, as
    /// spec R11 compares it ([`signature`]): the same regions in file order,
    /// each with the same bases and sides, and in each side the same hidden
    /// duplicates, the bytes, deletions or kind of value that two or more
    /// members contributed. A keep writes the resolution re-applied to the
    /// new merge where that differs from the duplicate's value
    /// ([`reapplied`]), and the duplicate's value otherwise. The duplicate's
    /// value stays too where the new merge holds what the duplicate holds
    /// there. In none of these is anything named.
    fn ruled(
        &self,
        path: &RepoPath,
        answered: Answered,
        (old_answer, new_answer): (&PathContributions, &PathContributions),
    ) -> Result<Ruled, JjError> {
        let store = self.duplicate.store();
        let new = value_at(&self.new, path)?;
        let duplicate = value_at(&self.duplicate, path)?.simplify();
        if signature(old_answer) == signature(new_answer) {
            let replay = match replay_splits(old_answer, new_answer) {
                Some(splits) => reapplied(store, path, (&answered, &new, splits))?,
                None => Replay::KeepDuplicate,
            };
            match replay {
                Replay::Moved => {}
                Replay::Reapplied(kept) if kept != duplicate => {
                    return Ok(Ruled::Reapplied(kept));
                }
                _ => return Ok(Ruled::Kept),
            }
        }
        if new.simplify() == duplicate {
            return Ok(Ruled::Kept);
        }
        let hand_change_left_out = answered.hand_change_left_out(store, path)?;
        Ok(Ruled::Written(new, hand_change_left_out))
    }

    /// What the rule writes at `ancestor`, where the new parents' plain merge
    /// leaves a conflict between a directory and something else, and the
    /// plain merge of the release in hand's own parents leaves below it the
    /// conflicts `roots`, each one that no gate keeps ([`Self::gated`]): the
    /// roots are judged together there. The new merge's value at `ancestor`
    /// is written there, once, unless the duplicate holds it, with a hand
    /// change left out where any root's was. No conflict of the old merge is
    /// read at `ancestor`, whose old value may be the directories that hold
    /// the roots.
    fn ruled_at(
        &self,
        old: &MergedTree,
        ancestor: &RepoPath,
        roots: Vec<(RepoPathBuf, Answered)>,
    ) -> Result<Option<(MergedTreeValue, bool)>, JjError> {
        let new = value_at(&self.new, ancestor)?;
        if new.simplify() == value_at(&self.duplicate, ancestor)?.simplify() {
            return Ok(None);
        }
        let mut hand_change_left_out =
            sibling_change_left_out((old, &self.release), ancestor, &roots, &new)?;
        for (path, answered) in roots {
            hand_change_left_out = hand_change_left_out
                || answered.hand_change_left_out(self.duplicate.store(), &path)?;
        }
        Ok(Some((new, hand_change_left_out)))
    }

    /// Spec R11's gates at `path`, where the plain merge of the release in
    /// hand's own parents leaves the conflict `old` (simplified): `None`
    /// where one keeps the duplicate's value, whatever the new merge holds;
    /// otherwise that conflict as the release answered it.
    ///
    /// A release log ([`changelog_union::eligible`]) whose conflict the union
    /// joins, its sides read in the order of the release in hand's own
    /// parents as the union reads them ([`super::sides_in_parent_order`]),
    /// is left to the union ([`left_to_union`]). A conflict the release
    /// answers none of keeps the duplicate's value too ([`keeps_duplicate`]).
    fn gated(&self, path: &RepoPath, old: &MergedTreeValue) -> Result<Option<Answered>, JjError> {
        let store = self.duplicate.store();
        let options = store.merge_options();
        let release = value_at(&self.release, path)?;
        let eligible = changelog_union::eligible(path.as_internal_file_string());
        let as_jj_holds = old;
        let in_parent_order;
        let old = if eligible {
            in_parent_order = super::sides_in_parent_order(old.clone(), path, &self.old_parents)?;
            &in_parent_order
        } else {
            old
        };
        let terms = regular_terms(store, path, old)?;
        if eligible {
            let earlier = regular_file_content(store, path, &release)?;
            if terms
                .as_ref()
                .is_some_and(|terms| left_to_union(terms, earlier.as_deref(), options))
            {
                return Ok(None);
            }
        }
        // The hunks jj showed the person who resolved the conflict: its own
        // order of the terms, never the canonical one. The gate judges
        // whether the release answered the conflict in this order, the one
        // the person saw: a conflict jj left can resolve in the canonical
        // order, and a part the canonical order joins is still one the
        // release answered. A release log's terms are read in parent order
        // for the union above, but the split follows only the removes, which
        // the parent order leaves as jj holds them
        // ([`super::sides_in_parent_order`] reorders the adds), so
        // `as_jj_holds` and `terms` give the same hunks here.
        let shown = if eligible {
            regular_terms(store, path, as_jj_holds)?.map(|terms| merge_hunks(&terms, options))
        } else {
            terms.as_ref().map(|terms| merge_hunks(terms, options))
        };
        let shown_conflict = shown.as_ref().map_or_else(
            || ConflictHunks::Whole(old.clone()),
            |shown| ConflictHunks::Text(hunk_list(shown)),
        );
        if keeps_duplicate(
            &shown_conflict,
            conflict_at(store, path, &release)?.as_ref(),
        ) {
            return Ok(None);
        }
        Ok(Some(Answered {
            terms,
            shown,
            release,
        }))
    }
}

/// A write at a file/directory conflict replaces all its directory terms,
/// not just the old conflict roots. Check the other changes the release made
/// under it against the surviving directory sides of the plain merge.
fn sibling_change_left_out(
    (old, release): (&MergedTree, &MergedTree),
    ancestor: &RepoPath,
    roots: &[(RepoPathBuf, Answered)],
    plain: &MergedTreeValue,
) -> Result<bool, JjError> {
    let matcher = PrefixMatcher::new([ancestor]);
    let mut changes = old.diff(release, &matcher);
    let mut directories = None;
    let mut leaves = Vec::new();
    while let Some(entry) = super::next_stream_item(changes.as_mut()) {
        if roots.iter().any(|(root, _)| entry.path.starts_with(root)) {
            continue;
        }
        let values = entry.values.map_err(|error| store_error(&error))?;
        let authored = values.after.simplify();
        let Some((directory, name)) = entry.path.strip_prefix(ancestor).and_then(RepoPath::split)
        else {
            if authored != plain.simplify() {
                return Ok(true);
            }
            continue;
        };
        let sides = read_once(&mut directories, || {
            plain
                .adds()
                .filter_map(|value| match value {
                    Some(TreeValue::Tree(id)) => Some(id),
                    _ => None,
                })
                .map(|id| {
                    block_on(release.store().get_tree(ancestor.to_owned(), id))
                        .map_err(|error| store_error(&error))
                })
                .collect::<Result<Vec<_>, _>>()
        })?;
        leaves.clear();
        for tree in sides {
            let subtree = block_on(tree.sub_tree_recursive(directory))
                .map_err(|error| store_error(&error))?;
            leaves.push(subtree.and_then(|tree| tree.value(name).cloned()));
        }
        if !carries_sibling_edit(
            release.store(),
            &entry.path,
            (&values.before, &authored),
            &leaves,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A side carries the authored edit if it keeps the changed lines and does
/// not refill its deletion gaps. Compare both diffs in authored coordinates:
/// a three-way hunk can join two adjacent edits even when one carries the other.
fn carries_sibling_edit(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    (old, authored): (&MergedTreeValue, &MergedTreeValue),
    sides: &[Option<TreeValue>],
) -> Result<bool, JjError> {
    if authored.is_resolved() && authored.first().is_none() {
        return Ok(sides.iter().all(Option::is_none));
    }
    if authored.adds().all(|value| sides.contains(value)) {
        return Ok(true);
    }
    let old = old.simplify();
    let (
        Some(Some(TreeValue::File {
            executable: old_mode,
            ..
        })),
        Some(Some(TreeValue::File {
            executable: authored_mode,
            ..
        })),
    ) = (old.as_resolved(), authored.as_resolved())
    else {
        return Ok(false);
    };
    let Some(old_text) = regular_file_content(store, path, &old)? else {
        return Ok(false);
    };
    let Some(authored_text) = regular_file_content(store, path, authored)? else {
        return Ok(false);
    };
    let edited = ContentDiff::by_line([authored_text.as_slice(), old_text.as_slice()])
        .hunk_ranges()
        .filter(|hunk| hunk.kind == DiffHunkKind::Different)
        .filter_map(|hunk| hunk.ranges.first().cloned())
        .collect::<Vec<_>>();
    for side in sides {
        let Some(TreeValue::File { id, executable, .. }) = side else {
            continue;
        };
        if old_mode != authored_mode && executable != authored_mode {
            continue;
        }
        let Some(side_text) =
            super::file_content(store, path, id).map_err(|error| store_error(&error))?
        else {
            continue;
        };
        let overwrites_edit =
            ContentDiff::by_line([authored_text.as_slice(), side_text.as_slice()])
                .hunk_ranges()
                .filter(|hunk| hunk.kind == DiffHunkKind::Different)
                .filter_map(|hunk| hunk.ranges.first().cloned())
                .any(|changed| {
                    let first = edited.partition_point(|authored| authored.end < changed.start);
                    edited
                        .iter()
                        .skip(first)
                        .take_while(|authored| authored.start <= changed.end)
                        .any(|authored| {
                            if authored.is_empty() {
                                authored.start <= changed.end && changed.start <= authored.end
                            } else {
                                authored.start < changed.end && changed.start < authored.end
                            }
                        })
                });
        if !overwrites_edit {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A conflict of the plain merge of the release in hand's own parents that
/// no gate of spec R11 keeps ([`RuleTrees::gated`]).
struct Answered {
    /// Its terms, where it is a conflict between regular files, in jj's own
    /// order ([`reapplied`] splits them as the API's first reading does).
    terms: Option<Merge<Vec<u8>>>,
    /// Its merge hunks of jj's own order of the terms, the order jj splits
    /// the plain merge in. The release's author resolved the conflict jj
    /// stored, which equals this plain merge only where it came from a cut or
    /// an edit that wrote the plain merge.
    shown: Option<MergeResult>,
    /// The release in hand's own value at its path.
    release: MergedTreeValue,
}

impl Answered {
    /// Whether the release changed lines outside this conflict at `path`
    /// ([`changed_outside`]), a hand change the plain merge does not carry:
    /// outside the hunks jj showed the person who resolved it.
    fn hand_change_left_out(
        self,
        store: &jj_lib::store::Store,
        path: &RepoPath,
    ) -> Result<bool, JjError> {
        Ok(
            match (self.shown, materialized_file(store, path, self.release)?) {
                (Some(MergeResult::Conflict(hunks)), Some(file)) => changed_outside(&hunks, &file),
                _ => false,
            },
        )
    }
}

/// The value of `tree` at `path`.
fn value_at(tree: &MergedTree, path: &RepoPath) -> Result<MergedTreeValue, JjError> {
    block_on(tree.path_value(path)).map_err(|error| store_error(&error))
}

/// The readings a keep replays over, where the old and the new answers at a
/// path leave the same conflict ([`signature`]): the old answer's first
/// reading, and the new answer's reading of the same regions, each where its
/// first base is text, as that base's bytes and how many regions it leaves.
/// The new answer's first reading need not be the one: a base changed only
/// outside the regions can sort after another base. A virtual base, even as
/// a later remove, needs the provenance API's annotation-aware reading.
/// The raw text merger used for replay cannot reproduce that partition.
fn replay_splits<'a>(
    old: &'a PathContributions,
    new: &'a PathContributions,
) -> Option<[(&'a [u8], usize); 2]> {
    let (PathContributions::Text { splits: old, .. }, PathContributions::Text { splits: new, .. }) =
        (old, new)
    else {
        return None;
    };
    if old
        .iter()
        .chain(new)
        .any(|split| matches!(split.first_base, Some(RegionContent::VirtualBase(_))))
    {
        return None;
    }
    let text_base = |split: &'a Split| match &split.first_base {
        Some(RegionContent::Text(base)) => Some((base.as_ref(), split.regions.len())),
        _ => None,
    };
    let regions = |split: &'a Split| -> Vec<RegionSignature<'a>> {
        split.regions.iter().map(region_signature).collect()
    };
    let old_split = old.first()?;
    let old_regions = regions(old_split);
    let new_split = new
        .iter()
        .find(|split| text_base(split).is_some() && regions(split) == old_regions)?;
    Some([text_base(old_split)?, text_base(new_split)?])
}

#[derive(Debug, PartialEq, Eq)]
enum Replay {
    Moved,
    KeepDuplicate,
    Reapplied(MergedTreeValue),
}

/// The release's resolution at `path` re-applied to `new`, the new parents'
/// plain merge there, where it leaves the same conflict as the old merge
/// ([`signature`]): what a keep writes in place of the duplicate's value.
///
/// jj's duplicate subtracts the old merge's terms whole and adds the new
/// merge's, so where the old merge holds a side the new one lacks (a dropped
/// member's file), it subtracts that side from text both merges resolve
/// away, and can put that text back. Re-applied instead, the resolution is a
/// three-way merge of the release's file and the new merge's text over the
/// old merge's text, each merge's text its resolved hunks with each region
/// that does not resolve written as one placeholder line, the same in both
/// merges for the region of that index. Each merge is split as the
/// merge-contribution API's first reading of it is, `splits`: that reading's
/// first base read first ([`with_first_base`]), and as many regions as it
/// leaves. Equal signatures alone do not locate the regions; matching
/// lines of clean text must also stay on the same side of each region.
/// A replay carries each region's answer and hand edits elsewhere; the new
/// merge supplies its clean changes.
/// A release that left part of the conflict open holds
/// a conflict of its own; each of its terms is re-applied alike, so a part
/// it answered keeps its answer and a part it left open stays open. The
/// placeholders come from a nonce, the SHA-256 of the texts merged
/// ([`digest_nonce`]); a text that holds the nonce fails the edit.
///
/// `KeepDuplicate` where the release's value is
/// not regular files of one executable bit, either merge is not a conflict
/// between regular files, either holds no base with its reading's first
/// base's bytes, either split leaves another number of regions than its
/// reading, or the three-way merge of any term does not resolve.
fn reapplied(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    conflict: (&Answered, &MergedTreeValue, [(&[u8], usize); 2]),
) -> Result<Replay, JjError> {
    reapplied_with(store, path, conflict, digest_nonce)
}

/// [`reapplied`], with `nonce` making the placeholders' nonce of the texts
/// merged: each term of the release's value, then each term of each hunk of
/// the old merge and then of the new.
fn reapplied_with(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    (answered, new, [old_split, new_split]): (&Answered, &MergedTreeValue, [(&[u8], usize); 2]),
    nonce: impl FnOnce(&[&[u8]]) -> String,
) -> Result<Replay, JjError> {
    let release_value = answered.release.simplify();
    let files = regular_files(&release_value);
    let release = if files.is_none() {
        None
    } else if release_value.is_resolved() {
        regular_file_content(store, path, &release_value)?.map(Merge::resolved)
    } else {
        regular_terms(store, path, &release_value)?
    };
    let Some(new_terms) = regular_terms(store, path, &new.simplify())? else {
        return Ok(Replay::KeepDuplicate);
    };
    let split = |terms: &Merge<Vec<u8>>, first: &[u8]| {
        with_first_base(&terms.map(Vec::as_slice), first)
            .map(|terms| merge_hunks(&terms, store.merge_options()))
    };
    let (Some(MergeResult::Conflict(old)), Some(MergeResult::Conflict(new))) = (
        answered
            .terms
            .as_ref()
            .and_then(|terms| split(terms, old_split.0)),
        split(&new_terms, new_split.0),
    ) else {
        return Ok(Replay::KeepDuplicate);
    };
    let texts: Vec<&[u8]> = release
        .iter()
        .flat_map(|terms| terms.iter())
        .map(AsRef::as_ref)
        .chain(
            old.iter()
                .chain(&new)
                .flat_map(|hunk| hunk.iter().map(AsRef::as_ref)),
        )
        .collect();
    let nonce = nonce(&texts);
    if texts.iter().any(|text| holds(text, nonce.as_bytes())) {
        return Err(JjError::Read {
            what: format!(
                "the resolution spec R11 re-applies at {}",
                path.as_internal_file_string()
            ),
            detail: format!("its text holds the placeholder nonce {nonce}"),
        });
    }
    let placeholder = |region: usize| format!("knives R11 region {nonce} {region}\n");
    let old_layout = with_placeholders(&old, placeholder);
    let new_layout = with_placeholders(&new, placeholder);
    // A reading with a different number of regions cannot be replayed.
    if old_layout.regions.len() != old_split.1
        || new_layout.regions.len() != new_split.1
        || old_layout.regions.len() != new_layout.regions.len()
    {
        return Ok(Replay::KeepDuplicate);
    }
    if old_layout.crosses_unchanged_text(&new_layout) {
        return Ok(Replay::Moved);
    }
    let (Some(release), Some(files)) = (release, files) else {
        return Ok(Replay::KeepDuplicate);
    };
    let mut kept = Vec::new();
    for term in &release {
        let merged = merge_hunks(
            &Merge::from_vec(vec![
                term.as_ref(),
                old_layout.text.as_slice(),
                new_layout.text.as_slice(),
            ]),
            store.merge_options(),
        );
        let MergeResult::Resolved(text) = merged else {
            return Ok(Replay::KeepDuplicate);
        };
        if holds(&text, nonce.as_bytes()) {
            return Ok(Replay::KeepDuplicate);
        }
        let id = block_on(store.write_file(path, &mut text.as_slice()))
            .map_err(|error| store_error(&error))?;
        kept.push(Some(TreeValue::File {
            id,
            executable: files.executable,
            copy_id: files.copy_id.clone(),
        }));
    }
    Ok(Replay::Reapplied(Merge::from_vec(kept).simplify()))
}

/// The placeholders' nonce of `texts` ([`reapplied`]): the SHA-256 of each
/// text, its length first, in hex.
fn digest_nonce(texts: &[&[u8]]) -> String {
    use sha2::Digest as _;
    let mut digest = sha2::Sha256::new();
    for text in texts {
        digest.update(text.len().to_le_bytes());
        digest.update(text);
    }
    let digest: [u8; 32] = digest.finalize().into();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.extend(char::from_digit(u32::from(byte >> 4), 16));
        hex.extend(char::from_digit(u32::from(byte & 0xf), 16));
    }
    hex
}

/// A merge's clean text, with explicit positions of the unresolved regions.
struct ReplayLayout {
    text: Vec<u8>,
    regions: Vec<Range<usize>>,
}

impl ReplayLayout {
    /// Does a corresponding region now fall on the other side of an
    /// unchanged line? Only clean text can anchor the alignment: otherwise
    /// equal placeholders can appear to move that line instead.
    fn crosses_unchanged_text(&self, new: &Self) -> bool {
        if self.text == new.text && self.regions == new.regions {
            return false;
        }
        let alignment = ContentDiff::for_tokenizer(
            [self.text.as_slice(), new.text.as_slice()],
            |bytes| {
                let layout = if std::ptr::eq(bytes, self.text.as_slice()) {
                    self
                } else {
                    new
                };
                let mut lines = find_line_ranges(bytes);
                lines.retain(|line| {
                    let index = layout
                        .regions
                        .partition_point(|region| region.end <= line.start);
                    layout
                        .regions
                        .get(index)
                        .is_none_or(|region| region.start >= line.end)
                });
                lines
            },
            CompareBytesExactly,
        );
        alignment.hunk_ranges().any(|hunk| {
            if hunk.kind != DiffHunkKind::Matching {
                return false;
            }
            let [old_line, new_line] = hunk.ranges.as_slice() else {
                return false;
            };
            let preceding =
                |layout: &Self, start| layout.regions.partition_point(|region| region.end <= start);
            preceding(self, old_line.start) != preceding(new, new_line.start)
        })
    }
}

fn with_placeholders<T: AsRef<[u8]> + Clone + Eq + std::hash::Hash>(
    hunks: &[Merge<T>],
    placeholder: impl Fn(usize) -> String,
) -> ReplayLayout {
    let mut text = Vec::new();
    let mut regions = Vec::new();
    for hunk in hunks {
        if let Some(resolved) = hunk.as_resolved() {
            text.extend_from_slice(resolved.as_ref());
            continue;
        }
        if let Some(resolved) = hunk.simplify().as_resolved() {
            text.extend_from_slice(resolved.as_ref());
        } else {
            let start = text.len();
            text.extend_from_slice(placeholder(regions.len()).as_bytes());
            regions.push(start..text.len());
        }
    }
    ReplayLayout { text, regions }
}

/// Whether `text` holds `needle`, which is not empty.
fn holds(text: &[u8], needle: &[u8]) -> bool {
    text.windows(needle.len()).any(|window| window == needle)
}

/// What spec R11 compares of what the members contribute at a path of a
/// merge ([`signature`]): that the merge resolves it, the ancestor whose
/// conflict decides it, or each reading of its conflict.
#[derive(Debug, PartialEq, Eq)]
enum Signature<'c> {
    Resolved,
    Inside(&'c RepoPath),
    Text {
        /// The executable bit jj resolves for the file.
        executable: bool,
        /// Each reading of the conflict, one for each base it can be split
        /// by ([`Split`]).
        splits: SplitSet<'c>,
    },
    Whole(RegionSignature<'c>),
}

/// The readings of a text conflict as spec R11 compares them: as a set, so
/// neither their order nor a reading given twice matters.
#[derive(Debug)]
struct SplitSet<'c>(Vec<SplitSignature<'c>>);

impl PartialEq for SplitSet<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.iter().all(|ours| other.0.contains(ours))
            && other.0.iter().all(|theirs| self.0.contains(theirs))
    }
}

impl Eq for SplitSet<'_> {}

/// A reading of a text conflict as spec R11 compares it: each region of the
/// reading in file order. The base read first decides the reading, but its
/// whole text is no part of the conflict: it holds lines outside every
/// region, which an edit may change without changing the conflict, so it is
/// used only to pick the readings a keep replays over ([`replay_splits`]).
#[derive(Debug, PartialEq, Eq)]
struct SplitSignature<'c> {
    regions: Vec<RegionSignature<'c>>,
}

/// A region of a conflict as spec R11 compares it: its distinct bases and
/// sides, each side with its hidden duplicates. The bases and the sides each
/// compare as a set, so their order never matters.
#[derive(Debug)]
struct RegionSignature<'c> {
    bases: &'c [RegionContent],
    sides: Vec<SideSignature<'c>>,
}

impl PartialEq for RegionSignature<'_> {
    fn eq(&self, other: &Self) -> bool {
        same_terms(self.bases.iter(), other.bases.iter())
            && same_terms(self.sides.iter(), other.sides.iter())
    }
}

impl Eq for RegionSignature<'_> {}

/// A side of a region as spec R11 compares it: its content, and what two or
/// more members contributed to it, each with how many members did.
#[derive(Debug, PartialEq, Eq)]
struct SideSignature<'c> {
    content: &'c RegionContent,
    /// The members of its kind of value, in a region of whole values.
    kind: Option<usize>,
    /// Each longest byte range of its text whose every byte the same number
    /// of members contributed, two or more, with that number.
    coverage: Vec<(Range<usize>, usize)>,
    /// Each offset of its text where two or more members deleted text of the
    /// region's bases, with how many.
    points: Vec<(usize, usize)>,
}

/// What spec R11 compares of `answer`, what the members contribute at a path
/// of a merge: whether the merge resolves the path, or the ancestor whose
/// conflict decides it, or each reading of its conflict, one for each base
/// it can be split by, with each of its regions' bases and sides, the
/// executable bit of a text conflict, and in each side its hidden
/// duplicates: the bytes, the deletions of the region's bases and the kind
/// of value that two or more members contributed. Counts of 0 and 1 compare
/// equal, so only such a duplicate is identity beyond a region's contents.
/// jj splits a conflict by the base it reads first, so a hunk one base shows
/// can merge under another: every reading is compared, and a change in a
/// hunk that any base shows changes the signature.
fn signature(answer: &PathContributions) -> Signature<'_> {
    match answer {
        PathContributions::Resolved => Signature::Resolved,
        PathContributions::InsideConflict(ancestor) => Signature::Inside(ancestor),
        PathContributions::Text { executable, splits } => Signature::Text {
            executable: *executable,
            splits: SplitSet(
                splits
                    .iter()
                    .map(|split| SplitSignature {
                        regions: split.regions.iter().map(region_signature).collect(),
                    })
                    .collect(),
            ),
        },
        PathContributions::Whole(region) => Signature::Whole(region_signature(region)),
    }
}

/// `region` as spec R11 compares it ([`signature`]).
fn region_signature(region: &ConflictRegion) -> RegionSignature<'_> {
    RegionSignature {
        bases: &region.bases,
        sides: region.sides.iter().map(side_signature).collect(),
    }
}

/// `side` as spec R11 compares it ([`signature`]): adjacent byte runs of one
/// count are one range, so how the runs are split never matters.
fn side_signature(side: &RegionSide) -> SideSignature<'_> {
    let mut coverage: Vec<(Range<usize>, usize)> = Vec::new();
    for (range, tokens) in &side.bytes {
        let Some(count) = duplicated(tokens) else {
            continue;
        };
        match coverage.last_mut() {
            Some((last, was)) if (last.end, *was) == (range.start, count) => last.end = range.end,
            _ => coverage.push((range.clone(), count)),
        }
    }
    SideSignature {
        content: &side.content,
        kind: duplicated(&side.kind),
        coverage,
        points: side
            .deletions
            .iter()
            .filter_map(|(offset, tokens)| Some((*offset, duplicated(tokens)?)))
            .collect(),
    }
}

/// How many distinct members `tokens` names, where two or more do: a hidden
/// duplicate. `None` for one member or none, which compare equal.
fn duplicated(tokens: &[MemberToken]) -> Option<usize> {
    let count = tokens
        .iter()
        .enumerate()
        .filter(|&(at, token)| !tokens.iter().take(at).any(|earlier| earlier == token))
        .count();
    (count >= 2).then_some(count)
}

/// The terms of `value`, a conflict, as the contents of regular files, read
/// as [`super::union_release_logs`] reads a conflict ([`regular_files`]);
/// `None` where a term is not a regular file of the others' mode.
fn regular_terms(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    value: &MergedTreeValue,
) -> Result<Option<Merge<Vec<u8>>>, JjError> {
    let Some(files) = regular_files(value) else {
        return Ok(None);
    };
    block_on(extract_as_single_hunk(&files.ids, store, path))
        .map(|terms| Some(terms.into_map(Vec::from)))
        .map_err(|error| store_error(&error))
}

/// One unresolved hunk of a conflict between regular files, as spec R11's
/// gate compares it ([`keeps_duplicate`]): its bases and its sides, each
/// sorted, so each reads as a multiset that counts how often each text
/// occurs.
#[derive(Debug, PartialEq, Eq)]
struct ConflictHunk {
    bases: Vec<Vec<u8>>,
    sides: Vec<Vec<u8>>,
}

/// The conflict a value leaves at a path, as spec R11's gate compares it
/// ([`keeps_duplicate`]).
#[derive(Debug)]
enum ConflictHunks {
    /// A conflict between regular files: its unresolved hunks in file order
    /// ([`hunk_list`]).
    Text(Vec<ConflictHunk>),
    /// Any other conflict, compared whole: its simplified terms, its bases
    /// and its sides each read as a multiset ([`same_terms`]).
    Whole(MergedTreeValue),
}

impl PartialEq for ConflictHunks {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Text(ours), Self::Text(theirs)) => ours == theirs,
            (Self::Whole(ours), Self::Whole(theirs)) => {
                same_terms(ours.removes(), theirs.removes())
                    && same_terms(ours.adds(), theirs.adds())
            }
            _ => false,
        }
    }
}

/// Whether `ours` and `theirs` hold the same terms, each as many times, in
/// any order.
fn same_terms<'a, T: PartialEq + 'a>(
    ours: impl Iterator<Item = &'a T>,
    theirs: impl Iterator<Item = &'a T>,
) -> bool {
    let (ours, theirs): (Vec<&T>, Vec<&T>) = (ours.collect(), theirs.collect());
    let count = |terms: &[&T], term: &T| terms.iter().filter(|other| **other == term).count();
    ours.len() == theirs.len()
        && ours
            .iter()
            .all(|&term| count(ours.as_slice(), term) == count(theirs.as_slice(), term))
}

/// The conflict `value` leaves at `path` as spec R11's gate compares it, or
/// `None` where it is resolved: its hunks in jj's own order of the terms,
/// the order jj showed the person who resolved it ([`keeps_duplicate`]), not
/// the canonical order identity is read in.
fn conflict_at(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    value: &MergedTreeValue,
) -> Result<Option<ConflictHunks>, JjError> {
    let value = value.simplify();
    if value.is_resolved() {
        return Ok(None);
    }
    let Some(terms) = regular_terms(store, path, &value)? else {
        return Ok(Some(ConflictHunks::Whole(value)));
    };
    Ok(Some(ConflictHunks::Text(hunk_list(&merge_hunks(
        &terms,
        store.merge_options(),
    )))))
}

/// `terms`, a conflict's terms, with the remove whose content is `first`
/// read first, and the other removes and then the adds each sorted by
/// content, as the merge-contribution API reads one split of a conflict
/// ([`Split`]). jj splits a conflict into hunks by diffing every term
/// against the remove it reads first, so that remove decides the split and
/// the order of the others does not; jj keeps a merge's terms in the order
/// its fold left them, so its own split need not be the one the API read.
/// `None` where no remove has that content.
fn with_first_base<T: AsRef<[u8]> + Clone>(terms: &Merge<T>, first: &[u8]) -> Option<Merge<T>> {
    let sorted = |mut terms: Vec<T>| {
        terms.sort_by(|ours, theirs| ours.as_ref().cmp(theirs.as_ref()));
        terms
    };
    let mut removes = sorted(terms.removes().cloned().collect());
    let at = removes.iter().position(|remove| remove.as_ref() == first)?;
    let base = removes.remove(at);
    removes.insert(0, base);
    Some(Merge::from_removes_adds(
        removes,
        sorted(terms.adds().cloned().collect()),
    ))
}

/// The unresolved hunks of `merged`, the merge hunks of a conflict between
/// regular files, in file order ([`ConflictHunk`]).
///
/// Each hunk is simplified on its own, so a side that equals a base cancels
/// with it ([`Merge::simplify`]). A merge of more than two parents keeps such
/// a side in a hunk where its parent changed only other lines of the file,
/// and a simplify of the whole file leaves it there.
fn hunk_list(merged: &MergeResult) -> Vec<ConflictHunk> {
    let MergeResult::Conflict(hunks) = merged else {
        return Vec::new();
    };
    hunks
        .iter()
        .map(Merge::simplify)
        .filter(|hunk| !hunk.is_resolved())
        .map(|hunk| {
            let mut bases: Vec<Vec<u8>> = hunk.removes().map(|term| term.to_vec()).collect();
            let mut sides: Vec<Vec<u8>> = hunk.adds().map(|term| term.to_vec()).collect();
            bases.sort_unstable();
            sides.sort_unstable();
            ConflictHunk { bases, sides }
        })
        .collect()
}

/// Whether spec R11 keeps the duplicate's value at a path where the plain
/// merge of the release in hand's own parents leaves `answered`, its hunks
/// in jj's own order, whatever the new parents' plain merge holds there
/// ([`RuleTrees::gated`]): the release answered nothing there.
///
/// It does where jj's own order leaves no unresolved hunk, so jj showed the
/// person nothing to answer. And where the release's own value there, a
/// conflict in jj's own order too ([`conflict_at`]), leaves the same hunks,
/// each still open with the sides it had, so the release answers none of
/// them. The gate reads jj's order, the one the person saw, not the
/// canonical order identity is read in: a conflict jj showed that the
/// canonical order resolves is still one the release answered, and so is a
/// hunk the canonical order joins with another.
fn keeps_duplicate(answered: &ConflictHunks, release: Option<&ConflictHunks>) -> bool {
    match answered {
        ConflictHunks::Text(hunks) if hunks.is_empty() => true,
        _ => release == Some(answered),
    }
}

/// Whether spec R11 leaves a release log to the union: the union, applied
/// as [`super::union_release_logs`] applies it, joins `terms`, the conflict
/// of the plain merge of the release in hand's own parents, with `earlier`,
/// the release in hand's own content of the log, as the earlier release.
fn left_to_union<T: AsRef<[u8]>>(
    terms: &Merge<T>,
    earlier: Option<&[u8]>,
    options: &MergeOptions,
) -> bool {
    changelog_union::union_of(terms, earlier, options).is_some()
}

/// Whether `release`, the release's file, changed lines outside the conflict
/// hunks of `hunks`, the merge hunks of the plain merge of its own parents,
/// in file order.
///
/// The lines of the resolved hunks, each conflict hunk a position between
/// them, are line-diffed against the file ([`ContentDiff::by_line`]). A
/// resolved line deleted or changed, or a line inserted at a position no
/// conflict hunk holds, is such a change. A line inserted at a conflict
/// hunk's position is part of its resolution, at either edge of its region
/// too, and so is a conflict marker the file still holds there.
fn changed_outside<T: AsRef<[u8]>>(hunks: &[Merge<T>], release: &[u8]) -> bool {
    let mut resolved = Vec::new();
    let mut positions = Vec::new();
    for hunk in hunks {
        if let Some(text) = hunk.as_resolved() {
            resolved.extend_from_slice(text.as_ref());
            continue;
        }
        positions.push(resolved.len());
    }
    ContentDiff::by_line([resolved.as_slice(), release])
        .hunk_ranges()
        .filter(|range| range.kind == DiffHunkKind::Different)
        .any(|range| {
            range
                .ranges
                .first()
                .is_some_and(|ours| !ours.is_empty() || !positions.contains(&ours.start))
        })
}

/// The file `value` holds at `path` as jj materializes it
/// ([`materialize_tree_value`]): its text, with jj's conflict markers in its
/// diff style where it is still a conflict ([`conflict_text`]), or no text
/// where it is absent; `None` for a value that is no file, and for one the
/// store refuses to read.
fn materialized_file(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    value: MergedTreeValue,
) -> Result<Option<Vec<u8>>, JjError> {
    Ok(match materialized(store, path, value)? {
        MaterializedTreeValue::Absent => Some(Vec::new()),
        MaterializedTreeValue::File(mut file) => {
            Some(block_on(file.read_all(path)).map_err(|error| store_error(&error))?)
        }
        MaterializedTreeValue::FileConflict(file) => {
            Some(conflict_text(store, &file, ConflictMarkerStyle::Diff).0)
        }
        _ => None,
    })
}

/// `value` padded with absent term pairs to the builder's arity. Resolved
/// values stay resolved and the builder applies them to every tree.
fn padded(mut value: MergedTreeValue, sides: usize) -> MergedTreeValue {
    if !value.is_resolved() {
        value.pad_to(sides, &None);
    }
    value
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "a failed fixture setup or assertion is the test failure"
    )]

    use std::collections::HashMap;
    use std::path::Path;

    use jj_lib::backend::{CopyId, MergedTreeValue, SymlinkId, TreeValue};
    use jj_lib::commit::Commit;
    use jj_lib::files::{MergeResult, merge_hunks};
    use jj_lib::merge::Merge;
    use jj_lib::merge_contributions::{
        ConflictRegion, MemberToken, PathContributions, RegionContent, RegionSide, Split,
    };
    use jj_lib::merged_tree::MergedTree;
    use jj_lib::merged_tree_builder::MergedTreeBuilder;
    use jj_lib::ref_name::WorkspaceName;
    use jj_lib::repo::Repo as _;
    use jj_lib::repo_path::RepoPath;
    use jj_lib::rewrite::{
        duplicate_commits, merge_commit_trees, merge_commit_trees_with_contributions,
    };
    use jj_lib::transaction::Transaction;

    use super::{
        Answered, BroughtLines, ConflictHunks, JjError, RuleTrees, Ruling, Signature, block_on,
        changed_outside, contributions, counted_lines, hunk_list, keeps_duplicate, left_to_union,
        padded, reapplied_with, signature,
    };
    use crate::changelog_union::test_support::merge_options;
    use crate::own_lines::{Lost, LostKind, Placed, PlacedLost};

    /// The probe's `f`: thirty lines `let lN = N`, with each line of
    /// `changed` set to its value.
    fn probe_file(changed: &[(usize, &str)]) -> String {
        use std::fmt::Write as _;
        let mut file = String::new();
        for line in 1..=30 {
            let value = changed
                .iter()
                .find(|(at, _)| *at == line)
                .map_or_else(|| line.to_string(), |(_, value)| (*value).to_owned());
            writeln!(file, "let l{line} = {value}").expect("write to a String");
        }
        file
    }

    /// The conflict a merge of `terms` leaves, as spec R11's gate compares it
    /// ([`super::conflict_at`]): its terms in the order given, as jj holds
    /// them.
    fn text_conflict(terms: &[&str]) -> ConflictHunks {
        ConflictHunks::Text(hunk_list(&merge_hunks(
            &Merge::from_vec(terms.to_vec()),
            &merge_options(),
        )))
    }

    /// The terms of a conflict of symlinks, one for each of `targets`, which
    /// no regular-file reading takes.
    fn symlinks(targets: &[u8]) -> Vec<Option<TreeValue>> {
        targets
            .iter()
            .map(|target| Some(TreeValue::Symlink(SymlinkId::new(vec![*target]))))
            .collect()
    }

    #[test]
    fn a_side_equal_to_the_base_inside_a_hunk_cancels_so_a_three_parent_merge_matches() {
        // Given (the probe's case 1d): D and A conflict at lines 5 and 6,
        // and P changes only line 30, so its side equals the base inside
        // that hunk.
        let base = probe_file(&[]);
        let d = probe_file(&[(5, "compare_fix ()"), (6, "d809_only ()")]);
        let a = probe_file(&[(5, "compare_fix ()")]);
        let p = probe_file(&[(30, "extra ()")]);

        // When: the gate reads the hunks of the merge of D and A, and of D, A
        // and P, as it reads the old merge's conflict and the release's own.
        let answered = text_conflict(&[&d, &base, &a]);
        let with_p = text_conflict(&[&d, &base, &a, &base, &p]);

        // Then: they are the same one hunk: P's side cancels inside it.
        assert!(matches!(&answered, ConflictHunks::Text(hunks) if hunks.len() == 1));
        assert_eq!(with_p, answered);
    }

    #[test]
    fn a_side_whose_count_changes_makes_the_hunks_differ_and_an_equal_repeat_does_not() {
        // Given (K14 21): `f` is x on the base; A and P, a cherry-pick of A,
        // write a; D writes d. The gate reads each as a conflict's hunks.
        let with_pick = text_conflict(&["a\n", "x\n", "a\n", "x\n", "d\n"]);

        // Then: with a's side once, the hunks the gate reads differ.
        assert_ne!(text_conflict(&["a\n", "x\n", "d\n"]), with_pick);
        // And: a member that leaves `f` at the base changes nothing.
        assert_eq!(
            text_conflict(&["a\n", "x\n", "a\n", "x\n", "d\n", "x\n", "x\n"]),
            with_pick
        );
    }

    /// An empty repository in `directory`, and a transaction on it to write
    /// commits in.
    fn scratch_repo(directory: &Path) -> Transaction {
        let settings = jj_lib::settings::UserSettings::from_config_and_home_dir(
            jj_lib::config::StackedConfig::with_defaults(),
            None,
        )
        .expect("default jj settings");
        let (_, repo) = block_on(jj_lib::workspace::Workspace::init_simple(
            &settings,
            directory,
            WorkspaceName::DEFAULT,
        ))
        .expect("initialize a repository");
        repo.start_transaction()
    }

    fn tree_with_terms(base: MergedTree, path: &RepoPath, value: MergedTreeValue) -> MergedTree {
        let store = base.store().clone();
        let mut ids = base.into_tree_ids();
        ids.pad_to(value.num_sides(), store.empty_tree_id());
        let mut builder = MergedTreeBuilder::new(MergedTree::new(
            store,
            ids,
            jj_lib::conflict_labels::ConflictLabels::unlabeled(),
        ));
        builder
            .set_or_remove_terms(path.to_owned(), value)
            .expect("write the fixture's terms");
        block_on(builder.write_tree_no_resolve()).expect("write the fixture's tree")
    }

    /// A commit in `tx` on `parents`, or on the root commit, whose tree holds
    /// only `f`, as `text`.
    fn commit_with_f(tx: &mut Transaction, parents: &[&Commit], text: &str) -> Commit {
        let store = tx.repo().store().clone();
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let id = block_on(store.write_file(path, &mut text.as_bytes())).expect("write a file");
        let empty = MergedTree::resolved(store.clone(), store.empty_tree_id().clone());
        let value = Merge::normal(TreeValue::File {
            id,
            executable: false,
            copy_id: CopyId::placeholder(),
        });
        let tree = tree_with_terms(empty, path, value);
        let parents = if parents.is_empty() {
            vec![store.root_commit_id().clone()]
        } else {
            parents.iter().map(|parent| parent.id().clone()).collect()
        };
        block_on(tx.repo_mut().new_commit(parents, tree).write()).expect("write a commit")
    }

    /// What the members contribute at `f` in jj's merge of `commits`, each
    /// its own member, with `reference` beside them, as spec R11's rule asks
    /// for it ([`super::ruled_tree`]).
    fn contributions_at_f(
        tx: &Transaction,
        commits: &[(&Commit, usize)],
        reference: &[(&Commit, usize)],
    ) -> PathContributions {
        let tokens = |commits: &[(&Commit, usize)]| -> Vec<(Commit, MemberToken)> {
            commits
                .iter()
                .map(|(commit, token)| ((*commit).clone(), MemberToken(*token)))
                .collect()
        };
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let merged = block_on(merge_commit_trees_with_contributions(
            tx.repo(),
            &tokens(commits),
            &tokens(reference),
            &[],
            &[path.to_owned()],
        ))
        .expect("read the members' contributions");
        let mut paths = merged.paths.into_iter();
        let (Some((_, answer)), None) = (paths.next(), paths.next()) else {
            panic!("one answer for the one path asked for");
        };
        answer
    }

    #[test]
    fn a_resolved_intermediate_merge_does_not_hide_a_changed_side_count() {
        // Given (K14 21): `f` is x on the base; A and P, a cherry-pick of A,
        // write a; D writes d. Whichever order jj merges them in, a's side
        // is A's and P's.
        let directory = tempfile::tempdir().expect("create the repository's directory");
        let mut tx = scratch_repo(directory.path());
        let base = commit_with_f(&mut tx, &[], "x\n");
        let a = commit_with_f(&mut tx, &[&base], "a\n");
        let p = commit_with_f(&mut tx, &[&base], "a\n");
        let d = commit_with_f(&mut tx, &[&base], "d\n");

        // When: the merge with P and the merge without it are read.
        let old = contributions_at_f(&tx, &[(&a, 0), (&p, 1), (&d, 2)], &[]);
        let new = contributions_at_f(&tx, &[(&a, 0), (&d, 2)], &[(&p, 1)]);

        // Then: both leave the conflict `a - x + d`, but the byte A and P
        // wrote, `a` (the newline aligns with the base's), counts two members
        // with P and one without, so the signatures differ.
        let side_a = |answer: &PathContributions| match signature(answer) {
            Signature::Text { splits, .. } => splits
                .0
                .into_iter()
                .flat_map(|split| split.regions)
                .flat_map(|region| region.sides)
                .find(|side| *side.content == RegionContent::Text("a\n".into()))
                .map(|side| side.coverage),
            other => panic!("expected a text conflict, got {other:?}"),
        };
        assert_eq!(side_a(&old), Some(vec![(0..1, 2)]));
        assert_eq!(side_a(&new), Some(Vec::new()));
        assert_ne!(signature(&old), signature(&new));
    }

    #[test]
    fn a_member_that_stores_a_conflict_whose_hunks_all_merge_reads_as_one_whole_region() {
        // Given: A stores at `f`, unresolved, a conflict whose hunks all merge
        // (X, m, y and x, m, Y over x, m, y); the release in hand is A alone,
        // so its plain merge holds that conflict; the edit adds D, which
        // leaves `f` as the base has it.
        let directory = tempfile::tempdir().expect("create the repository's directory");
        let mut tx = scratch_repo(directory.path());
        let base = commit_with_f(&mut tx, &[], "x\nm\ny\n");
        let d = commit_with_f(&mut tx, &[&base], "x\nm\ny\n");
        let store = tx.repo().store().clone();
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let file = |text: &str| {
            let id = block_on(store.write_file(path, &mut text.as_bytes())).expect("write a file");
            Some(TreeValue::File {
                id,
                executable: false,
                copy_id: CopyId::placeholder(),
            })
        };
        let tree = tree_with_terms(
            base.tree(),
            path,
            Merge::from_vec(vec![
                file("X\nm\ny\n"),
                file("x\nm\ny\n"),
                file("x\nm\nY\n"),
            ]),
        );
        let a = block_on(
            tx.repo_mut()
                .new_commit(vec![base.id().clone()], tree)
                .write(),
        )
        .expect("write A");
        assert!(
            !block_on(a.tree().path_value(path))
                .expect("read A's f")
                .is_resolved(),
            "fixture: A stores `f` unresolved"
        );
        let ruling = Ruling {
            new: MergedTree::resolved(store.clone(), store.empty_tree_id().clone()),
            replaced: Vec::new(),
            trunk: None,
        };
        let conflicted = {
            let a2 = commit_with_f(&mut tx, &[&base], "a\n");
            let d2 = commit_with_f(&mut tx, &[&base], "d\n");
            contributions_at_f(&tx, &[(&a2, 0), (&d2, 1)], &[])
        };

        // When: spec R11's rule reads what the members contribute at `f`.
        let read = contributions(
            tx.repo(),
            (std::slice::from_ref(&a), &[a.clone(), d]),
            &ruling,
            &[path.to_owned()],
        );

        // Then: the read succeeds, rather than failing the edit, and the old
        // merge's conflict reads as one region, the whole file: the conflict
        // jj keeps there, its base and its two sides. The gate for a
        // conflict the release answered nothing of keeps it before any
        // comparison, as no hunk of it is left unresolved; and it differs
        // from a real conflict's region.
        let (old, _) = read.expect("read the members' contributions");
        let Some((_, PathContributions::Text { splits, .. })) = old.paths.first() else {
            panic!("expected a text conflict, got {:?}", old.paths);
        };
        let [Split { regions, .. }] = splits.as_slice() else {
            panic!("expected one reading, by the one base, got {splits:?}");
        };
        let [region] = regions.as_slice() else {
            panic!("expected one region, got {regions:?}");
        };
        let text = |text: &str| RegionContent::Text(text.into());
        assert_eq!(region.bases, vec![text("x\nm\ny\n")]);
        assert_eq!(
            region
                .sides
                .iter()
                .map(|side| side.content.clone())
                .collect::<Vec<_>>(),
            vec![text("X\nm\ny\n"), text("x\nm\nY\n")]
        );
        // The gate keeps the duplicate here through the empty-split branch,
        // not a match with the release: give the release a resolved `f`, so
        // the match cannot fire, and a `jj_resolved = false` mutation is
        // caught.
        let resolved = {
            let empty = MergedTree::resolved(store.clone(), store.empty_tree_id().clone());
            tree_with_terms(empty, path, Merge::resolved(file("X\nm\nY\n")))
        };
        let stored = block_on(a.tree().path_value(path))
            .expect("read A's f")
            .simplify();
        let trees = RuleTrees {
            release: resolved,
            old_parents: Vec::new(),
            new: a.tree(),
            duplicate: a.tree(),
        };
        assert!(
            trees
                .gated(path, &stored)
                .expect("gate A's conflict")
                .is_none(),
            "the gate keeps a conflict whose hunks all merge"
        );
        let (_, whole) = old.paths.first().expect("one answer");
        assert_ne!(signature(&conflicted), signature(whole));
    }

    /// `terms` as the merge-contribution API's first reading of a conflict
    /// of text bases reads them: the smallest base first, the other removes
    /// and then the adds each sorted ([`super::with_first_base`]).
    fn canonical<T: AsRef<[u8]> + Clone>(terms: &Merge<T>) -> Merge<T> {
        let first = terms
            .removes()
            .min_by(|ours, theirs| ours.as_ref().cmp(theirs.as_ref()))
            .expect("a conflict has a base")
            .as_ref()
            .to_vec();
        super::with_first_base(terms, &first).expect("the smallest base is a base")
    }

    /// A text of the `kept_resolution` fixture (tests/fixtures).
    fn kept_resolution(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/kept_resolution")
            .join(name);
        std::fs::read_to_string(path).expect("read a kept_resolution fixture")
    }

    /// Every order of `items`.
    fn orders<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
        if items.len() <= 1 {
            return vec![items.to_vec()];
        }
        let mut all = Vec::new();
        for (at, first) in items.iter().enumerate() {
            let mut rest = items.to_vec();
            rest.remove(at);
            for mut order in orders(&rest) {
                order.insert(0, first.clone());
                all.push(order);
            }
        }
        all
    }

    #[test]
    fn a_drop_of_a_side_equal_to_the_trunk_keeps_the_resolution_in_every_commit_id_order() {
        // Given (the zeta controls of release_published_record, in process):
        // T is the trunk; R, on T, an earlier release that is no member; b
        // and c on R; gamma and zeta on T, zeta leaving `f` as T has it. The
        // release in hand S merges gamma, b, c and zeta, `f` resolved by hand.
        // jj folds the parents of a merge in the order of their commit ids,
        // so each of the 24 orders of the four ids is made, by writing the
        // four commits again until their ids sort in it.
        let trunk = kept_resolution("trunk.txt");
        let r = kept_resolution("r.txt");
        let b_text = kept_resolution("b.txt");
        let c_text = kept_resolution("c.txt");
        let gamma_text = kept_resolution("gamma.txt");
        let release = kept_resolution("release.txt");
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let mut not_kept = Vec::new();
        for order in orders(&['b', 'c', 'g', 'z']) {
            let order: String = order.into_iter().collect();
            let directory = tempfile::tempdir().expect("create the repository's directory");
            let mut tx = scratch_repo(directory.path());
            let t = commit_with_f(&mut tx, &[], &trunk);
            let base_r = commit_with_f(&mut tx, &[&t], &r);
            let (b, c, gamma, zeta) = loop {
                let b = commit_with_f(&mut tx, &[&base_r], &b_text);
                let c = commit_with_f(&mut tx, &[&base_r], &c_text);
                let gamma = commit_with_f(&mut tx, &[&t], &gamma_text);
                let zeta = commit_with_f(&mut tx, &[&t], &trunk);
                let mut ids = [
                    ('b', b.id().clone()),
                    ('c', c.id().clone()),
                    ('g', gamma.id().clone()),
                    ('z', zeta.id().clone()),
                ];
                ids.sort_by(|ours, theirs| ours.1.cmp(&theirs.1));
                if ids.iter().map(|(name, _)| *name).collect::<String>() == order {
                    break (b, c, gamma, zeta);
                }
            };
            let source = commit_with_f(&mut tx, &[&gamma, &b, &c, &zeta], &release);
            let new_parents = [b.clone(), c.clone(), gamma.clone()];
            let new_ids: Vec<_> = new_parents
                .iter()
                .map(|commit| commit.id().clone())
                .collect();
            let duplicate = block_on(duplicate_commits(
                tx.repo_mut(),
                std::slice::from_ref(source.id()),
                &HashMap::new(),
                &new_ids,
                &[],
            ))
            .expect("duplicate S onto the new parents")
            .duplicated_commits
            .into_values()
            .next()
            .expect("one duplicate");
            let ruling = Ruling {
                new: block_on(merge_commit_trees(tx.repo(), &new_parents))
                    .expect("merge the new parents"),
                replaced: Vec::new(),
                trunk: Some(t),
            };

            // When: spec R11's rule writes the drop of zeta.
            let (tree, written) = super::ruled_tree(tx.repo(), (&source, &duplicate), &ruling)
                .expect("rule the drop");

            // Then (below): `f` holds the resolution, and nothing names it.
            let kept = block_on(tree.path_value(path)).expect("read f").simplify();
            let resolution = block_on(source.tree().path_value(path)).expect("read S's f");
            if !written.is_empty() || kept != resolution {
                not_kept.push(order);
            }
        }
        assert!(
            not_kept.is_empty(),
            "R11 did not keep the resolution in the commit-id orders {not_kept:?}"
        );
    }

    /// A conflict's texts: its removes (bases), then its adds (sides).
    type ConflictTexts<'t> = (&'t [&'t str], &'t [&'t str]);

    /// Where the gated old conflict `old` and the new conflict `new`, each
    /// in every order of its bases and of its sides, are replayed over by
    /// `release`, the release's file, with `regions` the API's count of the
    /// regions they leave: each pair of orders whose re-applied keep is not
    /// `expected`, and how many pairs there are.
    fn misplaced_replays(
        (old, new): (ConflictTexts<'_>, ConflictTexts<'_>),
        release: &str,
        expected: Option<&str>,
        regions: usize,
    ) -> (Vec<(usize, usize)>, usize) {
        let directory = tempfile::tempdir().expect("create the repository's directory");
        let tx = scratch_repo(directory.path());
        let store = tx.repo().store().clone();
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let file = |text: &str| {
            let id = block_on(store.write_file(path, &mut text.as_bytes())).expect("write a file");
            Some(TreeValue::File {
                id,
                executable: false,
                copy_id: CopyId::placeholder(),
            })
        };
        let release_value = Merge::resolved(file(release));
        let tree_with = |value: MergedTreeValue| {
            let empty = MergedTree::resolved(store.clone(), store.empty_tree_id().clone());
            tree_with_terms(empty, path, value)
        };
        let trees = RuleTrees {
            release: tree_with(release_value.clone()),
            old_parents: Vec::new(),
            new: tree_with(release_value.clone()),
            duplicate: tree_with(release_value),
        };
        let in_every_order = |(removes, adds): ConflictTexts<'_>| {
            let (removes, adds): (Vec<_>, Vec<_>) = (
                removes.iter().map(|text| file(text)).collect(),
                adds.iter().map(|text| file(text)).collect(),
            );
            let mut values: Vec<MergedTreeValue> = Vec::new();
            for removes in orders(&removes) {
                for adds in orders(&adds) {
                    values.push(Merge::from_removes_adds(removes.clone(), adds));
                }
            }
            values
        };
        let (olds, news) = (in_every_order(old), in_every_order(new));
        // The API's first reading of a conflict of text bases reads the
        // smallest base first.
        let first = |(removes, _): ConflictTexts<'_>| -> Vec<u8> {
            removes
                .iter()
                .min()
                .expect("a conflict has a base")
                .as_bytes()
                .to_vec()
        };
        let (old_first, new_first) = (first(old), first(new));
        let splits = [
            (old_first.as_slice(), regions),
            (new_first.as_slice(), regions),
        ];
        let expected = expected.map_or(super::Replay::KeepDuplicate, |text| {
            super::Replay::Reapplied(Merge::resolved(file(text)))
        });
        let mut misplaced = Vec::new();
        for (old_at, old) in olds.iter().enumerate() {
            let answered = trees
                .gated(path, old)
                .expect("gate the old conflict")
                .expect("the release answered the conflict");
            for (new_at, new) in news.iter().enumerate() {
                let kept =
                    reapplied_with(&store, path, (&answered, new, splits), super::digest_nonce)
                        .expect("re-apply the resolution");
                if kept != expected {
                    misplaced.push((old_at, new_at));
                }
            }
        }
        (misplaced, olds.len() * news.len())
    }

    #[test]
    fn a_reapplied_resolution_lands_on_its_region_in_every_term_order() {
        // Given: the `kept_resolution` conflict, sides b, c and gamma over R
        // and T, in the old merge and the new, and the release's hand
        // resolution of it. jj keeps a merge's terms in the order its fold
        // left them, and its hunks of the same terms in another order are
        // another partition (b - R + c - T + gamma gives two unresolved
        // hunks, b - T + gamma - R + c one).
        let removes = [kept_resolution("r.txt"), kept_resolution("trunk.txt")];
        let adds = [
            kept_resolution("b.txt"),
            kept_resolution("c.txt"),
            kept_resolution("gamma.txt"),
        ];
        let removes: Vec<&str> = removes.iter().map(String::as_str).collect();
        let adds: Vec<&str> = adds.iter().map(String::as_str).collect();
        let release = kept_resolution("release.txt");

        // When: the resolution is re-applied from the old merge in each order
        // of its terms to the new merge in each order.
        let (misplaced, pairs) = misplaced_replays(
            ((&removes, &adds), (&removes, &adds)),
            &release,
            Some(&release),
            1,
        );

        // Then: in every pair of orders the resolution lands on the one
        // region the two merges leave, and the release's file comes back.
        assert!(
            misplaced.is_empty(),
            "{} of {pairs} pairs of term orders did not re-apply the resolution: {misplaced:?}",
            misplaced.len(),
        );
    }

    #[test]
    fn a_reapplied_resolution_takes_the_new_merges_change_elsewhere_in_every_term_order() {
        // Given (the fixture of release_edit_adopt's hand-edit keep): `f` is
        // one, mid, two, s1, s2, s3, last on the base. A deletes one and two,
        // P deletes one and changes last to lastP, D changes two to dside:
        // the old merge of A, D and P leaves `"" - two + dside` and takes
        // lastP; the new merge, P dropped, leaves the same region and keeps
        // last. The release resolved the region to D's side and changed s2 by
        // hand.
        let base = "one\nmid\ntwo\ns1\ns2\ns3\nlast\n";
        let a = "mid\ns1\ns2\ns3\nlast\n";
        let p = "mid\ntwo\ns1\ns2\ns3\nlastP\n";
        let d = "one\nmid\ndside\ns1\ns2\ns3\nlast\n";
        let release = "mid\ndside\ns1\ns2 by hand\ns3\nlastP\n";

        // When: the resolution is re-applied from the old merge in each order
        // of its terms to the new merge in each order.
        let (misplaced, pairs) = misplaced_replays(
            (([base, base].as_slice(), &[a, d, p]), (&[base], &[a, d])),
            release,
            Some("mid\ndside\ns1\ns2 by hand\ns3\nlast\n"),
            1,
        );

        // Then: in every pair the region keeps the release's answer, the hand
        // edit stays, and the new merge's last comes in.
        assert!(
            misplaced.is_empty(),
            "{} of {pairs} pairs of term orders did not re-apply the resolution: {misplaced:?}",
            misplaced.len(),
        );
    }

    #[test]
    fn a_replay_over_another_count_of_regions_than_the_api_read_keeps_the_duplicate() {
        // Given: `a - x + d` in the old merge and the new, which leave one
        // region, and the release's resolution of it.
        let conflict: ConflictTexts<'_> = (&["x\n"], &["a\n", "d\n"]);

        // When: the resolution is re-applied where the API read two regions.
        let (misplaced, pairs) = misplaced_replays((conflict, conflict), "ad\n", None, 2);

        // Then: knives' split is not the API's, so no pair is re-applied: each
        // keeps the duplicate's value.
        assert!(
            misplaced.is_empty(),
            "{} of {pairs} pairs re-applied over another split than the API's: {misplaced:?}",
            misplaced.len(),
        );
    }

    #[test]
    fn a_conflict_jj_left_that_resolves_in_the_canonical_order_is_still_answered() {
        // Given (review of 8bff8ce): T holds a, m; C on T holds m, p; M1 and
        // M2 on C write p, m and m; M3 on T writes a, m, p. With M3's id last
        // jj folds M1 and M2 first, M1 - C + M2 - T + M3, aligns every term
        // against C, finds no line common to all, and leaves `f` in conflict,
        // which the release resolved by hand. In the canonical order T is the
        // first base and the terms resolve.
        let directory = tempfile::tempdir().expect("create the repository's directory");
        let tx = scratch_repo(directory.path());
        let store = tx.repo().store().clone();
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let file = |text: &str| {
            let id = block_on(store.write_file(path, &mut text.as_bytes())).expect("write a file");
            Some(TreeValue::File {
                id,
                executable: false,
                copy_id: CopyId::placeholder(),
            })
        };
        let tree_with = |value: MergedTreeValue| {
            let empty = MergedTree::resolved(store.clone(), store.empty_tree_id().clone());
            tree_with_terms(empty, path, value)
        };
        let release = Merge::resolved(file("p\nm\na\n"));
        let trees = RuleTrees {
            release: tree_with(release.clone()),
            old_parents: Vec::new(),
            new: tree_with(release.clone()),
            duplicate: tree_with(release),
        };
        let old = Merge::from_vec(vec![
            file("p\nm\n"),
            file("m\np\n"),
            file("m\n"),
            file("a\nm\n"),
            file("a\nm\np\n"),
        ]);
        let terms = super::regular_terms(&store, path, &old)
            .expect("read the terms")
            .expect("a conflict between regular files");
        assert!(
            !hunk_list(&merge_hunks(&terms, store.merge_options())).is_empty(),
            "fixture: jj's own order leaves the conflict"
        );
        assert!(
            matches!(
                merge_hunks(&canonical(&terms), store.merge_options()),
                MergeResult::Resolved(_)
            ),
            "fixture: the canonical order resolves it"
        );

        // When: the gate reads it.
        let answered = trees.gated(path, &old).expect("gate the old conflict");

        // Then: the release answered a conflict jj showed, so no gate keeps
        // the duplicate: the rule compares the two merges there.
        assert!(answered.is_some(), "the gate kept a conflict jj left");
    }

    #[test]
    fn a_release_holding_a_different_conflict_that_resolves_canonically_is_still_answered() {
        // Given (sol review of 5f568b7): the old merge holds the conflict jj
        // leaves but the canonical order resolves, as above; and the release
        // holds a different such conflict, p relabelled q. Both canonical
        // splits are empty, so comparing them as hunk lists finds them equal.
        let directory = tempfile::tempdir().expect("create the repository's directory");
        let tx = scratch_repo(directory.path());
        let store = tx.repo().store().clone();
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let file = |text: &str| {
            let id = block_on(store.write_file(path, &mut text.as_bytes())).expect("write a file");
            Some(TreeValue::File {
                id,
                executable: false,
                copy_id: CopyId::placeholder(),
            })
        };
        let tree_with = |value: MergedTreeValue| {
            let empty = MergedTree::resolved(store.clone(), store.empty_tree_id().clone());
            tree_with_terms(empty, path, value)
        };
        let conflict = |one: &str| {
            Merge::from_vec(vec![
                file(&format!("{one}\nm\n")),
                file(&format!("m\n{one}\n")),
                file("m\n"),
                file("a\nm\n"),
                file(&format!("a\nm\n{one}\n")),
            ])
        };
        let old = conflict("p");
        let in_release = tree_with(conflict("q"));
        let trees = RuleTrees {
            release: in_release.clone(),
            old_parents: Vec::new(),
            new: in_release.clone(),
            duplicate: in_release,
        };
        let empty_split = |value: &MergedTreeValue| {
            let terms = super::regular_terms(&store, path, value)
                .expect("read the terms")
                .expect("a conflict between regular files");
            hunk_list(&merge_hunks(&canonical(&terms), store.merge_options())).is_empty()
        };
        assert!(
            empty_split(&old),
            "fixture: the old merge resolves canonically"
        );
        assert!(
            empty_split(&block_on(trees.release.path_value(path)).expect("the release's value")),
            "fixture: the release's conflict resolves canonically too"
        );

        // When: the gate reads the old merge's conflict.
        let answered = trees.gated(path, &old).expect("gate the old conflict");

        // Then: jj left the old conflict, which the release resolved, so no
        // gate keeps the duplicate, even though the release holds a conflict
        // whose canonical split is empty too.
        assert!(
            answered.is_some(),
            "the gate kept a conflict the release's empty split happened to match"
        );
    }

    /// What spec R11's rule writes at `f` for an advance of one member of
    /// the release of B, C and G (ids in that order) from the review of
    /// 171b38d: T holds base2, SEP, a, m; R on T holds base2, SEP, m, p; B
    /// on R holds b2, SEP, p, m; C on R holds c2, SEP, m; G on T holds base2,
    /// SEP, a, m, p. jj's own order shows a hunk above SEP (H2) and one below
    /// it (H1); the canonical order, T first, shows only H2. `advanced`
    /// names the member advanced (`'b'` or `'c'`) and `text` its new tip's
    /// `f`, built on the old tip; `release` is the release's `f`, its terms.
    /// Returns whether the rule named `f` and whether `f` holds the new
    /// plain merge.
    fn advance_beside_a_hunk_only_jj_shows(
        advanced: char,
        text: &str,
        release: &[&str],
    ) -> (bool, bool) {
        let directory = tempfile::tempdir().expect("create the repository's directory");
        let mut tx = scratch_repo(directory.path());
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let trunk = commit_with_f(&mut tx, &[], "base2\nSEP\na\nm\n");
        let earlier = commit_with_f(&mut tx, &[&trunk], "base2\nSEP\nm\np\n");
        let (member_b, member_c, member_g) = loop {
            let member_b = commit_with_f(&mut tx, &[&earlier], "b2\nSEP\np\nm\n");
            let member_c = commit_with_f(&mut tx, &[&earlier], "c2\nSEP\nm\n");
            let member_g = commit_with_f(&mut tx, &[&trunk], "base2\nSEP\na\nm\np\n");
            if member_b.id() < member_c.id() && member_c.id() < member_g.id() {
                break (member_b, member_c, member_g);
            }
        };
        let old_tip = if advanced == 'b' {
            member_b.clone()
        } else {
            member_c.clone()
        };
        let new_tip = commit_with_f(&mut tx, &[&old_tip], text);
        let store = tx.repo().store().clone();
        let release_tree = {
            let file = |text: &str| {
                let id =
                    block_on(store.write_file(path, &mut text.as_bytes())).expect("write a file");
                Some(TreeValue::File {
                    id,
                    executable: false,
                    copy_id: CopyId::placeholder(),
                })
            };
            let empty = MergedTree::resolved(store.clone(), store.empty_tree_id().clone());
            tree_with_terms(
                empty,
                path,
                Merge::from_vec(release.iter().map(|text| file(text)).collect::<Vec<_>>()),
            )
        };
        let parents = [&member_b, &member_c, &member_g]
            .map(|commit| commit.id().clone())
            .to_vec();
        let source = block_on(tx.repo_mut().new_commit(parents, release_tree).write())
            .expect("write the release");
        let new_parents = if advanced == 'b' {
            [new_tip.clone(), member_c, member_g]
        } else {
            [member_b, new_tip.clone(), member_g]
        };
        let new_ids: Vec<_> = new_parents
            .iter()
            .map(|commit| commit.id().clone())
            .collect();
        let duplicate = block_on(duplicate_commits(
            tx.repo_mut(),
            std::slice::from_ref(source.id()),
            &HashMap::new(),
            &new_ids,
            &[],
        ))
        .expect("duplicate the release onto the new parents")
        .duplicated_commits
        .into_values()
        .next()
        .expect("one duplicate");
        let new =
            block_on(merge_commit_trees(tx.repo(), &new_parents)).expect("merge the new parents");
        let ruling = Ruling {
            new: new.clone(),
            replaced: vec![(new_tip.id().clone(), old_tip.id().clone())],
            trunk: Some(trunk),
        };
        let (tree, written) =
            super::ruled_tree(tx.repo(), (&source, &duplicate), &ruling).expect("rule the advance");
        let at = |tree: &MergedTree| block_on(tree.path_value(path)).expect("read f").simplify();
        (!written.is_empty(), at(&tree) == at(&new))
    }

    #[test]
    fn a_change_in_a_hunk_only_jj_shows_writes_the_plain_merge() {
        // Given: the release answered H1 by hand and left H2 open. When: B is
        // advanced so that H1 resolves, or changes and stays open; or, with
        // the release resolved whole, C is advanced so that H1 gains a side.
        // The canonical split, which shows only H2, is the same before and
        // after each advance.
        let partly = ["b2\nSEP\nHAND\n", "base2\nSEP\nHAND\n", "c2\nSEP\nHAND\n"];
        let cases = [
            ("B: H1 resolves", 'b', "b2\nSEP\nq\nm\n", partly.as_slice()),
            (
                "B: H1 changes and stays open",
                'b',
                "b2\nSEP\np\nv\nm\n",
                partly.as_slice(),
            ),
            (
                "C: H1 gains a side",
                'c',
                "c2\nSEP\np\nm\n",
                ["HAND2\nSEP\nHAND\n"].as_slice(),
            ),
        ];

        // Then: in each, H1 changed, so the conflict the release answered is
        // not the same: the rule writes the new parents' plain merge at `f`
        // and names it.
        let kept: Vec<_> = cases
            .iter()
            .filter(|(_, advanced, text, release)| {
                advance_beside_a_hunk_only_jj_shows(*advanced, text, release) != (true, true)
            })
            .map(|(case, ..)| *case)
            .collect();
        assert!(
            kept.is_empty(),
            "R11 did not write the plain merge in: {kept:?}"
        );
    }

    #[test]
    fn a_partly_resolved_release_keeps_its_answer_without_putting_back_a_deleted_line() {
        // Given (cross-family review of 171b38d): T holds ONE, BOUND, base2,
        // SEP, a, m; R on T holds ONE, BOUND, base2, SEP, m, p; B on R holds
        // BOUND, b2, SEP, p, m (it deletes ONE); C on R holds ONE, BOUND, c2,
        // SEP, m; G on T holds ONE, BOUND, base2, SEP, a, m, p; P on T deletes
        // only ONE. Their ids sort B, C, G, P. The release answered the hunk
        // below SEP with HAND, left the one above open, and deletes ONE, as
        // both plain merges do. P is dropped.
        let directory = tempfile::tempdir().expect("create the repository's directory");
        let mut tx = scratch_repo(directory.path());
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let trunk = commit_with_f(&mut tx, &[], "ONE\nBOUND\nbase2\nSEP\na\nm\n");
        let earlier = commit_with_f(&mut tx, &[&trunk], "ONE\nBOUND\nbase2\nSEP\nm\np\n");
        let (member_b, member_c, member_g, member_p) = loop {
            let member_b = commit_with_f(&mut tx, &[&earlier], "BOUND\nb2\nSEP\np\nm\n");
            let member_c = commit_with_f(&mut tx, &[&earlier], "ONE\nBOUND\nc2\nSEP\nm\n");
            let member_g = commit_with_f(&mut tx, &[&trunk], "ONE\nBOUND\nbase2\nSEP\na\nm\np\n");
            let member_p = commit_with_f(&mut tx, &[&trunk], "BOUND\nbase2\nSEP\na\nm\n");
            if member_b.id() < member_c.id()
                && member_c.id() < member_g.id()
                && member_g.id() < member_p.id()
            {
                break (member_b, member_c, member_g, member_p);
            }
        };
        let store = tx.repo().store().clone();
        let file = |text: &str| {
            let id = block_on(store.write_file(path, &mut text.as_bytes())).expect("write a file");
            Some(TreeValue::File {
                id,
                executable: false,
                copy_id: CopyId::placeholder(),
            })
        };
        let release_tree = {
            let empty = MergedTree::resolved(store.clone(), store.empty_tree_id().clone());
            tree_with_terms(
                empty,
                path,
                Merge::from_vec(vec![
                    file("BOUND\nb2\nSEP\nHAND\n"),
                    file("BOUND\nbase2\nSEP\nHAND\n"),
                    file("BOUND\nc2\nSEP\nHAND\n"),
                ]),
            )
        };
        let parents = [&member_b, &member_c, &member_g, &member_p]
            .map(|commit| commit.id().clone())
            .to_vec();
        let source = block_on(tx.repo_mut().new_commit(parents, release_tree).write())
            .expect("write the release");
        let new_parents = [member_b, member_c, member_g];
        let new_ids: Vec<_> = new_parents
            .iter()
            .map(|commit| commit.id().clone())
            .collect();
        let duplicate = block_on(duplicate_commits(
            tx.repo_mut(),
            std::slice::from_ref(source.id()),
            &HashMap::new(),
            &new_ids,
            &[],
        ))
        .expect("duplicate the release onto the new parents")
        .duplicated_commits
        .into_values()
        .next()
        .expect("one duplicate");
        let ruling = Ruling {
            new: block_on(merge_commit_trees(tx.repo(), &new_parents))
                .expect("merge the new parents"),
            replaced: Vec::new(),
            trunk: Some(trunk),
        };

        // When: spec R11's rule writes the drop of P.
        let (tree, written) =
            super::ruled_tree(tx.repo(), (&source, &duplicate), &ruling).expect("rule the drop");

        // Then: the conflict is the same, so `f` keeps the release's answer:
        // HAND below SEP, the hunk above it still open, and ONE deleted, as
        // the release holds it; nothing names it.
        assert!(written.is_empty(), "{written:?}");
        let kept = block_on(tree.path_value(path)).expect("read f").simplify();
        let release = block_on(source.tree().path_value(path))
            .expect("read the release's f")
            .simplify();
        assert_eq!(kept, release);
    }

    #[test]
    fn the_hand_change_line_reads_the_hunks_jj_showed() {
        // Given: the `kept_resolution` conflict in the order b - R + c - T +
        // gamma, which jj splits into two unresolved hunks with a resolved
        // `line 01` between them, where the canonical order leaves one
        // region; and the release's resolution of it, which also changed
        // `line 01` by hand wherever it holds it.
        let directory = tempfile::tempdir().expect("create the repository's directory");
        let tx = scratch_repo(directory.path());
        let store = tx.repo().store().clone();
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let text_file = |text: &str| {
            let id = block_on(store.write_file(path, &mut text.as_bytes())).expect("write a file");
            Some(TreeValue::File {
                id,
                executable: false,
                copy_id: CopyId::placeholder(),
            })
        };
        let file = |name: &str| text_file(&kept_resolution(name));
        let release = kept_resolution("release.txt").replace("line 01\n", "line 01 by hand\n");
        let release_value = Merge::resolved(text_file(&release));
        let tree_with = |value: MergedTreeValue| {
            let empty = MergedTree::resolved(store.clone(), store.empty_tree_id().clone());
            tree_with_terms(empty, path, value)
        };
        let trees = RuleTrees {
            release: tree_with(release_value.clone()),
            old_parents: Vec::new(),
            new: tree_with(release_value.clone()),
            duplicate: tree_with(release_value),
        };
        let old = Merge::from_vec(vec![
            file("b.txt"),
            file("r.txt"),
            file("c.txt"),
            file("trunk.txt"),
            file("gamma.txt"),
        ]);
        let terms = super::regular_terms(&store, path, &old)
            .expect("read the terms")
            .expect("a conflict between regular files");
        assert!(
            release.contains("line 01 by hand\n"),
            "fixture: the hand edit"
        );
        let outside = |merged: MergeResult| match merged {
            MergeResult::Conflict(hunks) => changed_outside(&hunks, release.as_bytes()),
            MergeResult::Resolved(_) => false,
        };
        let shown = outside(merge_hunks(&terms, store.merge_options()));
        assert_ne!(
            shown,
            outside(merge_hunks(&canonical(&terms), store.merge_options())),
            "fixture: jj's split and the canonical one disagree on a hand change"
        );

        // When: the gate reads the conflict, and the edit asks whether the
        // release changed lines outside it.
        let answered = trees
            .gated(path, &old)
            .expect("gate the old conflict")
            .expect("the release answered the conflict");
        let left_out = answered
            .hand_change_left_out(&store, path)
            .expect("read the release's file");

        // Then: the answer is the one for the hunks jj showed the person who
        // resolved the conflict.
        assert_eq!(left_out, shown);
    }

    #[test]
    fn a_regions_bases_and_sides_compare_by_content_not_by_position() {
        // Given: the region `a - x + d - y + e`, its bases and its sides
        // read in two orders.
        let text = |text: &str| RegionContent::Text(text.into());
        let side = |content: &str| RegionSide {
            content: text(content),
            kind: Vec::new(),
            bytes: Vec::new(),
            deletions: Vec::new(),
        };
        let answer = |bases: [&str; 2], sides: [&str; 3]| PathContributions::Text {
            executable: false,
            splits: vec![Split {
                first_base: Some(text("x\n")),
                regions: vec![ConflictRegion {
                    bases: bases.into_iter().map(text).collect(),
                    sides: sides.into_iter().map(side).collect(),
                }],
            }],
        };
        let ours = answer(["x\n", "y\n"], ["a\n", "d\n", "e\n"]);
        let theirs = answer(["y\n", "x\n"], ["e\n", "a\n", "d\n"]);

        // Then: the two signatures are equal, and a region with another side
        // is not.
        assert_eq!(signature(&ours), signature(&theirs));
        let other = answer(["x\n", "y\n"], ["a\n", "d\n", "f\n"]);
        assert_ne!(signature(&ours), signature(&other));
    }

    #[test]
    fn a_replay_pairs_the_reading_whose_regions_match_not_the_first() {
        // Given: the old merge read by x first (one region, A) and by y first
        // (one region, B); the new merge read by y first (B) and by x', x
        // changed outside the regions, first (A). x' sorts after y, so the
        // new answer's first reading is the one by y.
        let text = |text: &str| RegionContent::Text(text.into());
        let side = |content: &str| RegionSide {
            content: text(content),
            kind: Vec::new(),
            bytes: Vec::new(),
            deletions: Vec::new(),
        };
        let reading = |first: &str, sides: [&str; 2]| Split {
            first_base: Some(text(first)),
            regions: vec![ConflictRegion {
                bases: vec![text("b\n")],
                sides: sides.into_iter().map(side).collect(),
            }],
        };
        let answer = |splits: Vec<Split>| PathContributions::Text {
            executable: false,
            splits,
        };
        let old = answer(vec![
            reading("a\nx\n", ["a1\n", "a2\n"]),
            reading("y\n", ["b1\n", "b2\n"]),
        ]);
        let new = answer(vec![
            reading("y\n", ["b1\n", "b2\n"]),
            reading("z\nx\n", ["a1\n", "a2\n"]),
        ]);
        assert_eq!(signature(&old), signature(&new), "fixture: one conflict");

        // When: the keep picks the readings to replay over.
        let pair = super::replay_splits(&old, &new);

        // Then: it pairs the old first reading with the new reading of the
        // same regions, the one by x', so a placeholder stands for the same
        // region in both.
        let base = |text: &'static str| text.as_bytes();
        assert_eq!(pair, Some([(base("a\nx\n"), 1), (base("z\nx\n"), 1)]));
    }

    #[test]
    fn a_replay_does_not_use_raw_virtual_base_annotations() {
        let region = ConflictRegion {
            bases: vec![RegionContent::Text("base\n".into())],
            sides: Vec::new(),
        };
        let text = Split {
            first_base: Some(RegionContent::Text("base\n".into())),
            regions: vec![region.clone()],
        };
        let virtual_base = Split {
            first_base: Some(RegionContent::VirtualBase(
                jj_lib::merge_contributions::CanonicalVirtualBase {
                    adds: Vec::new(),
                    removes: Vec::new(),
                    spans: Vec::new(),
                },
            )),
            regions: vec![region],
        };
        let answer = PathContributions::Text {
            executable: false,
            splits: vec![text, virtual_base],
        };
        // The text-first reading still used a virtual base as another remove.
        // Knives cannot replay it with jj's raw text merger.
        assert_eq!(super::replay_splits(&answer, &answer), None);
    }

    #[test]
    fn a_base_changed_only_outside_the_regions_leaves_the_conflict_the_same() {
        // Given (GPT review of sjawhar/jj#21): a conflict whose base is
        // `o, sep, old` before an edit and `o, sep, new` after it, the
        // disputed first line the same; each reading leaves the same region.
        let text = |text: &str| RegionContent::Text(text.into());
        let side = |content: &str| RegionSide {
            content: text(content),
            kind: Vec::new(),
            bytes: Vec::new(),
            deletions: Vec::new(),
        };
        let answer = |base: &str| PathContributions::Text {
            executable: false,
            splits: vec![Split {
                first_base: Some(text(base)),
                regions: vec![ConflictRegion {
                    bases: vec![text("o\n")],
                    sides: vec![side("a\n"), side("d\n")],
                }],
            }],
        };

        // Then: the base's text outside the regions is no part of the
        // conflict: the signatures are equal, so the rule keeps the
        // resolution.
        assert_eq!(
            signature(&answer("o\nsep\nold\n")),
            signature(&answer("o\nsep\nnew\n"))
        );
    }

    #[test]
    fn the_readings_of_a_conflict_compare_as_a_set() {
        // Given: a conflict read by two bases, x first and y first, whose
        // second reading leaves a second region.
        let text = |text: &str| RegionContent::Text(text.into());
        let side = |content: &str| RegionSide {
            content: text(content),
            kind: Vec::new(),
            bytes: Vec::new(),
            deletions: Vec::new(),
        };
        let reading = |first: &str, regions: usize| Split {
            first_base: Some(text(first)),
            regions: (0..regions)
                .map(|_| ConflictRegion {
                    bases: vec![text("x\n"), text("y\n")],
                    sides: vec![side("a\n"), side("d\n")],
                })
                .collect(),
        };
        let answer = |splits: Vec<Split>| PathContributions::Text {
            executable: false,
            splits,
        };
        let both = answer(vec![reading("x\n", 1), reading("y\n", 2)]);

        // Then: the same readings in another order, or one given twice, are
        // the same conflict; a reading that leaves another region, or a
        // reading missing, is not.
        assert_eq!(
            signature(&both),
            signature(&answer(vec![reading("y\n", 2), reading("x\n", 1)]))
        );
        assert_eq!(
            signature(&both),
            signature(&answer(vec![
                reading("x\n", 1),
                reading("y\n", 2),
                reading("y\n", 2)
            ]))
        );
        assert_ne!(
            signature(&both),
            signature(&answer(vec![reading("x\n", 1), reading("y\n", 1)]))
        );
        assert_ne!(
            signature(&both),
            signature(&answer(vec![reading("x\n", 1)]))
        );
    }

    #[test]
    fn a_text_that_holds_the_placeholder_nonce_fails_the_reapplied_keep() {
        // Given: `f` conflicts as `a - x + d` in the old merge and in the new
        // one, and the nonce of the placeholders is fixed to `PLANTED`, where
        // knives uses the SHA-256 of the texts it merges.
        let directory = tempfile::tempdir().expect("create the repository's directory");
        let mut tx = scratch_repo(directory.path());
        let base = commit_with_f(&mut tx, &[], "x\n");
        let a = commit_with_f(&mut tx, &[&base], "a\n");
        let d = commit_with_f(&mut tx, &[&base], "d\n");
        let store = tx.repo().store().clone();
        let path = RepoPath::from_internal_string("f").expect("a repository path");
        let merged = block_on(merge_commit_trees(tx.repo(), &[a, d])).expect("merge A and D");
        let conflict = block_on(merged.path_value(path))
            .expect("read f")
            .simplify();
        let terms = super::regular_terms(&store, path, &conflict)
            .expect("read the terms")
            .expect("a conflict between regular files");
        let answered = |resolution: &str| {
            let id = block_on(store.write_file(path, &mut resolution.as_bytes()))
                .expect("write the resolution");
            Answered {
                terms: Some(terms.clone()),
                shown: Some(merge_hunks(&terms, store.merge_options())),
                release: Merge::normal(TreeValue::File {
                    id,
                    executable: false,
                    copy_id: CopyId::placeholder(),
                }),
            }
        };
        let planted = |_: &[&[u8]]| "PLANTED".to_owned();

        // When: a resolution without the nonce, and one that holds it, are
        // re-applied to the new merge.
        let base: &[u8] = b"x\n";
        let splits = [(base, 1), (base, 1)];
        let clean = reapplied_with(
            &store,
            path,
            (&answered("ad\n"), &conflict, splits),
            planted,
        );
        let collided = reapplied_with(
            &store,
            path,
            (&answered("ad PLANTED\n"), &conflict, splits),
            planted,
        );

        // Then: the first is re-applied, and the second fails the edit,
        // naming the nonce, rather than writing a text a placeholder could
        // have been read into.
        assert!(
            matches!(clean, Ok(super::Replay::Reapplied(_))),
            "{clean:?}"
        );
        assert!(
            matches!(&collided, Err(JjError::Read { detail, .. }) if detail.contains("PLANTED")),
            "{collided:?}"
        );
    }

    #[test]
    fn a_count_change_in_a_cleanly_merged_region_keeps_a_resolution_elsewhere() {
        // Given: `f` has two regions far apart, a context line between them
        // so each is its own hunk. A and P both change the top to `shared` (a
        // cleanly merged region); A changes the bottom to `aside` and D to
        // `dside` (a conflict).
        let directory = tempfile::tempdir().expect("create the repository's directory");
        let mut tx = scratch_repo(directory.path());
        let base = commit_with_f(&mut tx, &[], "one\nmid\ntwo\n");
        let a = commit_with_f(&mut tx, &[&base], "shared\nmid\naside\n");
        let p = commit_with_f(&mut tx, &[&base], "shared\nmid\ntwo\n");
        let d = commit_with_f(&mut tx, &[&base], "one\nmid\ndside\n");

        // When: the merge with P and the merge without it are read.
        let old = contributions_at_f(&tx, &[(&a, 0), (&p, 1), (&d, 2)], &[]);
        let new = contributions_at_f(&tx, &[(&a, 0), (&d, 2)], &[(&p, 1)]);

        // Then: dropping P changes how many members wrote the cleanly merged
        // top region, which is no region of the conflict, and the bottom
        // conflict the resolution answered is unchanged: the signatures are
        // equal, so the rule keeps the resolution.
        assert!(
            matches!(&old, PathContributions::Text { splits, .. } if splits.iter().all(|split| split.regions.len() == 1)),
            "{old:?}"
        );
        assert_eq!(signature(&old), signature(&new));
    }

    #[test]
    fn a_conflict_that_is_not_between_regular_files_is_compared_whole() {
        // Given: a conflict of symlinks.
        let whole = |targets: &[u8]| ConflictHunks::Whole(Merge::from_vec(symlinks(targets)));
        let ours = whole(&[1, 0, 2]);

        // Then: the same terms in another order are the same conflict; a
        // side that repeats, or a text conflict, is another.
        assert_eq!(whole(&[2, 0, 1]), ours);
        assert_ne!(whole(&[1, 0, 1, 0, 2]), ours);
        assert_ne!(text_conflict(&["a\n", "x\n", "d\n"]), ours);
    }

    #[test]
    fn a_conflicted_value_is_padded_to_the_sides_of_the_tree_it_is_set_in() {
        let conflict = Merge::from_vec(symlinks(&[1, 0, 2]));

        // A conflict set over a tree with more sides gets an absent term for
        // each side it lacks.
        let mut terms = symlinks(&[1, 0, 2]);
        terms.extend([None, None]);
        assert_eq!(padded(conflict.clone(), 3), Merge::from_vec(terms));
        // A conflict set over a resolved tree, which has fewer sides, stays
        // as it is: the caller widens the tree first.
        assert_eq!(padded(conflict.clone(), 1), conflict);
        // A resolved value is set in every tree as it is.
        let resolved = Merge::normal(TreeValue::Symlink(SymlinkId::new(vec![3])));
        assert_eq!(padded(resolved.clone(), 3), resolved);
    }

    #[test]
    fn the_line_test_names_a_change_outside_the_conflict_and_not_its_resolution() {
        // Given: the conflict of D and A at lines 5 and 6 of the probe's
        // `f`.
        let base = probe_file(&[]);
        let d = probe_file(&[(5, "compare_fix ()"), (6, "d809_only ()")]);
        let a = probe_file(&[(5, "compare_fix ()")]);
        let MergeResult::Conflict(hunks) = merge_hunks(
            &Merge::from_vec(vec![d.as_str(), base.as_str(), a.as_str()]),
            &merge_options(),
        ) else {
            panic!("D and A do not conflict");
        };
        let changed = |file: &str| changed_outside(&hunks, file.as_bytes());

        // Then: the resolution, a line inserted at the edge of its region,
        // and conflict markers still at its place are not a change outside
        // it.
        assert!(!changed(&d));
        assert!(!changed(&d.replace(
            "let l6 = d809_only ()\n",
            "let l6 = d809_only ()\nlet edge = 0\n"
        )));
        assert!(!changed(&base.replace(
            "let l5 = 5\nlet l6 = 6\n",
            "<<<<<<< conflict 1 of 1\n+++++++ side #1\nlet l5 = a ()\n------- base\nlet l5 = \
             5\n+++++++ side #2\nlet l5 = b ()\n>>>>>>> conflict 1 of 1 ends\n"
        )));
        // And: a resolved line deleted, one changed, and a line inserted
        // away from the conflict are.
        assert!(changed(&d.replace("let l10 = 10\n", "")));
        assert!(changed(&d.replace("let l10 = 10\n", "let l10 = ten\n")));
        assert!(changed(
            &d.replace("let l20 = 20\n", "let l20 = 20\nlet e = hand ()\n")
        ));
    }

    #[test]
    fn the_gate_keeps_the_duplicate_where_the_release_answers_nothing() {
        // Given: A and D conflict at lines 5 and 6 (h1) and at line 20 (h2).
        let base = probe_file(&[]);
        let a = probe_file(&[(5, "compare_fix ()"), (20, "a_twenty ()")]);
        let d = probe_file(&[
            (5, "compare_fix ()"),
            (6, "d809_only ()"),
            (20, "d_twenty ()"),
        ]);
        let answered = text_conflict(&[&a, &base, &d]);
        let open = text_conflict(&[&a, &base, &d]);
        // The release resolved h1 to D's text and left h2 open.
        let in_part = text_conflict(&[
            &probe_file(&[
                (5, "compare_fix ()"),
                (6, "d809_only ()"),
                (20, "a_twenty ()"),
            ]),
            &probe_file(&[(5, "compare_fix ()"), (6, "d809_only ()")]),
            &d,
        ]);
        // The release left both open but changed A's side in h1.
        let side_changed = text_conflict(&[
            &probe_file(&[(5, "compare_fix (2)"), (20, "a_twenty ()")]),
            &base,
            &d,
        ]);

        // Then: jj's own order leaves no hunk only after an edit wrote the
        // plain merge, so a returning conflict (`drop D`, then `include D`)
        // is written as the duplicate writes it.
        assert!(keeps_duplicate(&ConflictHunks::Text(Vec::new()), None));
        // And: a release that leaves every hunk open with its sides answers
        // none of them.
        assert!(keeps_duplicate(&answered, Some(&open)));
        // And: a release that resolved a part, or changed a side of a hunk it
        // left open, answered the conflict, so no gate keeps it: the rule
        // compares the two merges there ([`super::signature`]).
        assert!(!keeps_duplicate(&answered, Some(&in_part)));
        assert!(!keeps_duplicate(&answered, Some(&side_changed)));
        assert!(!keeps_duplicate(&answered, None));
    }

    #[test]
    fn a_release_log_is_left_to_the_union_only_where_the_union_joins_its_conflict() {
        let options = merge_options();
        let base = "# Changelog\n## [1.0.0]\n- old\n";

        // Each side only inserts its own block: the union joins them.
        let x = "# Changelog\n## [1.1.0-x]\n- x\n## [1.0.0]\n- old\n";
        let y = "# Changelog\n## [1.1.0-y]\n- y\n## [1.0.0]\n- old\n";
        assert!(left_to_union(
            &Merge::from_vec(vec![x, base, y]),
            None,
            &options
        ));

        // D holds A's entry and also changes the heading below it: the union
        // declines, so the rule reads the log.
        let a = "# Changelog\n## [Unreleased]\n- a entry\n## [1.0.0]\n- old\n";
        let d = "# Changelog\n## [Unreleased]\n- a entry\n- d entry\n## [1.0.0] - fork\n- old\n";
        assert!(!left_to_union(
            &Merge::from_vec(vec![d, base, a]),
            Some(d.as_bytes()),
            &options
        ));

        // A block with no final newline joins only where it ends the file,
        // so the answer depends on the order the earlier release gives the
        // sides: a log joined in one order can read as declined in another.
        let blocks = Merge::from_vec(vec!["x1\n", "", "y1"]);
        assert!(left_to_union(&blocks, None, &options));
        assert!(!left_to_union(&blocks, Some(b"x1\n".as_slice()), &options));
    }

    /// A line a member added to `f` at its tip's `line`, holding `text`.
    fn line(line: u32, text: &str) -> Lost {
        Lost {
            path: "f".to_owned(),
            kind: LostKind::Added,
            line: Some(line),
            text: Some(text.to_owned()),
            carried_forward: false,
            conflict: None,
        }
    }

    /// The member's lines that a version lacks, each with whether it is at
    /// a conflict there.
    fn lacks(lines: &[(&Lost, bool)]) -> Vec<PlacedLost> {
        lines
            .iter()
            .map(|&(lost, at_conflict)| PlacedLost {
                lost: lost.clone(),
                at_conflict,
            })
            .collect()
    }

    /// A version that lacks `lines` ([`lacks`]).
    fn version(lines: &[(&Lost, bool)]) -> Placed {
        Placed::Lines {
            lost: lacks(lines),
            word_step_skipped: Vec::new(),
        }
    }

    /// The tip lines of what the check counts.
    fn counted(
        candidate: &[(&Lost, bool)],
        (release, plain): (&Placed, &Placed),
        brought: &BroughtLines,
    ) -> Vec<Option<u32>> {
        counted_lines(lacks(candidate), (release, plain), brought)
            .into_iter()
            .map(|lost| lost.line)
            .collect()
    }

    #[test]
    fn a_line_lost_away_from_a_conflict_that_both_versions_hold_counts() {
        let five = line(5, "five");
        let holds = version(&[]);

        // A line lost in the candidate at no conflict, held by the release in
        // hand and by the plain merge, counts.
        let lost = counted(&[(&five, false)], (&holds, &holds), &BroughtLines::Nothing);
        assert_eq!(lost, [Some(5)]);
        // So does one the plain merge has at a conflict.
        let at_conflict = version(&[(&five, true)]);
        let lost = counted(
            &[(&five, false)],
            (&holds, &at_conflict),
            &BroughtLines::Nothing,
        );
        assert_eq!(lost, [Some(5)]);
        // And one the release in hand has at a conflict.
        let lost = counted(
            &[(&five, false)],
            (&at_conflict, &holds),
            &BroughtLines::Nothing,
        );
        assert_eq!(lost, [Some(5)]);
        // A version that gives no place has every line at a conflict.
        let lost = counted(
            &[(&five, false)],
            (&Placed::AtConflict, &Placed::AtConflict),
            &BroughtLines::Nothing,
        );
        assert_eq!(lost, [Some(5)]);
    }

    #[test]
    fn a_line_the_plain_merge_lacks_with_no_conflict_does_not_count() {
        let (five, nine) = (line(5, "five"), line(9, "nine"));
        let holds = version(&[]);

        // The plain merge lacks the line at no conflict there, though it has
        // another line of the same file at a conflict: nothing counts.
        let plain = version(&[(&five, false), (&nine, true)]);
        let lost = counted(&[(&five, false)], (&holds, &plain), &BroughtLines::Whole);
        assert_eq!(lost, Vec::<Option<u32>>::new());
    }

    #[test]
    fn a_line_at_a_conflict_in_the_candidate_does_not_count_while_another_does() {
        let (five, nine) = (line(5, "five"), line(9, "nine"));
        let holds = version(&[]);

        let lost = counted(
            &[(&five, true), (&nine, false)],
            (&holds, &holds),
            &BroughtLines::Nothing,
        );
        assert_eq!(lost, [Some(9)]);
    }

    #[test]
    fn a_line_the_release_in_hand_lacked_counts_only_where_the_edit_brings_it_in() {
        let five = line(5, "five");
        let (lacked, holds) = (version(&[(&five, false)]), version(&[]));
        let lost = |brought| counted(&[(&five, false)], (&lacked, &holds), &brought);

        // A line the release in hand already lacked at no conflict is not
        // this edit's loss...
        assert_eq!(lost(BroughtLines::Nothing), Vec::<Option<u32>>::new());
        // ...unless the edit brings it in: every line of an included member,
        assert_eq!(lost(BroughtLines::Whole), [Some(5)]);
        // and a line that an advance added, compared with the old tip's
        // change by path, kind and text, with counts.
        let old_once = BroughtLines::Since {
            old: vec![line(3, "five")],
            new: vec![five.clone()],
        };
        assert_eq!(lost(old_once), Vec::<Option<u32>>::new());
        let new_twice = BroughtLines::Since {
            old: vec![line(3, "five")],
            new: vec![line(2, "five"), five.clone()],
        };
        assert_eq!(lost(new_twice), [Some(5)]);
    }

    #[test]
    fn of_two_equal_lines_the_one_the_release_in_hand_held_counts() {
        // Given: a member whose change adds the same text at lines 5 and 7;
        // the release in hand lacked line 5.
        let (five, seven) = (line(5, "same"), line(7, "same"));
        let (release, holds) = (version(&[(&five, false)]), version(&[]));

        // Then: the candidate's loss of line 7 counts, and of line 5 does not.
        let lost = counted(
            &[(&seven, false)],
            (&release, &holds),
            &BroughtLines::Nothing,
        );
        assert_eq!(lost, [Some(7)]);
        let lost = counted(
            &[(&five, false)],
            (&release, &holds),
            &BroughtLines::Nothing,
        );
        assert_eq!(lost, Vec::<Option<u32>>::new());
    }

    #[test]
    fn a_line_past_the_word_limit_is_the_same_line_as_an_added_one() {
        // Given: the candidate loses line 5 in a range the word step did not
        // follow, and the release in hand lacked it as an added line.
        let mut word_limit = line(5, "five");
        word_limit.kind = LostKind::WordLimit;
        let five = line(5, "five");
        let (release, holds) = (version(&[(&five, false)]), version(&[]));

        // Then: it is the line the release in hand lacked, so nothing counts.
        let lost = counted(
            &[(&word_limit, false)],
            (&release, &holds),
            &BroughtLines::Nothing,
        );
        assert_eq!(lost, Vec::<Option<u32>>::new());
    }
}
