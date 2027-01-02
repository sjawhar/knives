mod edit;
#[path = "jj_placement.rs"]
mod placement;
mod process_limit;
mod scratch;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::future::Future;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use futures_core::Stream as _;
use jj_lib::backend::{
    Backend as _, BackendError, BackendLoadError, BackendResult, CommitId as JjCommitId, CopyId,
    FileId, MergedTreeValue, MergedTreeValueExt as _, TreeValue,
};
use jj_lib::config::{ConfigLayer, ConfigResolutionContext, ConfigSource, StackedConfig};
use jj_lib::conflict_labels::ConflictLabels;
use jj_lib::conflicts::extract_as_single_hunk;
use jj_lib::default_backend_factories::{
    default_backend_factories, default_working_copy_factories, default_workspace_loader_factory,
    git_backend_settings,
};
#[cfg(test)]
use jj_lib::files::{MergeResult, merge_hunks};
use jj_lib::git_backend::GitBackend;
use jj_lib::local_working_copy::LocalWorkingCopy;
use jj_lib::matchers::{EverythingMatcher, PrefixMatcher};
use jj_lib::merge::{Diff, Merge};
use jj_lib::merged_tree::MergedTree;
use jj_lib::merged_tree_builder::MergedTreeBuilder;
use jj_lib::object_id::{HexPrefix, ObjectId as _, PrefixResolution};
use jj_lib::op_heads_store;
use jj_lib::op_store::{OperationId, RefTarget, RemoteRef};
use jj_lib::operation::Operation;
use jj_lib::ref_name::{RefName as JjRefName, RemoteName as JjRemoteName};
use jj_lib::repo::{MutableRepo, ReadonlyRepo, Repo as _, RepoLoader, RepoLoaderError};
use jj_lib::repo_path::{RepoPath, RepoPathBuf};
use jj_lib::revset::{
    ResolvedRevsetExpression, RevsetEvaluationError, RevsetResolutionError, SymbolResolver,
    SymbolResolverExtension, format_symbol, walk_revs,
};
use jj_lib::rewrite::{
    CommitRewriter, MoveCommitsLocation, MoveCommitsTarget, RebaseOptions, compute_move_commits,
    duplicate_commits, find_duplicate_divergent_commits, merge_commit_trees, rebase_commit,
};
use jj_lib::settings::UserSettings;
use jj_lib::simple_workspace_store::SimpleWorkspaceStore;
use jj_lib::store_factories::{StoreFactories, read_commit_backend_type};
use jj_lib::transaction::Transaction;
use jj_lib::tree_merge::resolve_file_values;
use jj_lib::working_copy::WorkingCopy as _;
use jj_lib::workspace::{Workspace, WorkspaceLoadError};
use jj_lib::workspace_store::WorkspaceStore as _;
use thiserror::Error;

use crate::changelog_union;
use crate::detect::landed::RebaseOutcome;
use crate::detect::stale_parents::{BookmarkTips, ReleaseParent, release_parents};
use crate::ids::{
    BookmarkRef, BranchName, ChangeId, CommitId, ReleaseScheme, RemoteName, WorkspaceName,
    is_our_release, pull_number_from_bookmark, short_id,
};
use crate::own_lines::{self, MemberLines, PathValues};
use crate::ref_lock;

pub use edit::{Brought, EditCandidate, EditLoss, EditMember, EditRecord, edit_candidate};
pub use process_limit::MAX_CONCURRENT_JJ_PROCESSES;
#[cfg(test)]
pub(crate) use process_limit::test_support as process_limit_test_support;

/// Runs `command`, whose child starts `jj` of its own one at a time, to its
/// exit while holding one of the [`MAX_CONCURRENT_JJ_PROCESSES`] permits, so
/// that child's `jj` counts against this process's cap.
pub(crate) fn output_under_jj_permit(
    command: &mut Command,
) -> std::io::Result<std::process::Output> {
    process_limit::output_under_permit(command)
}

/// A recording command's unpublished operations, each based on the previous
/// one. Objects and index segments are stored, but neither op heads nor git
/// branches change until [`Staged::land`].
#[derive(Debug)]
pub struct Stage {
    path: PathBuf,
    chain: Option<(OperationId, OperationId)>,
    releases: Vec<ReleaseRetention>,
    /// The branch move the stage made ([`Self::rebase_branch_onto`]), whose
    /// readings of the repository its landing makes again at the head
    /// ([`Staged::land`]).
    branch_move: Option<BranchMove>,
}

impl Stage {
    /// Begin staging at the head of `path` when the first write opens it.
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            chain: None,
            releases: Vec::new(),
            branch_move: None,
        }
    }

    /// Read the latest staged operation, without signing scratch writes.
    pub fn opened(&self) -> Result<Repo, JjError> {
        self.open(Signing::Off)
    }

    /// Open the staged tip with the signing policy of the user's jj.
    fn opened_to_write(&self) -> Result<Repo, JjError> {
        self.open(Signing::AsUser)
    }

    /// Load the tip directly, never resolving it through the operation heads.
    fn open(&self, signing: Signing) -> Result<Repo, JjError> {
        let Some((_, tip)) = &self.chain else {
            return Repo::load(&self.path, signing, None);
        };
        Repo::load_operation(&self.path, signing, tip)
    }

    /// Store one transaction without exporting refs or publishing its operation.
    fn commit(
        &mut self,
        repo: &Repo,
        mut tx: Transaction,
        description: &str,
    ) -> Result<(), JjError> {
        if self
            .chain
            .as_ref()
            .is_some_and(|(_, tip)| tip != repo.repo.op_id())
        {
            return Err(JjError::Parse {
                detail: "a staged write did not start at the staged tip".to_owned(),
            });
        }
        block_on(tx.repo_mut().rebase_descendants())
            .map_err(|error| native_store_error(&error, repo.repo.store()))?;
        let staged = block_on(tx.write(description))
            .map_err(|error| staging_error(&error))?
            .leave_unpublished();
        let base = self
            .chain
            .take()
            .map_or_else(|| repo.repo.op_id().clone(), |(base, _)| base);
        self.chain = Some((base, staged.op_id().clone()));
        Ok(())
    }

    /// Move `release`'s whole branch onto `onto` in this stage, as `jj
    /// rebase -b <release> -d <onto>` moves it, with no operation published.
    ///
    /// What moves is jj's own selection for `rebase -b`: the roots of
    /// `onto..release`, each with every descendant (jj-cli 0.46.0 of the fork,
    /// `cli/src/commands/rebase.rs`, `plan_rebase_branch`), read at the
    /// staged operation the move starts from. Before it moves anything, jj
    /// is asked, read-only at that same operation, which of those roots
    /// `::(immutable_heads() | root())` holds: the check jj's `rebase` makes,
    /// of the roots and of nothing else (`cli/src/cli_util.rs`,
    /// `check_rewritable_expr` and `immutable_expression`;
    /// `cli/src/revset_util.rs`, `parse_immutable_heads_expression`). Where
    /// `rule` is given, the read runs under it as `immutable_heads()` in
    /// place of the checkout's, a `--config` of the table `knives start`
    /// writes. A root the rule holds refuses ([`JjError::RebaseImmutable`]),
    /// and so does a root that is `onto` or an ancestor of it, as jj's
    /// `check_rebase_destinations` refuses. The move is jj-lib's
    /// ([`compute_move_commits`]) with the options jj's `rebase` passes with
    /// no flag, and each moved commit whose change the destination already
    /// holds with the same content is abandoned, as jj abandons it without
    /// `--keep-divergent` ([`find_duplicate_divergent_commits`]). Bookmarks
    /// and working copies follow their rewritten commits in the stage, and
    /// conflicts are recorded in the commits. With no root nothing is
    /// staged, as jj's `No revisions to rebase.` writes nothing.
    ///
    /// The landing then asks both readings again at the head
    /// ([`Staged::land`]): whether the rule holds a root it moved, and which
    /// commits it rewrites a tag names outside the release's own ancestry,
    /// the tagged commits whose copies the rebase abandons.
    pub fn rebase_branch_onto(
        &mut self,
        (release, onto): (&CommitId, &CommitId),
        (rule, operation): (Option<&str>, &str),
    ) -> Result<(), JjError> {
        let repo = self.opened_to_write()?;
        let release = repo.commit(release.as_str())?.id().clone();
        let onto = repo.commit(onto.as_str())?.id().clone();
        let mut roots: Vec<JjCommitId> = repo
            .revset_ids(
                ResolvedRevsetExpression::commit(onto.clone())
                    .range(&ResolvedRevsetExpression::commit(release.clone()))
                    .roots(),
                &release.hex(),
            )?
            .into_iter()
            .collect();
        if roots.is_empty() {
            return Ok(());
        }
        roots.sort();
        if let Some(commit) = repo.immutable_root(&roots, rule)? {
            return Err(JjError::RebaseImmutable {
                commit: commit.short().to_owned(),
                rule: shown_rule(rule),
            });
        }
        let shown_onto = short_id(&onto.hex()).to_owned();
        for root in &roots {
            let shown = short_id(&root.hex()).to_owned();
            let detail = if root == &onto {
                format!("Cannot rebase {shown} onto itself")
            } else if repo.backend_is_ancestor(root, &onto)? {
                format!("Cannot rebase {shown} onto descendant {shown_onto}")
            } else {
                continue;
            };
            return Err(JjError::Revision {
                revision: shown,
                detail,
            });
        }
        let branch_move = BranchMove {
            roots: roots.clone(),
            release,
            rule: rule.map(str::to_owned),
        };
        let location = MoveCommitsLocation {
            new_parent_ids: vec![onto],
            new_child_ids: Vec::new(),
            target: MoveCommitsTarget::Roots(roots),
        };
        let mut tx = repo.repo.start_transaction();
        let mut computed = block_on(compute_move_commits(tx.repo(), &location))
            .map_err(|error| store_error(&error))?;
        let duplicates = block_on(find_duplicate_divergent_commits(
            tx.repo(),
            &location.new_parent_ids,
            &location.target,
        ))
        .map_err(|error| store_error(&error))?;
        computed.record_to_abandon(duplicates.iter().map(|commit| commit.id().clone()));
        block_on(computed.apply(tx.repo_mut(), &RebaseOptions::default()))
            .map_err(|error| native_store_error(&error, repo.repo.store()))?;
        self.commit(&repo, tx, operation)?;
        self.branch_move = Some(branch_move);
        Ok(())
    }

    /// Finish the chain, or return no landing when nothing was staged.
    pub fn finish(self) -> Option<Staged> {
        self.chain.map(|(base, tip)| Staged {
            path: self.path,
            base,
            tip,
            releases: self.releases,
            branch_move: self.branch_move,
        })
    }
}

/// A branch move a stage made ([`Stage::rebase_branch_onto`]): what it read
/// from the repository, so its landing can read it again at the head.
#[derive(Debug, Clone)]
struct BranchMove {
    /// The roots it moved, each with every descendant.
    roots: Vec<JjCommitId>,
    /// The release it moved, as the stage held it just before the move.
    release: JjCommitId,
    /// The `immutable_heads()` it ran under, or `None` for the checkout's.
    rule: Option<String>,
}

impl BranchMove {
    /// Ask again, at the head, what the move read from the repository it
    /// moved in, and name each answer that changed during the push: a root
    /// the rule holds now, as a tag, a trunk or a remote bookmark made since
    /// can pin one; and each commit the move rewrites, outside the ancestry
    /// of the release it moved, that a tag set or deleted since names or
    /// named, which the rebase cleans up after its move as a tagged commit's
    /// copy. A tag on the release's own ancestry changes neither answer under
    /// a rule that holds no tag, as the rule `knives start` writes for the
    /// rebase holds none, and the move hides that commit as jj's own rebase
    /// hides it. Nor does a tag on a commit that the stage's base does not
    /// index, as a fetch during the push brings one with its commit: the move
    /// never read that commit, so it rewrote nothing there.
    fn check(
        &self,
        (base, head, staged): (&Repo, &Repo, &Repo),
        moved: &mut Vec<Moved>,
    ) -> Result<(), JjError> {
        if let Some(commit) = head.immutable_root(&self.roots, self.rule.as_deref())? {
            moved.push(Moved::Immutable {
                commit,
                rule: shown_rule(self.rule.as_deref()),
            });
        }
        let mut retagged = BTreeSet::new();
        for (_, (then, now)) in jj_lib::refs::diff_named_ref_targets(
            base.repo.view().local_tags(),
            head.repo.view().local_tags(),
        ) {
            for id in then.adds().flatten().chain(now.adds().flatten()) {
                if !block_on(base.repo.index().has_id(id)).map_err(|error| staging_error(&error))? {
                    continue;
                }
                let commit = commit_id(id);
                if base.is_visible(&commit)?
                    && !staged.is_visible(&commit)?
                    && !staged.backend_is_ancestor(id, &self.release)?
                {
                    retagged.insert(commit);
                }
            }
        }
        moved.extend(
            retagged
                .into_iter()
                .map(|commit| Moved::Retention { commit }),
        );
        Ok(())
    }
}

/// The `immutable_heads()` a release rebase's move runs under, for a human:
/// `rule` in backticks, or the checkout's own.
fn shown_rule(rule: Option<&str>) -> String {
    rule.map_or_else(
        || "the one this checkout's jj config states".to_owned(),
        |rule| format!("`{rule}`"),
    )
}

/// Whether a mutation publishes its operation now or adds it to a stage.
#[derive(Debug)]
pub enum Writing<'s> {
    Now(&'s Path),
    Staged(&'s mut Stage),
}

impl Writing<'_> {
    /// Open the view this mutation starts from, signing eventual writes.
    fn open(&self) -> Result<Repo, JjError> {
        match self {
            Self::Now(path) => Repo::open_to_write(path),
            Self::Staged(stage) => stage.opened_to_write(),
        }
    }

    /// Finish with one visible operation, or one unpublished staged operation.
    fn end(self, repo: &Repo, tx: Transaction, description: &str) -> Result<(), JjError> {
        match self {
            Self::Now(_) => commit_mutation(repo, tx, description),
            Self::Staged(stage) => stage.commit(repo, tx, description),
        }
    }
}

/// The content the recording checks read, independent of scratch ids and dates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteFacts {
    pub commit: CommitId,
    pub change: ChangeId,
    pub parents: Vec<CommitId>,
    /// The complete merged-tree id, including unresolved terms.
    pub tree: Vec<String>,
    pub description: String,
}

/// Actual tree operations used by the shared fix-preservation reader.
/// Scratch implementations read their checked transaction, never a new commit.
pub trait CompositionTree {
    /// List paths whose values remain conflicted in this composition.
    fn conflicted_files(&mut self, repo: &Path) -> Result<Vec<String>, JjError>;

    /// List resolution paths whose adopted change the composition does not carry.
    /// Read the supplied baseline and resolution against this actual tree.
    fn uncarried_resolution_paths(
        &mut self,
        repo: &Repo,
        baseline: ResolutionBaseline<'_>,
        resolution: &CommitId,
    ) -> Result<Vec<String>, JjError>;

    /// Compare this tree's value at `path` with the stored `other` commit.
    fn same_path_value(&self, repo: &Repo, other: &CommitId, path: &str) -> Result<bool, JjError>;

    /// Read whether this tree carries an adopted fix at one path.
    /// Use the listing reference and members, retaining unread and undecided causes.
    fn reference_hold(
        &self,
        repo: &Repo,
        reference: (&CommitId, &[(String, CommitId)]),
        adopt: (&str, (&CommitId, ResolutionBaseline<'_>)),
    ) -> Result<ReferenceHold, JjError>;
}

impl WriteFacts {
    /// Read the content directly from a stored or scratch commit.
    fn of(commit: &jj_lib::commit::Commit) -> Self {
        Self {
            commit: commit_id(commit.id()),
            change: ChangeId::new(commit.change_id().to_string()),
            parents: commit.parent_ids().iter().map(commit_id).collect(),
            tree: vec![format!("{:?}", commit.tree_ids())],
            description: commit.description().to_owned(),
        }
    }
}

impl Repo {
    /// The facts of a write held in this repository's loaded operation.
    pub fn write_facts(&self, commit: &CommitId) -> Result<WriteFacts, JjError> {
        Ok(WriteFacts::of(&self.commit(commit.as_str())?))
    }
}

/// A chain waiting for publication and a compare-and-swap at the current head.
#[derive(Debug, Clone)]
pub struct Staged {
    path: PathBuf,
    base: OperationId,
    tip: OperationId,
    releases: Vec<ReleaseRetention>,
    branch_move: Option<BranchMove>,
}

/// What a successful landing moved in the invoking workspace.
#[derive(Debug)]
pub struct Landed {
    pub own_working_copy_moved: bool,
}

/// A precondition that changed while the publication ran.
#[derive(Debug, PartialEq, Eq)]
pub enum Moved {
    Bookmark {
        name: String,
        then: String,
        now: String,
    },
    WorkingCopy {
        workspace: String,
    },
    BuiltOn {
        child: CommitId,
        hidden: CommitId,
    },
    ParentHidden {
        parent: CommitId,
        of: CommitId,
    },
    Retention {
        commit: CommitId,
    },
    /// The `immutable_heads()` a branch move ran under holds a root it moved.
    Immutable {
        commit: CommitId,
        rule: String,
    },
}

impl Moved {
    /// A human-readable, escaped description of the changed precondition.
    pub fn line(&self) -> String {
        use crate::ledger::inline_human_text;
        match self {
            Self::Bookmark { name, then, now } => format!(
                "{} names {now} now, where it named {then} before the push",
                inline_human_text(name)
            ),
            Self::WorkingCopy { workspace } => format!(
                "the working copy of workspace {} moved",
                inline_human_text(workspace)
            ),
            Self::BuiltOn { child, hidden } => format!(
                "{} is built on {} now, which this write hides",
                child.short(),
                hidden.short()
            ),
            Self::ParentHidden { parent, of } => format!(
                "{}, a parent of {}, is hidden now",
                parent.short(),
                of.short()
            ),
            Self::Retention { commit } => format!("what keeps or hides {} changed", commit.short()),
            Self::Immutable { commit, rule } => format!(
                "{} is immutable now: the immutable_heads() the rebase runs under, {rule}, \
                 holds it",
                commit.short()
            ),
        }
    }
}

/// One release mutation's inputs and its keep/abandon/hide decisions. Replaying
/// these decisions at the new head catches new keepers as well as descendants.
#[derive(Debug, Clone)]
struct ReleaseRetention {
    at: OperationId,
    source: Option<CommitId>,
    parents: Vec<CommitId>,
    bookmark: Option<String>,
    remote: Option<String>,
    earlier: Vec<CommitId>,
    sweep_earlier: bool,
    expected: ReleaseWritten,
}

impl Staged {
    /// Read the unpublished tip, including writes absent from the head's index.
    pub fn opened(&self) -> Result<Repo, JjError> {
        self.load(&self.tip, Signing::Off)
    }

    /// Load one operation without resolving or changing the operation heads.
    fn load(&self, id: &OperationId, signing: Signing) -> Result<Repo, JjError> {
        Repo::load_operation(&self.path, signing, id)
    }

    /// Tentatively merge the stage on the current head, check every location
    /// that landing would move against its base value, then export and commit.
    pub fn land(&self, description: &str) -> Result<Result<Landed, Vec<Moved>>, JjError> {
        let head = Repo::open_to_write(&self.path)?;
        let base = self.load(&self.base, Signing::AsUser)?;
        let staged = self.load(&self.tip, Signing::AsUser)?;
        let mut tx = head.repo.start_transaction();
        if self.keeps_history(&base, &staged)? {
            block_on(tx.merge_operation(base.repo.operation(), staged.repo.operation()))
                .map_err(|error| staging_error(&error))?;
        } else {
            block_on(tx.repo_mut().merge(&base.repo, &staged.repo))
                .map_err(|error| staging_error(&error))?;
        }
        block_on(tx.repo_mut().rebase_descendants())
            .map_err(|error| native_store_error(&error, head.repo.store()))?;
        let mut moved = landing_moves(&base, &head, tx.repo());
        Self::check_visibility(&base, &head, &staged, &mut moved)?;
        if let Some(branch_move) = &self.branch_move {
            branch_move.check((&base, &head, &staged), &mut moved)?;
        }
        if moved.is_empty() {
            self.check_retention(&base, &head, &mut moved)?;
        }
        if !moved.is_empty() {
            return Ok(Err(moved));
        }
        let workspace = load_workspace(&self.path, &repo_settings(&self.path, Signing::Off)?)
            .map_err(|error| staging_error(&error))?;
        let name = workspace.workspace_name();
        let own_working_copy_moved =
            head.repo.view().get_wc_commit_id(name) != tx.repo().view().get_wc_commit_id(name);
        commit_mutation(&head, tx, description)?;
        Ok(Ok(Landed {
            own_working_copy_moved,
        }))
    }

    /// Preserve operation predecessors for rewrites of existing changes, not
    /// duplicates: jj records a duplicate's source too, under a new change id.
    /// Keep history only when the predecessor in B shares its successor's
    /// change id. The predecessor readers use [`Repo::standing_rewrites_of`],
    /// which selects visible commits of the same change before walking their
    /// predecessors. A duplicate's source record is therefore never consulted:
    /// Replay loses no history knives reads and keeps the landing undoable as
    /// one operation. A real rewrite needs Kept so its predecessors survive.
    fn keeps_history(&self, base: &Repo, staged: &Repo) -> Result<bool, JjError> {
        let mut operation = staged.repo.operation().clone();
        while operation.id() != &self.base {
            if let Some(entries) = &operation.store_operation().commit_predecessors {
                for (successor, predecessors) in entries {
                    if predecessors.is_empty() {
                        continue;
                    }
                    let successor = staged
                        .repo
                        .store()
                        .get_commit(successor)
                        .map_err(|error| store_error(&error))?;
                    for id in predecessors {
                        if block_on(base.repo.index().has_id(id))
                            .map_err(|error| staging_error(&error))?
                        {
                            let predecessor = base
                                .repo
                                .store()
                                .get_commit(id)
                                .map_err(|error| store_error(&error))?;
                            if predecessor.change_id() == successor.change_id() {
                                return Ok(true);
                            }
                        }
                    }
                }
            }
            operation = block_on(
                base.repo
                    .loader()
                    .load_operation(operation.parent_ids().first().ok_or_else(|| {
                        JjError::Parse {
                            detail: "the staged chain ended before its base".to_owned(),
                        }
                    })?),
            )
            .map_err(|error| staging_error(&error))?;
        }
        Ok(false)
    }

    /// Refuse new descendants of hidden commits and newly hidden parents.
    fn check_visibility(
        base: &Repo,
        head: &Repo,
        staged: &Repo,
        moved: &mut Vec<Moved>,
    ) -> Result<(), JjError> {
        for hidden in
            visible_difference(staged, base.repo.view().heads(), staged.repo.view().heads())?
        {
            if block_on(head.repo.index().has_id(&hidden)).map_err(|error| staging_error(&error))? {
                let before: HashSet<_> = base.descendants_of(&hidden)?.into_iter().collect();
                for child in head.descendants_of(&hidden)? {
                    if !before.contains(&child) {
                        moved.push(Moved::BuiltOn {
                            child: commit_id(&child),
                            hidden: commit_id(&hidden),
                        });
                    }
                }
            }
        }
        let new = visible_difference(staged, staged.repo.view().heads(), base.repo.view().heads())?;
        for id in &new {
            let commit = staged
                .repo
                .store()
                .get_commit(id)
                .map_err(|error| store_error(&error))?;
            for parent in commit.parent_ids() {
                // A parent already hidden at B is a valid explicit parent:
                // staging may expose it, making it part of New itself.
                if !new.contains(parent)
                    && base.is_visible(&commit_id(parent))?
                    && !head.is_visible(&commit_id(parent))?
                {
                    moved.push(Moved::ParentHidden {
                        parent: commit_id(parent),
                        of: commit_id(id),
                    });
                }
            }
        }
        Ok(())
    }

    /// Re-run the release finishing code, not merely the original B→P delta.
    fn check_retention(
        &self,
        base: &Repo,
        head: &Repo,
        moved: &mut Vec<Moved>,
    ) -> Result<(), JjError> {
        for guard in &self.releases {
            let repo = self.retention_base(base, head, &guard.at)?;
            let written_id =
                JjCommitId::try_from_hex(guard.expected.commit.as_str()).ok_or_else(|| {
                    JjError::Revision {
                        revision: guard.expected.commit.as_str().to_owned(),
                        detail: "the staged write has no hex commit id".to_owned(),
                    }
                })?;
            let mut tx = repo.repo.start_transaction();
            let written = repo
                .repo
                .store()
                .get_commit(&written_id)
                .map_err(|error| store_error(&error))?;
            block_on(tx.repo_mut().add_head(&written)).map_err(|error| store_error(&error))?;
            let source = guard
                .source
                .as_ref()
                .map(|id| repo.commit(id.as_str()))
                .transpose()?;
            let write = ReleaseWrite {
                source: guard.source.as_ref(),
                parents: &guard.parents,
                measured: Measured::WithoutCarriers(&[]),
                message: None,
                bookmark: guard.bookmark.as_deref(),
                publish_remote: guard.remote.as_deref(),
                earlier: &guard.earlier,
                operation: "",
            };
            let (_, now) = finish_release_changes(
                &repo,
                tx,
                &write,
                BuiltRelease {
                    written,
                    source,
                    unions: guard.expected.unions.clone(),
                },
                guard.sweep_earlier,
            )?;
            moved.extend(changed_retention(&guard.expected, &now));
        }
        Ok(())
    }

    /// Replay the prefix on H for retention checks, preserving rewrite history.
    /// A first write needs no preview operation: H is already its loaded base.
    fn retention_base(&self, base: &Repo, head: &Repo, at: &OperationId) -> Result<Repo, JjError> {
        let repo = if at == &self.base {
            Arc::clone(&head.repo)
        } else {
            let prefix = self.load(at, Signing::AsUser)?;
            let mut preview = head.repo.start_transaction();
            block_on(preview.merge_operation(base.repo.operation(), prefix.repo.operation()))
                .map_err(|error| staging_error(&error))?;
            block_on(preview.repo_mut().rebase_descendants())
                .map_err(|error| native_store_error(&error, head.repo.store()))?;
            block_on(preview.write("knives: check staged retention"))
                .map_err(|error| staging_error(&error))?
                .leave_unpublished()
        };
        // A preview's commits are read through `head`'s store, so through the
        // backend `head` found its parents flag for.
        Ok(Repo {
            repo,
            path: self.path.clone(),
            concealed: None,
            rewritten_parents: head.rewritten_parents,
            in_memory: OnceLock::new(),
        })
    }
}

/// Name each commit whose keep, abandon or hide decision changed, rather than
/// attributing a new keeper of an old release to the new, still-hidden write.
fn changed_retention(then: &ReleaseWritten, now: &ReleaseWritten) -> Vec<Moved> {
    let mut changed = BTreeSet::new();
    if then.replaced != now.replaced {
        changed.extend(
            then.replaced
                .iter()
                .chain(&now.replaced)
                .map(|source| source.commit.clone()),
        );
    }
    for commit in then.abandoned_earlier.iter().chain(&now.abandoned_earlier) {
        if then.abandoned_earlier.contains(commit) != now.abandoned_earlier.contains(commit) {
            changed.insert(commit.clone());
        }
    }
    for hidden in then.hidden.iter().chain(&now.hidden) {
        if then.hidden.contains(hidden) != now.hidden.contains(hidden) {
            changed.insert(hidden.commit.clone());
        }
    }
    changed
        .into_iter()
        .map(|commit| Moved::Retention { commit })
        .collect()
}

/// Show a bookmark's exact comparison target without exposing debug syntax,
/// as [`Moved::line`] reads it: `<name> names <shown> now`. A name that is
/// absent names no commit, and a conflicted one names several.
fn shown_target(target: &RefTarget) -> String {
    if target.is_absent() {
        "no commit".to_owned()
    } else if let Some(id) = target.as_normal() {
        short_id(&id.hex()).to_owned()
    } else {
        "several commits".to_owned()
    }
}

/// Every local bookmark and workspace the tentative landing, not just the
/// original staged delta, would move must still hold its base preimage.
fn landing_moves(base: &Repo, head: &Repo, landed: &MutableRepo) -> Vec<Moved> {
    let mut moved = Vec::new();
    for (name, _) in jj_lib::refs::diff_named_ref_targets(
        head.repo.view().local_bookmarks(),
        landed.view().local_bookmarks(),
    ) {
        let then = base.repo.view().get_local_bookmark(name);
        let now = head.repo.view().get_local_bookmark(name);
        if then != now {
            moved.push(Moved::Bookmark {
                name: name.as_str().to_owned(),
                then: shown_target(then),
                now: shown_target(now),
            });
        }
    }
    for (workspace, _) in jj_lib::refs::diff_named_commit_ids(
        head.repo.view().wc_commit_ids(),
        landed.view().wc_commit_ids(),
    ) {
        if base.repo.view().get_wc_commit_id(workspace)
            != head.repo.view().get_wc_commit_id(workspace)
        {
            moved.push(Moved::WorkingCopy {
                workspace: workspace.as_str().to_owned(),
            });
        }
    }
    moved
}

/// Commits visible below `wanted` but not `unwanted`, using the staged index.
fn visible_difference(
    repo: &Repo,
    wanted: &HashSet<JjCommitId>,
    unwanted: &HashSet<JjCommitId>,
) -> Result<HashSet<JjCommitId>, JjError> {
    let wanted: Vec<_> = wanted.iter().cloned().collect();
    let unwanted: Vec<_> = unwanted.iter().cloned().collect();
    let set =
        walk_revs(repo.repo.as_ref(), &wanted, &unwanted).map_err(|error| staging_error(&error))?;
    collect_stream(set.stream())
        .into_iter()
        .map(|entry| entry.map_err(|error| staging_error(&error)))
        .collect()
}

/// An operation, index or view error while staging or checking a landing.
fn staging_error(error: &dyn std::fmt::Display) -> JjError {
    JjError::Parse {
        detail: format!("could not stage or land the release write: {error}"),
    }
}

#[derive(Debug, Error)]
pub enum JjError {
    #[error("could not open jj repository at {path}: {detail}")]
    Open { path: String, detail: String },
    #[error("could not open jj repository at {path}: {detail}\n{}", ref_lock::Advice(.lock))]
    OpenRefLocked {
        path: String,
        detail: String,
        lock: PathBuf,
    },
    #[error(
        "workspace {workspace} belongs to repository {actual}, not configured repository {expected}"
    )]
    WorkspaceRepositoryMismatch {
        workspace: PathBuf,
        expected: PathBuf,
        actual: PathBuf,
    },
    #[error(
        "workspace {workspace} is named {actual}, but the requested branch requires {expected}"
    )]
    WorkspaceNameMismatch {
        workspace: PathBuf,
        expected: WorkspaceName,
        actual: WorkspaceName,
    },

    #[error("could not resolve revision `{revision}`: {detail}")]
    Revision { revision: String, detail: String },
    /// A read that failed in a repository that opened: what it read, and
    /// why it could not. Never a revision that does not resolve
    /// ([`Repo::held_commit`]).
    #[error("could not read {what}: {detail}")]
    Read { what: String, detail: String },
    #[error("reference `{name}` is absent or conflicted")]
    RefTarget { name: String },
    #[error("command `{program}` failed ({status}): {stderr}")]
    Command {
        program: String,
        status: String,
        stderr: String,
    },
    #[error("could not run `{program}`: {detail}")]
    Process { program: String, detail: String },
    #[error("the landed probe for `{branch}` panicked")]
    ProbePanic { branch: String },
    #[error("could not parse command output: {detail}")]
    Parse { detail: String },
    #[error("commit {commit} is immutable: pinned by {pin}")]
    Immutable { commit: String, pin: String },
    #[error("commit {commit} is still named by bookmark {bookmark}")]
    Bookmarked { commit: String, bookmark: String },
    #[error(
        "commit {commit} is not rewritten: the working copy of workspace {} rests on a \
         commit above it, which the rewrite would move",
        .workspaces.join(", ")
    )]
    WorkingCopyAbove {
        commit: String,
        workspaces: Vec<String>,
    },
    /// The `immutable_heads()` a release rebase's move runs under holds a
    /// root of what the move would rewrite, as jj's `rebase` refuses it
    /// ([`Stage::rebase_branch_onto`]).
    #[error(
        "Commit {commit} is immutable: the immutable_heads() the rebase runs under, {rule}, \
         holds it, so nothing moved"
    )]
    RebaseImmutable { commit: String, rule: String },
    /// knives' fetch could not take the release writes the publish remote
    /// keeps ([`crate::ledger_retention::take_published`]).
    #[error("could not take the release writes {remote} keeps: {detail}")]
    Published { remote: String, detail: String },
}

/// Bound the passive operation walk so status stays proportional to current work.
pub const MAX_ACTIVITY_OPS: usize = 200;

/// Bound the walk of this clone's operation log that reads its own history.
///
/// That walk ([`walk_operations`]) reads whether this clone kept a commit
/// visible before it hid it ([`Repo::local_abandonment`]). It reads back from
/// an abandon to the correction that follows it, not the recent work that
/// [`MAX_ACTIVITY_OPS`] bounds: in a checkout that several sessions share,
/// every jj command of each session and every snapshot of its working copy
/// is an operation, so a few hundred can run in that time, and a walk
/// bounded at a few hundred would leave the correction of a write abandoned
/// the day before unproven. Ten thousand leaves room for days of that work.
/// Each operation read costs a read of its record and of its view, whose
/// heads are read once each across the walk, so the walk stays a bounded
/// read where an unbounded one would read the whole history of a long-lived
/// clone.
pub const MAX_HISTORY_OPS: usize = 10_000;

#[derive(Debug)]
#[allow(
    clippy::struct_field_names,
    reason = "`repo` is the jj-lib repository this reading wraps, as every method names it"
)]
pub struct Repo {
    repo: Arc<ReadonlyRepo>,
    path: PathBuf,
    /// The hidden commit this reading takes for one the repository does not
    /// hold ([`Self::concealing`]); `None` for every other reading.
    concealed: Option<JjCommitId>,
    /// Whether jj-lib's git backend may read a commit of this reading with
    /// other parents than the index holds for it, as far as a cheap check can
    /// tell when this reading loads: git lists shallow roots, the backend
    /// applies a replacement, or the repository holds any `refs/replace/` ref
    /// ([`backend_may_rewrite_parents`]). [`Self::change_ids_between`] then
    /// walks the commits rather than read the index.
    rewritten_parents: bool,
    /// This reading with the commit store that keeps what it writes in
    /// memory, loaded at the first [`Self::scratched`] and kept for the next.
    in_memory: OnceLock<Box<Self>>,
}

/// Working-copy moves for the requested workspaces and the walk's coverage.
///
/// Read-only commands on a clean tree write no operation, and mutations that do
/// not move a working copy cannot be attributed to a workspace. This remains a
/// descriptive observation, never a liveness guarantee.
#[derive(Debug, Default)]
pub struct WorkspaceActivity {
    pub moves: BTreeMap<WorkspaceName, jiff::Timestamp>,
    /// The end time of the oldest visited operation, unless the whole op log was
    /// consumed. A bounded walk must carry this witness so callers never call
    /// an unsearched past "never".
    pub horizon: Option<jiff::Timestamp>,
}

/// Local evidence for whether an exact commit was abandoned, read from
/// operation views rather than operation descriptions or git refs
/// ([`Repo::local_abandonment`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalAbandonment {
    /// The current view still keeps the commit visible.
    Visible,
    /// An earlier view kept it visible and the current view hides it.
    Abandoned,
    /// No view of the whole operation history, read back to the root
    /// operation through every parent of each merge, kept it visible.
    NeverVisible,
    /// The walk read [`MAX_HISTORY_OPS`] operations before it found a view
    /// that kept the commit visible or read every operation.
    Unknown,
}

/// Where a revision's own change starts (spec R6), before the release is
/// known ([`Repo::change_base`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeBase {
    /// The trunk does not contain the revision: its fork point with the
    /// trunk ([`Repo::fork_point`]).
    Fork(CommitId),
    /// The trunk contains the revision. A release that reaches it carries
    /// it by ancestry; otherwise how the trunk took it in gives its base
    /// ([`Repo::taken_in`]).
    Contained,
}

/// How the trunk took in a revision that it contains (spec R6)
/// ([`Repo::taken_in`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakenIn {
    /// By a merge commit, also through another branch: the revision's fork
    /// point with that merge's first parent.
    Merged(CommitId),
    /// The revision's tip is on the trunk's first-parent line, as after a
    /// fast-forward or a direct push: the history does not record where the
    /// revision began, so what a release holds gives its base
    /// ([`Repo::line_base`]).
    OnTrunkLine,
}

/// The most members that change one file whose orders knives reads
/// ([`Repo::reference_hold`]).
///
/// That is at most 8! = 40,320 orders before the states repeat. Where more
/// members change a file, it is undecided ([`Undecided::Bound`]), never
/// carried.
pub const MAX_ORDERED_MEMBERS: usize = 8;

/// Maximum commits inspected for one member-base origin certificate.
pub const MAX_ORIGIN_COMMITS: usize = 4096;

/// Steps the cut-only proof takes at most ([`PlacementLimit::Steps`]).
pub const MAX_PLACEMENT_STEPS: usize = 4096;

/// Lines a file of the cut-only proof holds at most
/// ([`PlacementLimit::Lines`]).
pub const MAX_PLACEMENT_LINES: usize = 2048;

/// Which bound ended the cut-only proof ([`Undecided::PlacementBound`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementLimit {
    /// A file it reads has more than [`MAX_PLACEMENT_LINES`] lines.
    Lines,
    /// It took more than [`MAX_PLACEMENT_STEPS`] steps.
    Steps,
}

/// Whether a subject carries a file of a fix by hand whose reference is a
/// recorded write, off the two fast paths, by the order rule
/// ([`Repo::reference_hold`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReferenceHold {
    /// The subject holds the fix there.
    Carried,
    /// Not carried: a lacked fix, which `--allow-drop` states.
    Lacked,
    /// Not carried: the subject lacks lines of the fix there, and the own
    /// commits of a member change each of them, the member each loss names.
    /// A line of the fix is lost as a line of another member that a
    /// member's own commits change is: no drop, so `--allow-drop` does not
    /// state it, and `--allow-loss` records it.
    Lost(Vec<FixLineLoss>),
    /// Nothing here reads whether the subject carries it, and why: no
    /// waiver states it.
    Undecided(Undecided),
}

/// The lines of a fix by hand at one file that a subject lacks and that the
/// own commits of one member change ([`ReferenceHold::Lost`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixLineLoss {
    /// The member, as the caller named it.
    pub member: String,
    /// The member's tip.
    pub commit: CommitId,
    /// Each line of the fix's own change that the subject lacks and the
    /// member's commits change, read as a member's own line is
    /// ([`own_lines::Lost`]): an added line at its number in the adopt's
    /// file, a removed line at its number in the baseline's.
    pub lines: Vec<own_lines::Lost>,
}

/// Why knives cannot read whether a subject carries a file of a fix by hand
/// ([`ReferenceHold::Undecided`]).
///
/// Each member is named as the caller named it, and the members are given
/// in the order of their names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undecided {
    /// The clean orders of the members' changes give different files: each
    /// file once, in ascending order of its text.
    Ambiguous(Vec<OrderResult>),
    /// No order is clean and none shows the fix undone: for any reader but a
    /// cut's, and for a cut where the file is not text of one mode or a
    /// branch of the cut-only proof finds no placement that keeps the fix
    /// intact. The members changing the file.
    NoCleanOrder(Vec<String>),
    /// More than [`MAX_ORDERED_MEMBERS`] members change the file: those
    /// members.
    Bound(Vec<String>),
    /// No order is clean, none shows the fix undone, the file is text of one
    /// mode, and the cut-only proof cannot start, because the line origins of
    /// a member's base are not proved: the members changing the file, and
    /// the first such member.
    UnprovenOrigin(Vec<String>, UnprovenOrigin),
    /// No order is clean, none shows the fix undone, and a complete
    /// placement of the cut-only proof gives a file other than the cut's:
    /// the members changing the file, and that placement.
    Placements(Vec<String>, Placements),
    /// No order is clean, none shows the fix undone, and the cut-only proof
    /// reached a bound: the members changing the file, and that bound.
    PlacementBound(Vec<String>, PlacementLimit),
}

/// A member whose base's line origins are not proved
/// ([`Undecided::UnprovenOrigin`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnprovenOrigin {
    /// The member, as the caller named it.
    pub member: String,
    /// Its base, where that is one commit.
    pub base: Option<CommitId>,
    /// Why that base's origins are not proved.
    pub gap: OriginGap,
}

/// Why a member base's line origins are not proved ([`UnprovenOrigin`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginGap {
    /// The adopt is measured against the automerge of its parents, which no
    /// commit holds.
    Automerge,
    /// The adopt is measured against `write`, the write it replaced, rebuilt
    /// on the adopt's members, which no commit holds.
    Rebuilt { write: CommitId },
    /// The base is not one commit.
    NoBaseCommit,
    /// The base's file differs from the baseline commit's.
    FileDiffers { baseline: CommitId },
    /// `at`, a commit between the base and the baseline commit, holds a
    /// different file.
    PathChanges { baseline: CommitId, at: CommitId },
    /// `at`, a commit the base comes from, does not descend from the
    /// baseline commit.
    NotFromBaseline { baseline: CommitId, at: CommitId },
    /// More than [`MAX_ORIGIN_COMMITS`] commits lie between the base and the
    /// baseline commit.
    Bound { baseline: CommitId },
}

/// A complete placement of the cut-only proof whose file differs from the
/// cut's ([`Undecided::Placements`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placements {
    /// The order in which that placement applies the members, by name.
    pub order: Vec<String>,
    /// The first line, counted from 1, where its file and the cut's differ.
    pub line: usize,
    /// Its line there, where it has one.
    pub placed: Option<String>,
    /// The cut's line there, where it has one.
    pub held: Option<String>,
    /// The member order of a placement that gives the cut's file, where the
    /// proof reached one.
    pub matched: Option<Vec<String>>,
    /// Whether the proof read every placement, so that no `matched` means no
    /// placement gives the cut's file.
    pub exhaustive: bool,
}

/// A file that clean complete orders of the members' changes give
/// ([`Undecided::Ambiguous`]), ordered by the text of its value first.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct OrderResult {
    /// The file: `absent`, or `<kind> <mode> <id>` ([`value_text`]).
    pub value: String,
    /// How many clean complete orders give it.
    pub orders: u64,
    /// The smallest of those orders, compared member by member by name: the
    /// members' names in the order applied.
    pub first: Vec<String>,
}

/// One member's change at a path ([`Repo::file_changes`]).
struct FileChange<'a> {
    name: &'a str,
    /// The member's tip.
    commit: CommitId,
    /// Its index among the members whose tip the reference's history does
    /// not hold.
    member: usize,
    /// The indices there of the members that it is built on: those whose
    /// tip is an ancestor of its own.
    built_on: Vec<usize>,
    /// Its base there, `None` where it cannot be read
    /// ([`Repo::shared_base_value`]).
    base: Option<MergedTreeValue>,
    /// The sole commit that supplies the base, if there is exactly one.
    base_commit: Option<JjCommitId>,
    at_tip: MergedTreeValue,
}

/// A file a clean complete order gives from a state of an [`OrderWalk`]:
/// the file, how many such orders give it, and the smallest of them by
/// name, the indices of its changes in the order applied.
type OrderEnd = (Option<TreeValue>, u64, Vec<usize>);

/// The depth-first walk of the orders of the members' changes at one path
/// ([`Repo::hold_of`]), memoised on each state, the changes applied and the
/// value after them, so no state is explored twice and the counts stay
/// exact. A state's ends do not depend on where the walk started, so one
/// memo serves every start ([`Self::fix_undone`]).
struct OrderWalk<'r> {
    repo: &'r Repo,
    path: &'r RepoPath,
    /// Each change, from its member's base to its tip, in the order of the
    /// members' names.
    steps: &'r [Diff<MergedTreeValue>],
    /// For each change, by bit, the changes of the members that it is built
    /// on: it comes after each of them.
    after: &'r [u32],
    memo: HashMap<(u32, MergedTreeValue), std::rc::Rc<[OrderEnd]>>,
}

impl OrderWalk<'_> {
    /// The files that the clean complete orders give from `value`, after
    /// the changes `applied` (by bit), each once with the count of those
    /// orders and the smallest of the rest of them. The changes are tried in
    /// the order of the members' names, so the first that reaches a file
    /// starts its smallest order.
    fn ends(
        &mut self,
        applied: u32,
        value: MergedTreeValue,
    ) -> Result<std::rc::Rc<[OrderEnd]>, JjError> {
        if applied == (1 << self.steps.len()) - 1 {
            // Every step resolved, so the value is a file, or nothing.
            let ends: Vec<OrderEnd> = value
                .into_resolved()
                .map_or_else(|_| Vec::new(), |end| vec![(end, 1, Vec::new())]);
            return Ok(ends.into());
        }
        let key = (applied, value);
        if let Some(ends) = self.memo.get(&key) {
            return Ok(std::rc::Rc::clone(ends));
        }
        let mut ends: Vec<OrderEnd> = Vec::new();
        let (steps, after) = (self.steps, self.after);
        for (next, (step, built_on)) in steps.iter().zip(after).enumerate() {
            let bit = 1 << next;
            if applied & bit != 0 || built_on & !applied != 0 {
                continue;
            }
            let Some(stepped) = self.step(&key.1, step)? else {
                continue;
            };
            for (end, orders, rest) in self.ends(applied | bit, stepped)?.iter() {
                match ends.iter_mut().find(|(known, ..)| known == end) {
                    Some((_, total, _)) => *total += orders,
                    None => ends.push((
                        end.clone(),
                        *orders,
                        std::iter::once(next).chain(rest.iter().copied()).collect(),
                    )),
                }
            }
        }
        let ends: std::rc::Rc<[OrderEnd]> = ends.into();
        self.memo.insert(key, std::rc::Rc::clone(&ends));
        Ok(ends)
    }

    /// `value` with `step`, one member's change, merged in: one `Merge` with
    /// `value` and the member's tip as sides and its base as the base,
    /// resolved as jj-lib resolves a file conflict, the trivial merge and
    /// then the line merge of the contents ([`resolve_file_values`]), the
    /// line merge that `git merge-file` reads. `None` where a conflict
    /// remains: the order ends there.
    fn step(
        &self,
        value: &MergedTreeValue,
        step: &Diff<MergedTreeValue>,
    ) -> Result<Option<MergedTreeValue>, JjError> {
        let merged = Merge::from_diffs(value.clone(), [step.clone()]).flatten();
        let resolved = block_on(resolve_file_values(
            self.repo.repo.store(),
            self.path,
            merged,
        ))
        .map_err(|error| store_error(&error))?;
        Ok(resolved.is_resolved().then_some(resolved))
    }

    /// Whether the fix by hand of `adopt` is shown undone at the path, the
    /// mirror of the carry rule, where the walk from the reference's file
    /// found no clean order. A start value shows it where both hold: some
    /// order of the changes is clean from that start and every clean
    /// complete order gives `held`, the subject's value; and no member's
    /// change, read against that same start, touches the fix's lines
    /// ([`own_lines::touches_change`]): no hunk of the line diff from the
    /// start's file to the subject's file, the members' changes that the
    /// clean orders give, touches a hunk of the line diff from the start's
    /// file to the adopt's file, the fix's hunks. Each hunk is a half-open
    /// range of the start's lines, an insertion the empty range at its
    /// place, and two touch where they overlap or meet at an end, so an
    /// insertion at a place touches any hunk that starts or ends there and
    /// two adjacent hunks touch. Then the fix's lines in the subject
    /// are the baseline's own, reverted whole. Where `held` equals the start
    /// verbatim, no net member change touched anything, so the fix is
    /// reverted whole. Otherwise, where any of the start, the adopt or
    /// `held` is not a regular file (absent, a symlink, a submodule or a
    /// directory, [`Self::file`]), or both the adopt and `held` change the
    /// executable bit from the start, the member change touched the entry
    /// itself, so that start shows nothing. The start values are those of
    /// `baseline`, the baseline the adopt's fix is measured against, at the
    /// path: its value where it holds one there, else each side of the
    /// conflict it holds there (its added terms); a value equal to the
    /// adopt's is never used, so a resolution that kept one side verbatim is
    /// not shown undone by that side. The baseline is read only when needed;
    /// a cut shares that read with its unique-result proof. The files' bytes
    /// are read only for a start whose orders give `held`. A subject that
    /// leaves the path conflicted is never shown so:
    /// every clean order gives a value with no conflict.
    ///
    /// A member that touches the fix's lines leaves the file undecided: no
    /// reading of lines can tell, inside a line that a member changed too,
    /// whether the fix's part of it survived, and a person settles it.
    ///
    /// Only one member is read so: where the walk holds two or more changes
    /// (two or more members that the reference does not hold change the
    /// file), no start shows the fix undone, and the file stays undecided.
    /// The touch test reads the members' net change, and with two or more
    /// members their touches of the fix's lines can cancel in it, whether
    /// or not one is built on another: a lower member can change a fix's
    /// line and an upper one put it back, and two unrelated members on
    /// different bases can do the same, one order of them clean. So the
    /// established loss is read where exactly one member changes the file:
    /// its change applies cleanly onto a baseline value that differs from
    /// the adopt's and gives `held` exactly, and it does not touch the fix's
    /// lines. This is checked before any start is read.
    fn fix_undone(
        &mut self,
        held: &MergedTreeValue,
        (adopt, baseline, cached): (&CommitId, ResolutionBaseline<'_>, Option<&MergedTreeValue>),
    ) -> Result<bool, JjError> {
        if self.steps.len() != 1 {
            return Ok(false);
        }
        let Some(held) = held.as_resolved() else {
            return Ok(false);
        };
        let adopted = path_value_at(&self.repo.commit(adopt.as_str())?.tree(), self.path)?;
        let uncached;
        let based = if let Some(cached) = cached {
            cached
        } else {
            uncached = path_value_at(&baseline_tree(self.repo, baseline)?, self.path)?;
            &uncached
        };
        let mut shown = Vec::new();
        for side in based.adds() {
            if adopted.as_resolved() == Some(side) {
                continue;
            }
            if let [(end, ..)] = &*self.ends(0, Merge::resolved(side.clone()))?
                && end == held
            {
                shown.push(side);
            }
        }
        if shown.is_empty() {
            return Ok(false);
        }
        if shown.contains(&held) {
            return Ok(true);
        }
        let (Some((adopted_exec, adopted_text)), Some((held_exec, held_text))) = (
            self.file(adopted.as_resolved().and_then(Option::as_ref))?,
            self.file(held.as_ref())?,
        ) else {
            return Ok(false);
        };
        for side in shown {
            let Some((start_exec, start_text)) = self.file(side.as_ref())? else {
                continue;
            };
            if start_exec != adopted_exec && held_exec != start_exec {
                continue;
            }
            if !own_lines::touches_change(&start_text, &adopted_text, &held_text) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The executable bit and bytes of `value` at the path where it is one
    /// regular file, read through the store; `None` for anything else:
    /// nothing there, a symlink, a submodule or a directory.
    fn file(&self, value: Option<&TreeValue>) -> Result<Option<(bool, Vec<u8>)>, JjError> {
        let Some(TreeValue::File { id, executable, .. }) = value else {
            return Ok(None);
        };
        let content = file_content(self.repo.repo.store(), self.path, id)
            .map_err(|error| store_error(&error))?;
        Ok(Some((*executable, content.unwrap_or_default())))
    }
}

/// The files the cut-only proof reads, each text of one mode
/// ([`Repo::cut_proof_files`]).
struct CutProofFiles {
    baseline: Vec<u8>,
    adopted: Vec<u8>,
    reference: Vec<u8>,
    held: Vec<u8>,
    /// Each member's base and tip.
    members: Vec<(Vec<u8>, Vec<u8>)>,
}

/// Read only resolved regular text files; other entry types do not prove a
/// unique line resolution.
fn resolved_text_file(
    repo: &Repo,
    path: &RepoPath,
    value: &MergedTreeValue,
) -> Result<Option<(bool, Vec<u8>)>, JjError> {
    let Some(Some(TreeValue::File { id, executable, .. })) = value.as_resolved() else {
        return Ok(None);
    };
    let Some(content) =
        file_content(repo.repo.store(), path, id).map_err(|error| store_error(&error))?
    else {
        return Ok(None);
    };
    if own_lines::is_binary(&content) {
        return Ok(None);
    }
    Ok(Some((*executable, content)))
}

/// For each of `changes`, by bit, the changes of the members that it is
/// built on, which it comes after in every order ([`OrderWalk::after`]).
fn built_on_masks(changes: &[FileChange<'_>]) -> Vec<u32> {
    changes
        .iter()
        .map(|change| {
            changes
                .iter()
                .enumerate()
                .filter(|(_, below)| change.built_on.contains(&below.member))
                .fold(0, |mask, (index, _)| mask | (1 << index))
        })
        .collect()
}

/// Each file of `several`, the ends of the clean complete orders of
/// `changes` that give different files, as an ambiguous refusal names it
/// ([`Undecided::Ambiguous`]): its value's text ([`value_text`]), the count
/// of those orders, and the smallest of them by the members' names, in
/// ascending order of that text.
fn order_results(several: &[OrderEnd], changes: &[FileChange<'_>]) -> Vec<OrderResult> {
    let mut results: Vec<OrderResult> = several
        .iter()
        .map(|(end, orders, first)| OrderResult {
            value: value_text(end.as_ref()),
            orders: *orders,
            first: first
                .iter()
                .filter_map(|&index| changes.get(index))
                .map(|change| change.name.to_owned())
                .collect(),
        })
        .collect();
    results.sort_unstable();
    results
}

/// The hold that the cut-only proof gives for a file that `changes` change,
/// whose files are text of one mode and whose members' origins are proved:
/// carried where `proof` carries it, the placement that gives a different
/// file with its members named ([`Undecided::Placements`]), the bound
/// ([`Undecided::PlacementBound`]), and otherwise no clean order
/// ([`Undecided::NoCleanOrder`]).
fn cut_proof_hold(
    proof: Result<(), placement::Refusal>,
    changes: &[FileChange<'_>],
) -> ReferenceHold {
    let names = || -> Vec<String> {
        changes
            .iter()
            .map(|change| change.name.to_owned())
            .collect()
    };
    let order_of = |order: Vec<usize>| -> Vec<String> {
        order
            .into_iter()
            .filter_map(|index| changes.get(index))
            .map(|change| change.name.to_owned())
            .collect()
    };
    match proof {
        Ok(()) => ReferenceHold::Carried,
        Err(placement::Refusal::Differ(difference)) => {
            ReferenceHold::Undecided(Undecided::Placements(
                names(),
                Placements {
                    order: order_of(difference.order),
                    line: difference.line,
                    placed: difference.placed,
                    held: difference.held,
                    matched: difference.matched.map(order_of),
                    exhaustive: difference.exhaustive,
                },
            ))
        }
        Err(placement::Refusal::Bound(limit)) => {
            ReferenceHold::Undecided(Undecided::PlacementBound(names(), limit))
        }
        Err(placement::Refusal::Conflict | placement::Refusal::Uncertified(_)) => {
            ReferenceHold::Undecided(Undecided::NoCleanOrder(names()))
        }
    }
}

/// A file that a clean order gives, as an undecided refusal names it
/// ([`OrderResult::value`]): `absent`, or `<kind> <mode> <id>`, its kind
/// (`file`, `symlink`, `submodule` or `tree`), its git mode, and 12 hex
/// characters of its object id.
fn value_text(value: Option<&TreeValue>) -> String {
    let (kind, mode, id) = match value {
        None => return "absent".to_owned(),
        Some(TreeValue::File { id, executable, .. }) => (
            "file",
            if *executable { "100755" } else { "100644" },
            id.hex(),
        ),
        Some(TreeValue::Symlink(id)) => ("symlink", "120000", id.hex()),
        Some(TreeValue::GitSubmodule(id)) => ("submodule", "160000", id.hex()),
        Some(TreeValue::Tree(id)) => ("tree", "040000", id.hex()),
    };
    format!("{kind} {mode} {}", short_id(&id))
}

impl Repo {
    /// Whether this workspace's working copy is stale in the sense `jj` itself
    /// refuses to run: its checked-out tree no longer matches what the repository
    /// says its working-copy commit is.
    ///
    /// This tool reads through jj-lib, so it answered happily while `jj`
    /// errored; the detectors replay commits onto the trunk, and a working copy
    /// that does not match the repository can invalidate their conclusions with
    /// nothing said. Observed on a managed checkout, which reported normally
    /// while every `jj` command in it failed.
    ///
    /// The rule is jj's, not a stricter one: a working copy is stale when the
    /// operation moved on AND the working-copy commit's tree differs from the
    /// tree the working copy last checked out. Comparing operation ids alone
    /// flags every workspace after any operation made from elsewhere, including
    /// `knives sync`'s own `--ignore-working-copy` fetch, which touches neither.
    ///
    /// Reads the recorded checkout state only. It does not snapshot, which matters:
    /// these repositories are worked concurrently, and snapshotting another agent's
    /// working copy would be a mutation.
    pub fn stale_working_copy(&self, path: &Path) -> Option<String> {
        let settings =
            UserSettings::from_config_and_home_dir(StackedConfig::with_defaults(), None).ok()?;
        let working_copy = LocalWorkingCopy::load(
            self.repo.store().clone(),
            path.to_owned(),
            path.join(".jj/working_copy"),
            &settings,
        )
        .ok()?;
        let recorded = working_copy.operation_id();
        let current = self.repo.operation().id();
        if recorded == current {
            return None;
        }
        let Some(wc_commit) = self
            .repo
            .view()
            .get_wc_commit_id(working_copy.workspace_name())
        else {
            return Some(format!(
                "workspace {} has no working-copy commit in the repository view (forgotten \
                 while its directory remained?); `jj workspace forget` or re-add it in {}",
                working_copy.workspace_name().as_symbol(),
                path.display()
            ));
        };
        let checked_out = working_copy.tree().ok()?.tree_ids().clone();
        let expected = self
            .repo
            .store()
            .get_commit(wc_commit)
            .ok()
            .map(|commit| commit.tree_ids().clone());
        if expected.as_ref() == Some(&checked_out) {
            return None;
        }
        Some(format!(
            "working copy is stale (recorded at operation {}, repository is at {}); \
             run `jj workspace update-stale` in {}",
            short_id(&recorded.hex()),
            short_id(&current.hex()),
            path.display()
        ))
    }

    /// Open the repository at its head operation to read it, or to build
    /// scratch commits that are dropped: signing stays off ([`Signing::Off`]).
    pub fn open(path: &Path) -> Result<Self, JjError> {
        Self::load(path, Signing::Off, None)
    }

    /// The checkout this repository was opened from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// This reading, which takes `commit`, a hidden commit, for one the
    /// repository does not hold: every lookup of it, by its id or by a prefix
    /// of it, fails as the lookup of a commit the repository does not hold
    /// fails ([`JjError::Revision`]), so every reader of this reading reads
    /// it as such a commit. No view keeps a hidden commit visible, so no
    /// head's history reaches it, and only a lookup of its id can. Nothing
    /// else of the reading changes, and no other reading takes it so.
    pub fn concealing(self, commit: &CommitId) -> Result<Self, JjError> {
        let concealed = self.commit(commit.as_str())?.id().clone();
        Ok(Self {
            concealed: Some(concealed),
            // A reading loaded before the concealment would not take it.
            in_memory: OnceLock::new(),
            ..self
        })
    }

    /// Whether `commit` is visible: an ancestor of one of the view's heads. A
    /// hidden (abandoned) commit still resolves by id, so resolving says
    /// nothing about this.
    pub fn is_visible(&self, commit: &CommitId) -> Result<bool, JjError> {
        let id = self.commit(commit.as_str())?.id().clone();
        for head in self.repo.view().heads() {
            if self.backend_is_ancestor(&id, head)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether this repository kept `commit` visible before hiding it.
    /// A hidden import alone proves no abandonment: only an earlier view
    /// with the exact commit under one of its heads does.
    ///
    /// The walk reads back from the loaded head through every parent of
    /// each operation, an operation that merges others included, each
    /// operation once and at most [`MAX_HISTORY_OPS`] of them
    /// ([`walk_operations`]): a view that kept the commit visible is
    /// evidence on whichever path the walk reaches it. The commit is visible
    /// where the head's view keeps it under one of its heads, abandoned
    /// where the view of another operation the walk reads does, never
    /// visible where the walk reads every operation back to the root
    /// operation without one, and unknown only where the bound ends the walk
    /// first. No operation description, bookmark or local retention ref is
    /// evidence.
    pub fn local_abandonment(&self, commit: &CommitId) -> Result<LocalAbandonment, JjError> {
        let id = self.commit(commit.as_str())?.id().clone();
        let head = self.repo.operation();
        // Whether a head's history holds the commit is one answer in every
        // view that has that head, so each head is read once in the walk.
        let mut read: HashSet<JjCommitId> = HashSet::new();
        let walk = walk_operations(head, |operation| {
            let view = block_on(operation.view()).map_err(|error| JjError::Parse {
                detail: error.to_string(),
            })?;
            for kept in view.heads() {
                if read.insert(kept.clone()) && self.backend_is_ancestor(&id, kept)? {
                    return Ok(ControlFlow::Break(operation.id() == head.id()));
                }
            }
            Ok(ControlFlow::Continue(()))
        })?;
        Ok(match walk {
            OperationWalk::Ended(true) => LocalAbandonment::Visible,
            OperationWalk::Ended(false) => LocalAbandonment::Abandoned,
            OperationWalk::Complete => LocalAbandonment::NeverVisible,
            OperationWalk::Bounded => LocalAbandonment::Unknown,
        })
    }

    /// Open the repository at its head operation for a transaction that will
    /// be committed: the commits it writes are signed as the user's jj would
    /// sign them ([`Signing::AsUser`]).
    fn open_to_write(path: &Path) -> Result<Self, JjError> {
        Self::load(path, Signing::AsUser, None)
    }

    fn load(path: &Path, signing: Signing, at: Option<&Operation>) -> Result<Self, JjError> {
        Self::load_with(&Self::loader(path, signing)?, path, at)
    }

    /// [`Self::load`] through `loader`.
    fn load_with(
        loader: &RepoLoader,
        path: &Path,
        at: Option<&Operation>,
    ) -> Result<Self, JjError> {
        let open_error = |detail: String| JjError::Open {
            path: path.display().to_string(),
            detail,
        };
        let shallow = git_lists_shallow_roots(loader.store());
        let operation = at
            .cloned()
            .map_or_else(|| Self::head_operation(path, loader), Ok)
            .map_err(|error| native_open_error(&path.display(), &error, loader.store()))?;
        let repo =
            block_on(loader.load_at(&operation)).map_err(|error| open_error(error.to_string()))?;
        let rewritten_parents = backend_may_rewrite_parents(&repo, shallow);
        Ok(Self {
            repo,
            path: path.to_owned(),
            concealed: None,
            rewritten_parents,
            in_memory: OnceLock::new(),
        })
    }

    /// Load an unpublished or historical operation by id with one loader.
    fn load_operation(path: &Path, signing: Signing, id: &OperationId) -> Result<Self, JjError> {
        let loader = Self::loader(path, signing)?;
        let shallow = git_lists_shallow_roots(loader.store());
        let operation =
            block_on(loader.load_operation(id)).map_err(|error| staging_error(&error))?;
        let repo = block_on(loader.load_at(&operation)).map_err(|error| staging_error(&error))?;
        let rewritten_parents = backend_may_rewrite_parents(&repo, shallow);
        Ok(Self {
            repo,
            path: path.to_owned(),
            concealed: None,
            rewritten_parents,
            in_memory: OnceLock::new(),
        })
    }

    /// The head operation, as `RepoLoader::load_at_head` resolves it, except
    /// that divergent operations are merged by a loader that signs: the merge
    /// rebases commits and publishes them, whatever the load is for, and the
    /// jj CLI, which loads with the user's signing settings, signs them.
    fn head_operation(path: &Path, loader: &RepoLoader) -> Result<Operation, RepoLoaderError> {
        block_on(op_heads_store::resolve_op_heads(
            loader.op_heads_store().as_ref(),
            loader.op_store(),
            async |op_heads| -> Result<Operation, RepoLoaderError> {
                let writer = Self::loader(path, Signing::AsUser)
                    .map_err(|error| BackendError::Other(Box::new(error)))?;
                let (merged, _) = writer
                    .merge_operations(op_heads, None, Some("reconcile divergent operations"), [])
                    .await?;
                Ok(merged.operation().clone())
            },
        ))
    }

    fn loader(path: &Path, signing: Signing) -> Result<RepoLoader, JjError> {
        Self::loader_from(path, signing, &default_backend_factories())
    }

    fn loader_from(
        path: &Path,
        signing: Signing,
        factories: &StoreFactories,
    ) -> Result<RepoLoader, JjError> {
        let settings = repo_settings(path, signing)?;
        factories
            .load_repo(&settings, &path.join(".jj/repo"))
            .map_err(|error| JjError::Open {
                path: path.display().to_string(),
                detail: error.to_string(),
            })
    }

    /// A loader whose commit store keeps every object written through it in
    /// memory and reads the rest from git ([`scratch::ScratchBackend`]).
    fn scratch_loader(path: &Path) -> Result<RepoLoader, JjError> {
        let mut factories = default_backend_factories();
        factories.add_backend(
            GitBackend::NAME,
            Box::new(|settings, store_path| {
                let git = git_backend_settings(settings).map_err(BackendLoadError::new)?;
                Ok(Box::new(scratch::ScratchBackend::new(GitBackend::load(
                    &git, store_path,
                )?)))
            }),
        );
        Self::loader_from(path, Signing::Off, &factories)
    }

    /// The repository at its head operation, as [`Self::open`] opens it, with
    /// the commit store of [`Self::scratch_loader`]: for a reading whose
    /// transaction is dropped, never committed.
    fn open_scratch(path: &Path) -> Result<Self, JjError> {
        Self::load_with(&Self::scratch_loader(path)?, path, None)
    }

    /// This reading again, at the operation it was made at, with the commit
    /// store of [`Self::scratch_loader`]: a replay that only asks a question
    /// writes its commits there, and nothing of them reaches the repository.
    /// It loads no newer operation, so it merges none.
    fn scratch(&self) -> Result<Self, JjError> {
        let loader = Self::scratch_loader(&self.path)?;
        let operation =
            block_on(loader.load_operation(self.repo.op_id())).map_err(|error| JjError::Open {
                path: self.path.display().to_string(),
                detail: error.to_string(),
            })?;
        let scratch = Self::load_with(&loader, &self.path, Some(&operation))?;
        Ok(Self {
            concealed: self.concealed.clone(),
            ..scratch
        })
    }

    /// [`Self::scratch`], loaded once and kept, or this reading itself where
    /// it has that commit store already. A reading whose transaction is
    /// dropped runs on it whole: a tree or file it writes is then held only
    /// by that store, and every read of it goes through the same store.
    fn scratched(&self) -> Result<&Self, JjError> {
        if self
            .repo
            .store()
            .backend_impl::<scratch::ScratchBackend>()
            .is_some()
        {
            return Ok(self);
        }
        if let Some(loaded) = self.in_memory.get() {
            return Ok(loaded);
        }
        let loaded = self.scratch()?;
        Ok(self.in_memory.get_or_init(|| Box::new(loaded)))
    }

    /// Drops what the readings on [`Self::scratched`] wrote into memory: a
    /// loop of such readings calls it after each item, so memory does not
    /// grow with the loop. The next such reading loads the repository again.
    pub fn forget_scratch(&mut self) {
        drop(self.in_memory.take());
    }

    pub fn workspaces(&self) -> Result<Vec<(WorkspaceName, ChangeId)>, JjError> {
        self.repo
            .view()
            .wc_commit_ids()
            .iter()
            .map(|(name, commit)| {
                let commit =
                    self.repo
                        .store()
                        .get_commit(commit)
                        .map_err(|error| JjError::Open {
                            path: "commit store".to_owned(),
                            detail: error.to_string(),
                        })?;
                Ok((
                    WorkspaceName::new(name.as_str()),
                    ChangeId::new(commit.change_id().to_string()),
                ))
            })
            .collect()
    }

    /// Re-registers a workspace that `jj workspace forget` left on disk.
    ///
    /// The forgotten workspace's state points at the operation that last owned
    /// its working-copy commit. Reinstating everything `forget` removed from the
    /// view — the working-copy commit and, for a colocated workspace, the Git
    /// HEAD it had recorded — and advancing only the state operation preserves
    /// the files and change exactly as they were. Without the recorded HEAD,
    /// jj's next command in a colocated workspace reads HEAD from disk as if it
    /// had moved and replaces the working-copy commit, silently.
    pub fn reattach_workspace(
        &self,
        destination: &Path,
        expected_name: &WorkspaceName,
    ) -> Result<(), JjError> {
        let expected = Self::repository_store_path(&self.path)?;
        let actual = Self::repository_store_path(destination)?;
        if !crate::spelling::FileId::same(&actual, &expected) {
            return Err(JjError::WorkspaceRepositoryMismatch {
                workspace: destination.to_owned(),
                expected,
                actual,
            });
        }

        let settings = repo_settings(destination, Signing::Off)?;
        let mut workspace =
            load_workspace(destination, &settings).map_err(|error| JjError::Open {
                path: destination.display().to_string(),
                detail: error.to_string(),
            })?;
        let workspace_repo_path =
            crate::spelling::canonical(workspace.repo_path()).map_err(|error| JjError::Open {
                path: workspace.repo_path().display().to_string(),
                detail: error.to_string(),
            })?;
        if !crate::spelling::FileId::same(&workspace_repo_path, &expected) {
            return Err(JjError::WorkspaceRepositoryMismatch {
                workspace: destination.to_owned(),
                expected,
                actual: workspace_repo_path,
            });
        }
        let name = workspace.workspace_name().to_owned();
        if name.as_str() != expected_name.as_str() {
            return Err(JjError::WorkspaceNameMismatch {
                workspace: destination.to_owned(),
                expected: expected_name.clone(),
                actual: WorkspaceName::new(name.as_str()),
            });
        }
        let recorded = workspace.working_copy().operation_id().clone();
        let repo_loader = workspace.repo_loader();
        let operation =
            block_on(repo_loader.load_operation(&recorded)).map_err(|error| JjError::Open {
                path: destination.display().to_string(),
                detail: error.to_string(),
            })?;
        let historical =
            block_on(repo_loader.load_at(&operation)).map_err(|error| JjError::Open {
                path: destination.display().to_string(),
                detail: error.to_string(),
            })?;
        let commit = historical
            .view()
            .get_wc_commit_id(&name)
            .cloned()
            .ok_or_else(|| JjError::Open {
                path: destination.display().to_string(),
                detail: format!(
                    "workspace {} has no working-copy commit at its recorded operation",
                    name.as_symbol()
                ),
            })?;
        let git_head = historical.view().git_head(&name).clone();

        let mut transaction = self.repo.start_transaction();
        transaction.set_workspace_name(&name);
        transaction.repo_mut().set_git_head_target(&name, git_head);
        transaction
            .repo_mut()
            .set_wc_commit(name, commit)
            .map_err(|error| JjError::Open {
                path: destination.display().to_string(),
                detail: error.to_string(),
            })?;
        let updated =
            block_on(transaction.commit("re-registered forgotten workspace")).map_err(|error| {
                JjError::Open {
                    path: destination.display().to_string(),
                    detail: error.to_string(),
                }
            })?;
        let mutation =
            block_on(workspace.start_working_copy_mutation()).map_err(|error| JjError::Open {
                path: destination.display().to_string(),
                detail: error.to_string(),
            })?;
        block_on(mutation.finish(updated.operation().id().clone())).map_err(|error| JjError::Open {
            path: destination.display().to_string(),
            detail: error.to_string(),
        })
    }

    /// The repository store a directory belongs to: through its `.jj/repo` pointer
    /// when it is a secondary workspace, or its own store when it is the checkout.
    /// Spelled canonically ([`crate::spelling::canonical`]), so a pointer written
    /// through one spelling of the checkout (`~/src/x`, a bind mount of
    /// `/data/src/x`) names the store the checkout opened through another has.
    fn repository_store_path(workspace: &Path) -> Result<PathBuf, JjError> {
        let repo_pointer = workspace.join(".jj/repo");
        let repository = if repo_pointer.is_file() {
            let path_contents =
                std::fs::read_to_string(&repo_pointer).map_err(|error| JjError::Open {
                    path: repo_pointer.display().to_string(),
                    detail: error.to_string(),
                })?;
            let relative_path = PathBuf::from(path_contents.trim());
            if relative_path.is_absolute() {
                relative_path
            } else {
                repo_pointer
                    .parent()
                    .ok_or_else(|| JjError::Open {
                        path: repo_pointer.display().to_string(),
                        detail: ".jj/repo has no parent directory".to_owned(),
                    })?
                    .join(relative_path)
            }
        } else {
            repo_pointer
        };
        crate::spelling::canonical(&repository).map_err(|error| JjError::Open {
            path: repository.display().to_string(),
            detail: error.to_string(),
        })
    }

    /// Walks operations backward from this repository's loaded head, attributing
    /// working-copy changes to requested workspace names.
    pub fn workspace_activity(
        &self,
        wanted: &BTreeSet<WorkspaceName>,
        max_ops: usize,
    ) -> Result<WorkspaceActivity, JjError> {
        let head = self.repo.operation();
        let mut stream =
            std::pin::pin!(jj_lib::op_walk::walk_ancestors(std::slice::from_ref(head)));
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);
        let mut activity = WorkspaceActivity::default();
        let mut visited = 0;
        let mut exhausted = false;

        loop {
            if visited == max_ops {
                match stream.as_mut().poll_next(&mut context) {
                    Poll::Ready(None) => exhausted = true,
                    Poll::Ready(Some(_)) => {}
                    Poll::Pending => {
                        std::thread::yield_now();
                        continue;
                    }
                }
                break;
            }
            if !wanted.is_empty()
                && wanted
                    .iter()
                    .all(|workspace| activity.moves.contains_key(workspace))
            {
                break;
            }
            match stream.as_mut().poll_next(&mut context) {
                Poll::Ready(Some(Ok(operation))) => {
                    visited += 1;
                    let timestamp = jiff::Timestamp::from_millisecond(
                        operation.metadata().time.end.timestamp.0,
                    )
                    .map_err(|error| JjError::Parse {
                        detail: error.to_string(),
                    })?;
                    activity.horizon = Some(timestamp);
                    if operation.parent_ids().len() != 1 {
                        continue;
                    }

                    let parents =
                        block_on(operation.parents()).map_err(|error| JjError::Parse {
                            detail: error.to_string(),
                        })?;
                    let parent = parents.into_iter().next().ok_or_else(|| JjError::Parse {
                        detail: "single-parent operation loaded without a parent".to_owned(),
                    })?;
                    let view = block_on(operation.view()).map_err(|error| JjError::Parse {
                        detail: error.to_string(),
                    })?;
                    let parent_view = block_on(parent.view()).map_err(|error| JjError::Parse {
                        detail: error.to_string(),
                    })?;
                    for (name, commit) in view.wc_commit_ids() {
                        let workspace = WorkspaceName::new(name.as_str());
                        if wanted.contains(&workspace)
                            && !activity.moves.contains_key(&workspace)
                            && parent_view.wc_commit_ids().get(name) != Some(commit)
                        {
                            activity.moves.insert(workspace, timestamp);
                        }
                    }
                }
                Poll::Ready(Some(Err(error))) => {
                    return Err(JjError::Parse {
                        detail: error.to_string(),
                    });
                }
                Poll::Ready(None) => {
                    exhausted = true;
                    break;
                }
                Poll::Pending => std::thread::yield_now(),
            }
        }
        if exhausted {
            activity.horizon = None;
        }
        Ok(activity)
    }

    /// A local bookmark's tip, when `name` is one: `None` for a name that is
    /// not a local bookmark and for a divergent one, which has no single tip.
    /// One view lookup, for the callers that ask about one name.
    pub fn local_bookmark_tip(&self, name: &str) -> Option<CommitId> {
        self.repo
            .view()
            .get_local_bookmark(JjRefName::new(name))
            .as_normal()
            .map(commit_id)
    }

    /// Whether `name` is a bookmark here, local or on the remote `remote`,
    /// whatever it points at: a divergent bookmark is still one.
    pub fn has_bookmark(&self, name: &str, remote: &str) -> bool {
        self.repo.view().bookmarks().any(|(branch, targets)| {
            branch.as_str() == name
                && (targets.local_target.is_present()
                    || targets
                        .remote_refs
                        .iter()
                        .any(|(on, target)| on.as_str() == remote && target.target.is_present()))
        })
    }

    pub fn bookmark_tips(&self) -> Result<BookmarkTips, JjError> {
        let mut tips = BTreeMap::new();
        for (branch, targets) in self.repo.view().bookmarks() {
            let branch = BranchName::new(branch.as_str());
            if let Some(commit) = targets.local_target.as_normal() {
                tips.insert(BookmarkRef::Local(branch.clone()), commit_id(commit));
            }
            for (remote, target) in targets.remote_refs {
                if let Some(commit) = target.target.as_normal() {
                    tips.insert(
                        BookmarkRef::Remote {
                            branch: branch.clone(),
                            remote: RemoteName::new(remote.as_str()),
                        },
                        commit_id(commit),
                    );
                }
            }
        }
        Ok(tips)
    }

    /// Where the bookmark `name` points here: its local tip, then its tip on
    /// each remote, jj's `git` view left out ([`RemoteName::is_git_view`]).
    /// Each only where it points at one commit, as [`Self::bookmark_tips`]
    /// keeps them; empty when `name` is no bookmark here.
    pub fn tips_of(&self, name: &str) -> Vec<(BookmarkRef, CommitId)> {
        self.repo
            .view()
            .bookmarks()
            .find(|(found, _)| found.as_str() == name)
            .map_or_else(Vec::new, |(_, targets)| {
                Self::tips_from(name, targets.local_target, targets.remote_refs)
            })
    }

    /// [`Self::tips_of`] of each of `names` that is a bookmark here, by name,
    /// read in one pass over the view.
    pub fn tips_of_each(
        &self,
        names: &BTreeSet<&str>,
    ) -> BTreeMap<String, Vec<(BookmarkRef, CommitId)>> {
        self.repo
            .view()
            .bookmarks()
            .filter(|(name, _)| names.contains(name.as_str()))
            .map(|(name, targets)| {
                let tips =
                    Self::tips_from(name.as_str(), targets.local_target, targets.remote_refs);
                (name.as_str().to_owned(), tips)
            })
            .collect()
    }

    /// The tips of the bookmark `name`, from its local target and its remote
    /// refs, as [`Self::tips_of`] reads them.
    fn tips_from<'a>(
        name: &str,
        local: &RefTarget,
        remote_refs: impl IntoIterator<Item = (&'a JjRemoteName, &'a RemoteRef)>,
    ) -> Vec<(BookmarkRef, CommitId)> {
        let branch = BranchName::new(name);
        let local = local
            .as_normal()
            .map(|commit| (BookmarkRef::Local(branch.clone()), commit_id(commit)));
        let remote = remote_refs.into_iter().filter_map(|(remote, target)| {
            let remote = RemoteName::new(remote.as_str());
            if remote.is_git_view() {
                return None;
            }
            let commit = commit_id(target.target.as_normal()?);
            Some((
                BookmarkRef::Remote {
                    branch: branch.clone(),
                    remote,
                },
                commit,
            ))
        });
        local.into_iter().chain(remote).collect()
    }

    /// Bookmarks whose target is conflicted, with every commit they point at.
    ///
    /// These are exactly the divergent branches, and `bookmark_tips` cannot
    /// carry them: a conflicted ref has no single commit, so `as_normal` is
    /// None and it drops out of the tip map. Dropping them silently is the
    /// opposite of what is wanted, because divergence is routine and the
    /// observed failure is an agent seeing the markers, reading corruption, and
    /// stopping. A branch that is divergent must still appear, with its cause.
    pub fn conflicted_bookmarks(&self) -> Result<Vec<(BookmarkRef, Vec<CommitId>)>, JjError> {
        let mut found = Vec::new();
        for (branch, targets) in self.repo.view().bookmarks() {
            let name = BranchName::new(branch.as_str());
            if targets.local_target.as_normal().is_none()
                && targets.local_target.adds().flatten().next().is_some()
            {
                found.push((
                    BookmarkRef::Local(name.clone()),
                    targets
                        .local_target
                        .adds()
                        .flatten()
                        .map(commit_id)
                        .collect(),
                ));
            }
            for (remote, target) in targets.remote_refs {
                if target.target.as_normal().is_none()
                    && target.target.adds().flatten().next().is_some()
                {
                    found.push((
                        BookmarkRef::Remote {
                            branch: name.clone(),
                            remote: RemoteName::new(remote.as_str()),
                        },
                        target.target.adds().flatten().map(commit_id).collect(),
                    ));
                }
            }
        }
        Ok(found)
    }

    /// Every bookmark ref, local and on each remote (`@git` included), with
    /// each commit it names: a divergent ref names every one of its sides,
    /// which [`Self::bookmark_tips`] leaves out, so a check of what names a
    /// commit reads it as `names_of` does.
    fn bookmark_targets(&self) -> Vec<(BookmarkRef, Vec<JjCommitId>)> {
        let mut found = Vec::new();
        for (branch, targets) in self.repo.view().bookmarks() {
            let name = BranchName::new(branch.as_str());
            found.push((
                BookmarkRef::Local(name.clone()),
                targets.local_target.adds().flatten().cloned().collect(),
            ));
            for (remote, target) in targets.remote_refs {
                found.push((
                    BookmarkRef::Remote {
                        branch: name.clone(),
                        remote: RemoteName::new(remote.as_str()),
                    },
                    target.target.adds().flatten().cloned().collect(),
                ));
            }
        }
        found
    }

    /// The parents of `revision`, each with the bookmarks that sit on it. The
    /// bookmark view is read once for every parent.
    pub fn parents_of(&self, revision: &str) -> Result<Vec<ReleaseParent>, JjError> {
        Ok(release_parents(
            &self.bookmark_tips()?,
            &self.parent_commits(revision)?,
        ))
    }

    /// The parent commits of `revision`, in jj's parent order.
    ///
    /// Most callers want only the commits — the members a release carries, the
    /// keepers a recut must keep — and `parents_of` would read the bookmark
    /// view to name bookmarks they discard.
    pub fn parent_commits(&self, revision: &str) -> Result<Vec<CommitId>, JjError> {
        Ok(self
            .commit(revision)?
            .parent_ids()
            .iter()
            .map(commit_id)
            .collect())
    }

    /// The full description of `revision`.
    ///
    /// Release cuts record member provenance in their description, so the next
    /// cut can ask what its predecessor carried long after the member
    /// bookmarks have moved or gone.
    pub fn description_of(&self, revision: &str) -> Result<String, JjError> {
        Ok(self.commit(revision)?.description().to_owned())
    }

    /// One change existing as several visible commits, ignoring nominated refs.
    ///
    /// Every candidate comes from the existing jj-lib index, walking ancestors
    /// of the heads whose references still vouch for them. That preserves a
    /// copy buried under descendants while avoiding a porcelain `divergent()`
    /// scan across unrelated visible history.
    ///
    /// `ignored` names refs whose testimony does not count — in practice the
    /// superseded dated releases, which any `jj git fetch` re-materializes as
    /// untracked refs forever (they exist on the remote and jj keeps no memory of
    /// forgetting them). A head every one of whose refs is ignored cannot vouch for
    /// a divergent copy, which is only reported while some non-ignored head can reach it.
    /// Filtering the reader instead of re-cleaning the graph is deliberate: the
    /// repo must stay correct under bare fetches by any tool.
    pub fn divergent_changes(
        &self,
        ignored: &BTreeSet<BookmarkRef>,
    ) -> Result<Vec<(ChangeId, CommitId)>, JjError> {
        let tips = self.bookmark_tips()?;
        // Refs per commit, so "every ref on this head is ignored" is answerable.
        let mut refs_at: BTreeMap<&CommitId, Vec<&BookmarkRef>> = BTreeMap::new();
        for (reference, commit) in &tips {
            refs_at.entry(commit).or_default().push(reference);
        }
        // Kept heads are the vouching authorities: a copy counts only while a
        // head that is not ignored-only can reach it.
        let mut kept_heads = Vec::new();
        for head in self.repo.view().heads() {
            let commit = commit_id(head);
            let all_ignored = refs_at
                .get(&commit)
                .is_some_and(|refs| refs.iter().all(|reference| ignored.contains(reference)));
            if !all_ignored {
                kept_heads.push(head.clone());
            }
        }

        let candidates =
            walk_revs(self.repo.as_ref(), &kept_heads, &[]).map_err(|error| JjError::Revision {
                revision: "divergent changes".to_owned(),
                detail: error.to_string(),
            })?;
        let mut changes = BTreeMap::<ChangeId, BTreeSet<CommitId>>::new();
        for candidate in collect_stream(candidates.commit_change_ids()) {
            let (commit, change) = candidate.map_err(|error| JjError::Revision {
                revision: "divergent changes".to_owned(),
                detail: error.to_string(),
            })?;
            changes
                .entry(ChangeId::new(change.to_string()))
                .or_default()
                .insert(commit_id(&commit));
        }
        Ok(changes
            .into_iter()
            .filter(|(_, commits)| commits.len() > 1)
            .flat_map(|(change, commits)| {
                commits
                    .into_iter()
                    .map(move |commit| (change.clone(), commit))
            })
            .collect())
    }

    /// Whether `ancestor` is reachable from `descendant`.
    pub fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool, JjError> {
        let ancestor = self.commit(ancestor.as_str())?;
        let descendant = self.commit(descendant.as_str())?;
        self.backend_is_ancestor(ancestor.id(), descendant.id())
    }

    /// [`Self::is_ancestor`] of two commits this repository holds, each named
    /// by the full id [`Self::resolve_commit`] gave: the index answers by id,
    /// with no symbol lookup and no store read. A caller that compares many
    /// held commits pair by pair asks this, where each lookup and read of
    /// [`Self::is_ancestor`] would miss the store's cache of commits.
    pub fn is_resolved_ancestor(
        &self,
        ancestor: &CommitId,
        descendant: &CommitId,
    ) -> Result<bool, JjError> {
        let id = |commit: &CommitId| {
            JjCommitId::try_from_hex(commit.as_str()).ok_or_else(|| JjError::Revision {
                revision: commit.as_str().to_owned(),
                detail: "not a hex commit id".to_owned(),
            })
        };
        self.backend_is_ancestor(&id(ancestor)?, &id(descendant)?)
    }

    /// Whether each of `commits` is in `tip`'s history, `tip` itself
    /// included, in their order: `false` for one this repository does not
    /// hold or that this reading conceals, which is in no history it can
    /// read. Operational index, store, and revset read failures, as well as
    /// invalid or ambiguous recorded commit identities, propagate as errors
    /// rather than answering `false`. One revset evaluation answers for all
    /// of them, where [`Self::is_ancestor`] of each would walk back from
    /// `tip` once per commit ([`Self::revset_ids`]). `tip` is read only
    /// where one of `commits` is held.
    pub fn in_history_of(
        &self,
        commits: &[&CommitId],
        tip: &CommitId,
    ) -> Result<Vec<bool>, JjError> {
        let held: Vec<Option<JjCommitId>> = commits
            .iter()
            .map(|commit| self.history_commit_id(commit.as_str()))
            .collect::<Result<_, _>>()?;
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for id in held.iter().flatten() {
            if seen.insert(id.clone()) {
                self.repo
                    .store()
                    .get_commit(id)
                    .map_err(|error| JjError::Read {
                        what: format!("commit `{}` from the commit store", id.hex()),
                        detail: error.to_string(),
                    })?;
                ids.push(id.clone());
            }
        }
        if ids.is_empty() {
            return Ok(vec![false; commits.len()]);
        }
        let tip_id = self.commit(tip.as_str())?.id().clone();
        let ancestors = self.revset_ids(
            ResolvedRevsetExpression::commits(ids)
                .intersection(&ResolvedRevsetExpression::commit(tip_id).ancestors()),
            tip.as_str(),
        )?;
        Ok(held
            .iter()
            .map(|id| id.as_ref().is_some_and(|id| ancestors.contains(id)))
            .collect())
    }

    /// Resolve a recorded commit id or legacy hex prefix for
    /// [`Self::in_history_of`], returning `Ok(None)` only when the commit is
    /// absent from the index or concealed by this reading.
    fn history_commit_id(&self, id: &str) -> Result<Option<JjCommitId>, JjError> {
        let full_hex_len = self.repo.store().commit_id_length() * 2;
        if id.len() == full_hex_len {
            let wanted = self.full_commit_id(id)?;
            if self.concealed.as_ref() == Some(&wanted) {
                return Ok(None);
            }
            let held =
                block_on(self.repo.index().has_id(&wanted)).map_err(|error| JjError::Read {
                    what: "the commit index".to_owned(),
                    detail: error.to_string(),
                })?;
            return Ok(held.then_some(wanted));
        }
        if id.is_empty() || id.len() > full_hex_len {
            return Err(JjError::Read {
                what: format!("commit `{id}`"),
                detail: "it is not a hex commit id or prefix".to_owned(),
            });
        }
        let prefix = HexPrefix::try_from_hex(id).ok_or_else(|| JjError::Read {
            what: format!("commit `{id}`"),
            detail: "it is not a hex commit id or prefix".to_owned(),
        })?;
        match block_on(self.repo.index().resolve_commit_id_prefix(&prefix)).map_err(|error| {
            JjError::Read {
                what: "the commit index".to_owned(),
                detail: error.to_string(),
            }
        })? {
            PrefixResolution::NoMatch => Ok(None),
            PrefixResolution::SingleMatch(wanted) => {
                Ok((self.concealed.as_ref() != Some(&wanted)).then_some(wanted))
            }
            PrefixResolution::AmbiguousMatch => Err(JjError::Read {
                what: format!("commit `{id}`"),
                detail: "it is an ambiguous commit id prefix".to_owned(),
            }),
        }
    }

    /// What holds `commit` immutable for jj, so that knives does not rewrite
    /// it: the label of the first pin of jj's default `immutable_heads()` it
    /// is an ancestor of, as [`assert_mutable`] reads them (a tag on a commit
    /// above it, say), or `None` where knives may rewrite it.
    ///
    /// `tests/release_adopt.rs`'s two `..._jj_pins_...` tests run it on a
    /// release whose child carries the tag `keep/pinned`: it answers
    /// `tag keep/pinned`. `describe_commit` refuses a commit a tag pins
    /// (`tests/jj_repo.rs`'s
    /// `describing_a_commit_rewrites_its_message_and_nothing_else`).
    pub fn immutable_pin(&self, commit: &CommitId) -> Result<Option<String>, JjError> {
        let target = self.commit(commit.as_str())?;
        match assert_mutable(self.repo.as_ref(), std::slice::from_ref(&target)) {
            Ok(()) => Ok(None),
            Err(JjError::Immutable { pin, .. }) => Ok(Some(pin)),
            Err(error) => Err(error),
        }
    }

    /// Compares a revision's net tree change with a target in one three-way
    /// merge. Unlike a per-commit rebase, this correctly recognizes a squashed
    /// series and a branch whose additions are later reverted.
    ///
    /// `--carries` and `--census` read a revision the target does not reach
    /// this way ([`crate::carriage::check`]).
    pub fn tree_replay_outcome(
        &self,
        revision: &CommitId,
        target: &CommitId,
    ) -> Result<RebaseOutcome, JjError> {
        let base = self
            .common_ancestor(std::slice::from_ref(revision), target)?
            .ok_or_else(|| JjError::Revision {
                revision: revision.as_str().to_owned(),
                detail: format!("no unique common ancestor with {}", target.as_str()),
            })?;
        let base = self.commit(base.as_str())?;
        let target = self.commit(target.as_str())?;
        let revision = self.commit(revision.as_str())?;
        let merged = block_on(MergedTree::merge(Merge::from_vec(vec![
            (target.tree(), "target".to_owned()),
            (base.tree(), "base".to_owned()),
            (revision.tree(), "revision".to_owned()),
        ])))
        .map_err(|error| store_error(&error))?;

        Ok(if merged.has_conflict() {
            RebaseOutcome::Conflicted
        } else if merged.tree_ids() == target.tree_ids() {
            RebaseOutcome::Empty
        } else {
            RebaseOutcome::CleanNonEmpty
        })
    }

    /// The net change `revision` makes from `base`, where its own change
    /// starts (spec R6, [`Self::release_base`]), replayed onto `target`, with
    /// a release log the target holds as a union left out ([`replayed_tree`]).
    ///
    /// `--carries` and `--census` read a revision that a release does not
    /// reach this way ([`crate::carriage::check`]). One that the release
    /// reaches is read by its own lines ([`Self::member_lines`]), as `members
    /// --verify` reads it: a replay conflicts where another change edited a
    /// line next to the revision's, though no line of the revision is
    /// missing. The caller passes a revision that the target does not reach,
    /// and [`Self::release_base`] then gives a base that does not descend
    /// from it, so the change from `base` never runs backwards. A conflict
    /// counts only at a path of the revision's change: one the target holds
    /// elsewhere is not the revision's, and the replay carries it along
    /// unchanged.
    pub fn base_replay_outcome(
        &self,
        revision: &CommitId,
        base: &CommitId,
        target: &CommitId,
    ) -> Result<RebaseOutcome, JjError> {
        // The replay is written and dropped: it runs whole on the reading
        // whose commit store keeps it in memory.
        let scratch = self.scratched()?;
        let base = scratch.commit(base.as_str())?;
        let revision = scratch.commit(revision.as_str())?;
        let target = scratch.commit(target.as_str())?;
        let mut changed = Vec::new();
        for entry in collect_stream(base.tree().diff(&revision.tree(), &EverythingMatcher)) {
            entry.values.map_err(|error| store_error(&error))?;
            changed.push(entry.path.as_internal_file_string().to_owned());
        }
        let mut tx = scratch.repo.start_transaction();
        let tree = replayed_tree(&base.tree(), revision.tree(), &target.tree())?;
        let replayed = replayed_commit(&mut tx, (base.id(), tree), target.id())?;
        let conflicted = conflicted_paths(&replayed.tree())?
            .iter()
            .any(|path| changed.contains(path));
        let outcome = if conflicted {
            RebaseOutcome::Conflicted
        } else if block_on(replayed.is_empty(tx.repo().index()))
            .map_err(|error| store_error(&error))?
        {
            RebaseOutcome::Empty
        } else {
            RebaseOutcome::CleanNonEmpty
        };
        // Dropped, never committed: the probe leaves no trace in the op log,
        // and its commit none in the repository.
        drop(tx);
        Ok(outcome)
    }

    /// The commits of `target` that `revision` does not reach and that
    /// change a file of `revision`'s change from `base`, newest first: what
    /// changed what `revision` brought after it was merged, the evidence of
    /// a merged-then-edited verdict. A commit's change is its tree against
    /// the automatic merge of its parents, so a merge is read by its own
    /// resolution, as `jj diff` shows it.
    pub fn edited_since(
        &self,
        revision: &CommitId,
        base: &CommitId,
        target: &CommitId,
    ) -> Result<Vec<CommitId>, JjError> {
        let tip = self.commit(revision.as_str())?;
        let base = self.commit(base.as_str())?;
        let mut paths = Vec::new();
        for entry in collect_stream(base.tree().diff(&tip.tree(), &EverythingMatcher)) {
            entry.values.map_err(|error| store_error(&error))?;
            paths.push(entry.path);
        }
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let matcher = jj_lib::matchers::FilesMatcher::new(&paths);
        let target = self.commit(target.as_str())?;
        let since = self.range_newest_first(std::slice::from_ref(tip.id()), target.id())?;
        let store = self.repo.store();
        let mut edited = Vec::new();
        for id in &since {
            let commit = store.get_commit(id).map_err(|error| store_error(&error))?;
            let parents: Vec<jj_lib::commit::Commit> = commit
                .parent_ids()
                .iter()
                .map(|parent| {
                    store
                        .get_commit(parent)
                        .map_err(|error| store_error(&error))
                })
                .collect::<Result<_, _>>()?;
            let merged = block_on(merge_commit_trees(self.repo.as_ref(), &parents))
                .map_err(|error| store_error(&error))?;
            let mut diff = merged.diff(&commit.tree(), &matcher);
            let mut changed = false;
            while let Some(entry) = next_stream_item(diff.as_mut()) {
                entry.values.map_err(|error| store_error(&error))?;
                changed = true;
            }
            if changed {
                edited.push(CommitId::new(id.hex()));
            }
        }
        Ok(edited)
    }

    /// Where `revision` forked from `trunk`: their one common ancestor, or the
    /// trunk itself when the histories criss-cross to several, as
    /// [`Self::change_base`] takes the base of a revision the trunk does not
    /// contain.
    pub fn fork_point(&self, revision: &CommitId, trunk: &CommitId) -> Result<CommitId, JjError> {
        self.fork_point_of(std::slice::from_ref(revision), trunk)
    }

    /// [`Self::fork_point`] of every one of `commits` together: the one
    /// commit all of them and `trunk` reach, or the trunk itself, as a first
    /// cut takes its members' base.
    pub fn fork_point_of(
        &self,
        commits: &[CommitId],
        trunk: &CommitId,
    ) -> Result<CommitId, JjError> {
        Ok(self
            .common_ancestor(commits, trunk)?
            .unwrap_or_else(|| trunk.clone()))
    }

    /// Where `revision`'s own change starts against `trunk` (spec R6),
    /// before the release is known: one ancestry check, and the fork point
    /// with the trunk where the trunk does not contain the revision. For a
    /// revision that the trunk contains it reads no more: a release that
    /// reaches the revision needs nothing else, so how the trunk took it in
    /// ([`Self::taken_in`]) is read only by a reader that needs it.
    pub fn change_base(
        &self,
        revision: &CommitId,
        trunk: &CommitId,
    ) -> Result<ChangeBase, JjError> {
        Ok(if self.is_ancestor(revision, trunk)? {
            ChangeBase::Contained
        } else {
            ChangeBase::Fork(self.fork_point(revision, trunk)?)
        })
    }

    /// How `trunk`, which contains `revision`, took it in (spec R6). The
    /// commits of the trunk's first-parent line that contain the revision,
    /// `first_ancestors(trunk) & revision::`, form one chain, so the root of
    /// that set is its one oldest commit, read in one evaluation
    /// ([`Self::first_commit`]). Where that commit is the revision itself,
    /// the revision is on that line. Else it is the merge that took the
    /// revision in, and the revision's fork point with that merge's first
    /// parent is its own.
    pub fn taken_in(&self, revision: &CommitId, trunk: &CommitId) -> Result<TakenIn, JjError> {
        let tip = self.commit(revision.as_str())?.id().clone();
        let line = ResolvedRevsetExpression::commit(self.commit(trunk.as_str())?.id().clone())
            .first_ancestors()
            .intersection(&ResolvedRevsetExpression::commit(tip.clone()).descendants())
            .roots();
        let oldest =
            self.first_commit(line, revision.as_str())?
                .ok_or_else(|| JjError::Revision {
                    revision: revision.as_str().to_owned(),
                    detail: format!(
                        "no commit of {}'s first-parent line contains it",
                        trunk.as_str()
                    ),
                })?;
        if oldest == tip {
            return Ok(TakenIn::OnTrunkLine);
        }
        let merge = self
            .repo
            .store()
            .get_commit(&oldest)
            .map_err(|error| store_error(&error))?;
        // The trunk's line before the merge, which did not contain the
        // revision yet.
        let before_merge = merge
            .parent_ids()
            .first()
            .ok_or_else(|| JjError::Revision {
                revision: oldest.hex(),
                detail: "a commit that contains another has a parent".to_owned(),
            })?;
        Ok(TakenIn::Merged(
            self.fork_point(revision, &commit_id(before_merge))?,
        ))
    }

    /// The newest commit of `revision`'s own first-parent line, other than
    /// jj's root commit, that one of `holders` contains (spec R6):
    /// `first_ancestors(revision) & ::holders ~ root()`, of which only the
    /// first commit is read ([`Self::first_commit`]). The line and
    /// `::holders` meet in the older end of the line, so that commit is the
    /// one answer. A holder that reaches the revision gives the revision
    /// itself. `None` where there is none, as where the holders share no
    /// commit but the root with the line.
    pub fn line_base(
        &self,
        revision: &CommitId,
        holders: &[CommitId],
    ) -> Result<Option<CommitId>, JjError> {
        if holders.is_empty() {
            return Ok(None);
        }
        let mut held = Vec::with_capacity(holders.len());
        for holder in holders {
            held.push(self.commit(holder.as_str())?.id().clone());
        }
        let line = ResolvedRevsetExpression::commit(self.commit(revision.as_str())?.id().clone())
            .first_ancestors()
            .intersection(&ResolvedRevsetExpression::commits(held).ancestors())
            .minus(&ResolvedRevsetExpression::root());
        Ok(self
            .first_commit(line, revision.as_str())?
            .map(|newest| commit_id(&newest)))
    }

    /// The first commit that `expression` evaluates to, `None` where it
    /// holds none. The revset's stream runs children before parents, so
    /// that is its newest commit, and nothing past it is walked. A failure
    /// names `revision`.
    fn first_commit(
        &self,
        expression: Arc<ResolvedRevsetExpression>,
        revision: &str,
    ) -> Result<Option<JjCommitId>, JjError> {
        let revision_error = revset_error(revision);
        let revset = expression
            .evaluate(self.repo.as_ref())
            .map_err(revision_error)?;
        let mut stream = std::pin::pin!(revset.stream());
        block_on(std::future::poll_fn(|context| {
            stream.as_mut().poll_next(context)
        }))
        .transpose()
        .map_err(revision_error)
    }

    /// The base of `revision`'s own change in a release whose parents are
    /// `parents` (spec R6): a release commit's parents, or a cut candidate's,
    /// which is no commit of this repository. `base` is the revision's
    /// [`ChangeBase`]. Where the trunk does not contain the revision, its
    /// fork point is the base. Where the trunk contains it, reach is decided
    /// first: where the release reaches it, the base is the revision itself,
    /// so it is carried by ancestry, and `taken_in` is not called. Otherwise
    /// `taken_in` gives how the trunk took it in ([`Self::taken_in`]): after
    /// a merge, the revision's own fork point is the base, and on the
    /// trunk's first-parent line the parents give it ([`Self::line_base`]).
    /// Where they give none, the base is jj's root commit, so the revision's
    /// whole tree is its change; a release that shares history with the
    /// trunk never meets that, since it holds the trunk's oldest commit.
    pub fn release_base(
        &self,
        (revision, base): (&CommitId, &ChangeBase),
        parents: &[CommitId],
        taken_in: impl FnOnce() -> Result<TakenIn, JjError>,
    ) -> Result<CommitId, JjError> {
        Ok(match base {
            ChangeBase::Fork(fork) => fork.clone(),
            ChangeBase::Contained
                if parents.contains(revision) || self.reached_by(revision, parents)? =>
            {
                revision.clone()
            }
            ChangeBase::Contained => match taken_in()? {
                TakenIn::Merged(fork) => fork,
                TakenIn::OnTrunkLine => self
                    .line_base(revision, parents)?
                    .unwrap_or_else(|| commit_id(self.repo.store().root_commit_id())),
            },
        })
    }

    /// The base of a member's own lines against `trunk` in a release with
    /// `parents`: determine its change base, then apply [`Self::release_base`].
    /// The gate, the audit, and the readings of a replaced tip by `advance`
    /// and by `adopt` use the same rule.
    pub fn unpinned_member_base(
        &self,
        revision: &CommitId,
        trunk: &CommitId,
        parents: &[CommitId],
    ) -> Result<CommitId, JjError> {
        let base = self.change_base(revision, trunk)?;
        self.release_base((revision, &base), parents, || {
            self.taken_in(revision, trunk)
        })
    }

    /// Whether one of `commits` is `revision` or descends from it, asked of
    /// each in order until one is.
    pub fn reached_by(&self, revision: &CommitId, commits: &[CommitId]) -> Result<bool, JjError> {
        for commit in commits {
            if self.is_ancestor(revision, commit)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// What `release` holds of a member's own lines (spec R6, R9): the
    /// change `tip` makes from `fork_point`, its base by spec R6
    /// ([`Self::release_base`]), read path by path by [`own_lines`].
    /// `label` names the member in the reading. Nothing is written: no
    /// transaction is started.
    pub fn member_lines(
        &self,
        label: &str,
        (fork_point, tip): (&CommitId, &CommitId),
        release: &CommitId,
    ) -> Result<MemberLines, JjError> {
        let release = self.commit(release.as_str())?.tree();
        self.member_lines_in(label, (fork_point, tip), (&release, &EverythingMatcher))
    }

    /// [`Self::member_lines`] against `release` at `paths` alone
    /// (repository-internal, `/`-separated): the member's change elsewhere is
    /// not read.
    pub fn member_lines_at(
        &self,
        label: &str,
        (fork_point, tip): (&CommitId, &CommitId),
        (release, paths): (&CommitId, &[String]),
    ) -> Result<MemberLines, JjError> {
        let paths = paths
            .iter()
            .map(|path| internal_path(path.as_str()))
            .collect::<Result<Vec<_>, _>>()?;
        let release = self.commit(release.as_str())?.tree();
        let matcher = jj_lib::matchers::FilesMatcher::new(paths);
        self.member_lines_in(label, (fork_point, tip), (&release, &matcher))
    }

    /// [`Self::member_lines`] at `path` alone (repository-internal,
    /// `/`-separated) against each side of the conflict that `release`
    /// leaves there, as jj materializes the file ([`conflict_texts`]): each
    /// text is the file's merged content outside its conflict regions, with
    /// each region's added side of one term in its place. A region's bases
    /// are no side. So a line that any text holds is a line that the merged
    /// content or a side that a region adds holds. `None` where `release`
    /// holds no conflict at the path, or one that jj does not write as text
    /// (a symlink, directory or submodule conflict, or a value the store
    /// refuses to read), or one whose executable bit is in conflict: no side
    /// is read there.
    pub fn member_lines_by_side(
        &self,
        label: &str,
        (fork_point, tip): (&CommitId, &CommitId),
        (release, path): (&CommitId, &str),
    ) -> Result<Option<Vec<MemberLines>>, JjError> {
        let path = internal_path(path)?;
        let store = self.repo.store();
        let value = path_value_at(&self.commit(release.as_str())?.tree(), path)?;
        if value.is_resolved() {
            return Ok(None);
        }
        let Some(texts) = conflict_texts(store, path, value)? else {
            return Ok(None);
        };
        let Some(executable) = texts.executable else {
            return Ok(None);
        };
        let value_at = |commit: &CommitId| -> Result<own_lines::Value, JjError> {
            own_value(
                store,
                path,
                &path_value_at(&self.commit(commit.as_str())?.tree(), path)?,
            )
        };
        let (fork, tip_value) = (value_at(fork_point)?, value_at(tip)?);
        let mut values = PathValues {
            path: path.as_internal_file_string().to_owned(),
            fork,
            tip: tip_value,
            release: own_lines::Value::Absent,
        };
        Ok(Some(
            texts
                .sides
                .into_iter()
                .map(|side| {
                    values.release = own_lines::Value::File {
                        executable,
                        content: side.map(|(content, _)| content).unwrap_or_default(),
                    };
                    let mut lines =
                        MemberLines::new(label.to_owned(), tip.clone(), fork_point.clone());
                    lines.read_path(&values);
                    lines
                })
                .collect(),
        ))
    }

    /// Whether the trees of `left` and `right` hold different values at any
    /// of `paths` (repository-internal, `/`-separated).
    pub fn differs_at(
        &self,
        left: &CommitId,
        right: &CommitId,
        paths: &[String],
    ) -> Result<bool, JjError> {
        let (left, right) = (
            self.commit(left.as_str())?.tree(),
            self.commit(right.as_str())?.tree(),
        );
        for path in paths {
            let path = internal_path(path)?;
            let value = |tree: &MergedTree| {
                block_on(tree.path_value(path)).map_err(|error| store_error(&error))
            };
            if value(&left)? != value(&right)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// [`Self::member_lines`] against `release`, a tree that no published
    /// commit need hold: a candidate's ([`Candidate::member_lines`]).
    ///
    /// The member's paths are those where the trees of `fork_point` and
    /// `tip` differ, that `matcher` matches, read with no copy records, so a
    /// rename is the deletion of one path and the addition of another. Each
    /// path is read with the three values there ([`own_value`]); a path
    /// where the release holds the tip's own resolved value loses nothing,
    /// and its contents are not read.
    fn member_lines_in(
        &self,
        label: &str,
        (fork_point, tip): (&CommitId, &CommitId),
        (release, matcher): (&MergedTree, &dyn jj_lib::matchers::Matcher),
    ) -> Result<MemberLines, JjError> {
        let fork_tree = self.commit(fork_point.as_str())?.tree();
        let tip_tree = self.commit(tip.as_str())?.tree();
        let store = self.repo.store();
        let mut lines = MemberLines::new(label.to_owned(), tip.clone(), fork_point.clone());
        for entry in collect_stream(fork_tree.diff(&tip_tree, matcher)) {
            let values = entry.values.map_err(|error| store_error(&error))?;
            let held =
                block_on(release.path_value(&entry.path)).map_err(|error| store_error(&error))?;
            if values.after.is_resolved() && held == values.after {
                continue;
            }
            lines.read_path(&PathValues {
                path: entry.path.as_internal_file_string().to_owned(),
                fork: own_value(store, &entry.path, &values.before)?,
                tip: own_value(store, &entry.path, &values.after)?,
                release: own_value(store, &entry.path, &held)?,
            });
        }
        Ok(lines)
    }

    /// The paths of the change `resolution` holds against `baseline` that
    /// `onto`, a commit, does not carry ([`uncarried_change`]), in a scratch
    /// transaction that is dropped unwritten, on the reading that keeps what
    /// it writes in memory ([`Self::scratched`]).
    pub fn uncarried_resolution_paths(
        &self,
        baseline: ResolutionBaseline<'_>,
        resolution: &CommitId,
        onto: &CommitId,
    ) -> Result<Vec<String>, JjError> {
        let scratch = self.scratched()?;
        let (resolution, onto) = (
            scratch.commit(resolution.as_str())?,
            scratch.commit(onto.as_str())?,
        );
        let base = baseline_tree(scratch, baseline)?;
        let mut tx = scratch.repo.start_transaction();
        let uncarried = uncarried_change(&mut tx, (base, &resolution), &onto);
        // Dropped, never committed: the probe leaves no trace in the op log,
        // and its commits none in the repository.
        drop(tx);
        uncarried
    }

    /// [`Self::is_ancestor`] by backend id, saving the hex round-trip.
    fn backend_is_ancestor(
        &self,
        ancestor: &JjCommitId,
        descendant: &JjCommitId,
    ) -> Result<bool, JjError> {
        block_on(self.repo.index().is_ancestor(ancestor, descendant)).map_err(|error| {
            JjError::Revision {
                revision: descendant.to_string(),
                detail: error.to_string(),
            }
        })
    }

    /// Every commit a revset expression evaluates to, in no particular order.
    ///
    /// One evaluation answers membership for a whole set. The alternative, an
    /// ancestry query per commit, walks back from each base through the index
    /// until it reaches that commit's generation, which on a branch forked far
    /// behind the trunk can be a large part of the trunk — once per commit in
    /// the range.
    fn revset_ids(
        &self,
        expression: Arc<ResolvedRevsetExpression>,
        revision: &str,
    ) -> Result<HashSet<JjCommitId>, JjError> {
        let revision_error = revset_error(revision);
        let revset = expression
            .evaluate(self.repo.as_ref())
            .map_err(revision_error)?;
        collect_stream(revset.stream())
            .into_iter()
            .collect::<Result<_, _>>()
            .map_err(revision_error)
    }

    /// Commits reachable from `tip` but not from any of `bases` — `bases..tip` —
    /// children before parents: the order [`replay_range`] replays in reverse.
    /// The range is evaluated once and the walk only orders it.
    fn range_newest_first(
        &self,
        bases: &[JjCommitId],
        tip: &JjCommitId,
    ) -> Result<Vec<JjCommitId>, JjError> {
        let range = ResolvedRevsetExpression::commits(bases.to_vec())
            .range(&ResolvedRevsetExpression::commit(tip.clone()));
        let in_range = self.revset_ids(range, &tip.hex())?;
        let mut oldest_first = Vec::new();
        let mut visited = BTreeSet::new();
        let mut stack = vec![(tip.clone(), false)];
        while let Some((id, expanded)) = stack.pop() {
            if expanded {
                oldest_first.push(id);
                continue;
            }
            if visited.contains(&id) || !in_range.contains(&id) {
                continue;
            }
            visited.insert(id.clone());
            let commit = self
                .repo
                .store()
                .get_commit(&id)
                .map_err(|error| store_error(&error))?;
            stack.push((id, true));
            for parent in commit.parent_ids() {
                if !visited.contains(parent) {
                    stack.push((parent.clone(), false));
                }
            }
        }
        oldest_first.reverse();
        Ok(oldest_first)
    }

    /// The single newest commit that every one of `commits` and `tip` can all
    /// reach: their common fork point. `None` when the histories criss-cross to
    /// several candidates — rare enough that callers keep their own fallback
    /// rather than have one guessed here.
    pub fn common_ancestor(
        &self,
        commits: &[CommitId],
        tip: &CommitId,
    ) -> Result<Option<CommitId>, JjError> {
        let mut common = vec![self.commit(tip.as_str())?.id().clone()];
        for commit in commits {
            let commit = self.commit(commit.as_str())?.id().clone();
            common = block_on(
                self.repo
                    .index()
                    .common_ancestors(&common, std::slice::from_ref(&commit)),
            )
            .map_err(|error| JjError::Revision {
                revision: commit.to_string(),
                detail: error.to_string(),
            })?;
        }
        match common.as_slice() {
            [only] => Ok(Some(commit_id(only))),
            _ => Ok(None),
        }
    }

    /// Whether `tip` reaches one of `targets` along a path that holds no
    /// commit `trunk` holds before it: one of `targets`, or a child of one,
    /// is in `trunk..tip`. Every ancestor of a commit `trunk` holds is one
    /// `trunk` holds too, so a path that passes through the trunk's history
    /// reaches a target only through a child the trunk holds, and a path
    /// that does not leaves a child, or the target itself, outside it.
    pub fn reaches_apart_from(
        &self,
        tip: &CommitId,
        targets: &[CommitId],
        trunk: &CommitId,
    ) -> Result<bool, JjError> {
        let tip_id = self.commit(tip.as_str())?.id().clone();
        let trunk_id = self.commit(trunk.as_str())?.id().clone();
        let mut ids = Vec::new();
        for target in targets {
            ids.push(self.commit(target.as_str())?.id().clone());
        }
        let targets = ResolvedRevsetExpression::commits(ids);
        let found = self.revset_ids(
            targets.union(&targets.children()).intersection(
                &ResolvedRevsetExpression::commit(trunk_id)
                    .range(&ResolvedRevsetExpression::commit(tip_id)),
            ),
            tip.as_str(),
        )?;
        Ok(!found.is_empty())
    }

    /// Whether `commit` and `tip` share history: some commit other than the
    /// root commit, which every commit descends from, is an ancestor of both.
    /// The root commit shares none with any commit, and neither does a
    /// commit made on the root apart from `tip`'s line.
    pub fn shares_history(&self, commit: &CommitId, tip: &CommitId) -> Result<bool, JjError> {
        let commit = self.commit(commit.as_str())?.id().clone();
        let tip = self.commit(tip.as_str())?.id().clone();
        let common = block_on(
            self.repo
                .index()
                .common_ancestors(std::slice::from_ref(&commit), std::slice::from_ref(&tip)),
        )
        .map_err(|error| JjError::Revision {
            revision: commit.to_string(),
            detail: error.to_string(),
        })?;
        let root = self.repo.store().root_commit_id();
        Ok(common.iter().any(|ancestor| ancestor != root))
    }

    /// Bookmarks whose history includes `commit`, excluding any pointing exactly at it.
    ///
    /// Answers where work went when it was not merged: a maintainer building their own
    /// branch on our commits leaves the branch itself untouched, so the only trace is that
    /// its tip is reachable from somewhere else.
    ///
    /// One evaluation answers for every bookmark: of the tips asked about,
    /// `commit::tips` holds exactly those that descend from `commit`. A fork
    /// carries every upstream branch as a bookmark, so an ancestry query per tip
    /// would walk the history once per bookmark, for every branch probed.
    pub fn branches_containing(
        &self,
        commit: &CommitId,
        scheme: &ReleaseScheme,
        publish_remote: &str,
    ) -> Result<Vec<BookmarkRef>, JjError> {
        let mut candidates = Vec::new();
        for (reference, tip) in self.bookmark_tips()? {
            if &tip == commit {
                continue;
            }
            // Our own releases carry our own branches BY CONSTRUCTION — a cut is a flat
            // octopus merge of these very tips — so every carried branch is trivially
            // reachable from every release containing it. Reporting that says nothing the
            // reader does not already know, and it buries the case this check exists for.
            // Measured on a real repository before this filter: 10 findings, every carrier
            // a release or a `@git` ref, zero true positives.
            //
            // `@git` is jj's internal git-tracking view rather than a remote, and is
            // excluded everywhere else in this codebase for the same reason.
            // A fetched head is our own pull request, not someone else carrying the work.
            if is_our_release(&reference, scheme, publish_remote)
                || reference.is_git_view()
                || pull_number_from_bookmark(reference.branch().as_str()).is_some()
            {
                continue;
            }
            let tip = JjCommitId::try_from_hex(tip.as_str()).ok_or_else(|| JjError::Revision {
                revision: reference.to_string(),
                detail: "bookmark tip is not a hex commit id".to_owned(),
            })?;
            candidates.push((reference, tip));
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let root = self.commit(commit.as_str())?.id().clone();
        let tips = candidates.iter().map(|(_, tip)| tip.clone()).collect();
        let descendants = self.revset_ids(
            ResolvedRevsetExpression::commit(root)
                .dag_range_to(&ResolvedRevsetExpression::commits(tips)),
            commit.as_str(),
        )?;
        Ok(candidates
            .into_iter()
            .filter(|(_, tip)| descendants.contains(tip))
            .map(|(reference, _)| reference)
            .collect())
    }

    pub fn resolve_commit(&self, revision: &str) -> Result<CommitId, JjError> {
        Ok(commit_id(&self.commit(revision)?.id().clone()))
    }

    /// The commit whose full hex id is `id`, read from the store, or `None`
    /// where this repository's index does not hold it: a commit made
    /// elsewhere that nothing has brought here yet. A hidden commit the index
    /// holds is held, as [`Self::resolve_commit`] resolves one, except the
    /// one this reading takes for a commit the repository does not hold
    /// ([`Self::concealing`]), which answers `None`.
    ///
    /// Only absence, or that concealment, answers `None`. An index that
    /// cannot be read, a store that cannot read an object the index holds,
    /// and an `id` that is not a full hex commit id each fail as a read that
    /// failed ([`JjError::Read`]), never as a revision that does not resolve,
    /// so a caller deciding what this repository lacks never takes a read
    /// that failed for a commit it lacks. [`Self::resolve_commit`] answers
    /// both with one error. A failed read of the index or the store names
    /// only that read: the caller's context names the commit.
    pub fn held_commit(&self, id: &str) -> Result<Option<CommitId>, JjError> {
        let wanted = self.full_commit_id(id)?;
        if self.concealed.as_ref() == Some(&wanted) {
            return Ok(None);
        }
        let held = block_on(self.repo.index().has_id(&wanted)).map_err(|error| JjError::Read {
            what: "the commit index".to_owned(),
            detail: error.to_string(),
        })?;
        if !held {
            return Ok(None);
        }
        let commit = self
            .repo
            .store()
            .get_commit(&wanted)
            .map_err(|error| JjError::Read {
                what: "its object from the commit store".to_owned(),
                detail: error.to_string(),
            })?;
        Ok(Some(commit_id(commit.id())))
    }

    /// The stable change id of a commit: what still names a release after a
    /// conflict resolution rewrites the merge and moves its commit id.
    pub fn change_id_of(&self, revision: &str) -> Result<ChangeId, JjError> {
        Ok(ChangeId::new(
            self.commit(revision)?.change_id().to_string(),
        ))
    }

    /// Whether `current` is `recorded` rewritten without changing what it is:
    /// the same change id, the same parents and the same tree. `jj sign` and
    /// `jj metaedit` make such a rewrite, under a new commit id. `recorded` may
    /// be hidden; it is read by id.
    pub fn is_metadata_rewrite(&self, recorded: &str, current: &str) -> Result<bool, JjError> {
        let (recorded, current) = (self.commit(recorded)?, self.commit(current)?);
        Ok(recorded.change_id() == current.change_id()
            && recorded.parent_ids() == current.parent_ids()
            && recorded.tree_ids() == current.tree_ids())
    }

    /// Whether `current` is the recorded commit `recorded`, or a metadata
    /// rewrite of it ([`Self::is_metadata_rewrite`]). A recorded commit this
    /// repository does not hold has no rewrite here.
    pub fn is_same_or_metadata_rewrite(
        &self,
        recorded: &CommitId,
        current: &CommitId,
    ) -> Result<bool, JjError> {
        Ok(recorded == current
            || (self.resolve_commit(recorded.as_str()).is_ok()
                && self.is_metadata_rewrite(recorded.as_str(), current.as_str())?))
    }

    /// Whether `first` and `second` hold the same tree, whatever their
    /// parents: a release written onto other parents can still hold exactly
    /// the content it held before. Either may be hidden; each is read by id.
    pub fn same_tree(&self, first: &CommitId, second: &CommitId) -> Result<bool, JjError> {
        Ok(self.commit(first.as_str())?.tree_ids() == self.commit(second.as_str())?.tree_ids())
    }

    /// Read the trees and stored file/symlink contents of required evidence.
    /// Equal object IDs are not proof that those objects are available here.
    /// Submodule commits belong to another repository and are not read.
    ///
    /// Walk the first tree, then only differences from it. Shared subtrees
    /// need no second walk, and each distinct content object is read once.
    /// This does not change the ordinary member-line equality fast paths.
    pub fn require_readable_trees<'a>(
        &self,
        revisions: impl IntoIterator<Item = &'a CommitId>,
    ) -> Result<(), JjError> {
        let store = self.repo.store();
        let mut files = HashSet::new();
        let mut symlinks = HashSet::new();
        let mut read_value = |path: &RepoPath, value: &MergedTreeValue| {
            for term in value.adds().chain(value.removes()).flatten() {
                match term {
                    TreeValue::File { id, .. } if !files.contains(id) => {
                        // Keep the store's buffer: converting it to an own-lines
                        // value would copy content that this check only reads.
                        let _content = block_on(extract_as_single_hunk(
                            &Merge::normal(id.clone()),
                            store,
                            path,
                        ))
                        .map_err(|error| store_error(&error))?;
                        files.insert(id.clone());
                    }
                    TreeValue::Symlink(id) if !symlinks.contains(id) => {
                        let _target = block_on(store.read_symlink(path, id))
                            .map_err(|error| store_error(&error))?;
                        symlinks.insert(id.clone());
                    }
                    _ => {}
                }
            }
            Ok::<_, JjError>(())
        };
        let mut tree_ids = Vec::new();
        let mut first_tree: Option<MergedTree> = None;
        for revision in revisions {
            let commit = self.commit(revision.as_str())?;
            if tree_ids.contains(commit.tree_ids()) {
                continue;
            }
            let tree = commit.tree();
            if let Some(first) = &first_tree {
                let mut changes = first.diff(&tree, &EverythingMatcher);
                while let Some(entry) = next_stream_item(changes.as_mut()) {
                    let values = entry.values.map_err(|error| store_error(&error))?;
                    read_value(&entry.path, &values.after)?;
                }
            } else {
                let mut entries = tree.entries();
                while let Some((path, value)) = next_stream_item(entries.as_mut()) {
                    read_value(&path, &value.map_err(|error| store_error(&error))?)?;
                }
                first_tree = Some(tree);
            }
            tree_ids.push(commit.tree_ids().clone());
        }
        Ok(())
    }

    /// The Git tree id of a resolved commit, or none for an unresolved tree.
    pub fn resolved_tree(&self, revision: &CommitId) -> Result<Option<String>, JjError> {
        Ok(self
            .commit(revision.as_str())?
            .tree_ids()
            .as_resolved()
            .map(jj_lib::object_id::ObjectId::hex))
    }

    /// The files `revision`'s tree leaves conflicted, each path whole and
    /// repository-internal, read in-process ([`conflicted_paths`]): a path
    /// with a space is one path, and a tree that cannot be read is an error
    /// rather than a tree with no conflicts.
    pub fn conflicted_files(&self, revision: &str) -> Result<Vec<String>, JjError> {
        conflicted_paths(&self.commit(revision)?.tree())
    }

    /// Each release log in `revision`'s tree whose one `[Unreleased]`
    /// section holds a `### ` heading more than once, in path order.
    ///
    /// Every file that [`changelog_union::eligible`] names is read
    /// ([`changelog_union::repeated_headings`]), whether the command that
    /// wrote or recorded the tree changed it or not, and whoever placed its
    /// lines: the union ([`union_release_logs`]), a clean merge, a member or
    /// a person. A log that the tree leaves conflicted, or holds as no
    /// regular file, is not read: its conflict is a person's already.
    /// Reading writes nothing.
    pub fn repeated_headings(&self, revision: &str) -> Result<Vec<RepeatedHeadings>, JjError> {
        let tree = self.commit(revision)?.tree();
        let store = self.repo.store();
        let mut repeated = Vec::new();
        let mut entries = tree.entries();
        while let Some((path, value)) = next_stream_item(entries.as_mut()) {
            if !changelog_union::eligible(path.as_internal_file_string()) {
                continue;
            }
            let value = value.map_err(|error| store_error(&error))?;
            let Some(content) = regular_file_content(store, &path, &value)? else {
                continue;
            };
            let headings = changelog_union::repeated_headings(&content);
            if headings.is_empty() {
                continue;
            }
            repeated.push(RepeatedHeadings {
                path: path.as_internal_file_string().to_owned(),
                headings: headings
                    .into_iter()
                    .map(|(heading, count)| (String::from_utf8_lossy(heading).into_owned(), count))
                    .collect(),
            });
        }
        Ok(repeated)
    }

    /// The bytes `path` (repository-internal, `/`-separated) holds at
    /// `revision`, or `None` where it holds no one resolved regular file:
    /// absent, a symlink, a directory, a conflict. Read in-process, so a file
    /// that is not UTF-8 is counted as it is rather than through a lossy
    /// porcelain print.
    pub fn file_bytes(&self, revision: &CommitId, path: &str) -> Result<Option<Vec<u8>>, JjError> {
        let path = internal_path(path)?;
        let tree = self.commit(revision.as_str())?.tree();
        let value = block_on(tree.path_value(path)).map_err(|error| store_error(&error))?;
        regular_file_content(self.repo.store(), path, &value)
    }

    /// Whether `path` is absent, rather than a non-file or conflict, at the
    /// given commit. An unreadable commit or tree is an error.
    pub fn path_absent(&self, revision: &CommitId, path: &str) -> Result<bool, JjError> {
        let path = internal_path(path)?;
        let value = path_value_at(&self.commit(revision.as_str())?.tree(), path)?;
        Ok(matches!(value.as_resolved(), Some(None)))
    }

    /// Whether `path` (repository-internal, `/`-separated) holds the same
    /// value at `first` and `second`: the same file, symlink, directory or
    /// conflict, or nothing at either.
    pub fn same_path_value(
        &self,
        first: &CommitId,
        second: &CommitId,
        path: &str,
    ) -> Result<bool, JjError> {
        let path = internal_path(path)?;
        let value = |revision: &CommitId| {
            let tree = self.commit(revision.as_str())?.tree();
            block_on(tree.path_value(path)).map_err(|error| store_error(&error))
        };
        Ok(value(first)? == value(second)?)
    }

    /// Whether `subject` carries at `path` (repository-internal,
    /// `/`-separated), off the two fast paths, the file of a fix by hand
    /// whose reference is `reference`, a recorded write, read with
    /// `members`, the members of the release being checked, each with its
    /// name, and `adopt`, the adopt's commit with the baseline its fix is
    /// measured against ([`Self::hold_of`]). It runs on the reading that
    /// keeps in memory what it writes ([`Self::scratched`]): a baseline it
    /// builds is written in a dropped transaction ([`baseline_tree`]).
    pub fn reference_hold(
        &self,
        subject: &CommitId,
        (reference, members): (&CommitId, &[(String, CommitId)]),
        (path, adopt): (&str, (&CommitId, ResolutionBaseline<'_>)),
    ) -> Result<ReferenceHold, JjError> {
        let scratch = self.scratched()?;
        let path = internal_path(path)?;
        let held = path_value_at(&scratch.commit(subject.as_str())?.tree(), path)?;
        scratch.hold_of(&held, (reference, members), (path, adopt))
    }

    /// Read the same hold for a cut, with the cut-only unique-result proof,
    /// on the same reading as [`Self::reference_hold`].
    pub fn cut_reference_hold(
        &self,
        subject: &CommitId,
        (reference, members): (&CommitId, &[(String, CommitId)]),
        (path, adopt): (&str, (&CommitId, ResolutionBaseline<'_>)),
    ) -> Result<ReferenceHold, JjError> {
        let scratch = self.scratched()?;
        let path = internal_path(path)?;
        let held = path_value_at(&scratch.commit(subject.as_str())?.tree(), path)?;
        scratch.cut_hold(&held, (reference, members), (path, adopt))
    }

    /// A cut may prove an otherwise undecided fix only by constructing the
    /// same complete result in every member order, without resolving a
    /// same-line conflict. It does not waive an undecided fix.
    fn cut_hold(
        &self,
        held: &MergedTreeValue,
        (reference, members): (&CommitId, &[(String, CommitId)]),
        (path, adopt): (&RepoPath, (&CommitId, ResolutionBaseline<'_>)),
    ) -> Result<ReferenceHold, JjError> {
        self.hold_of_with_cut((held, true), (reference, members), (path, adopt))
    }

    /// Prove that each member base is the recorded baseline commit or that
    /// every path from that baseline to the member base leaves this file
    /// unchanged: `None` then, and otherwise the first member whose base is
    /// not proved, with why. A synthetic merge tree has no commit identity.
    fn member_origin_gap(
        &self,
        baseline: ResolutionBaseline<'_>,
        changes: &[FileChange<'_>],
        path: &RepoPath,
    ) -> Result<Option<UnprovenOrigin>, JjError> {
        let unproven = |change: &FileChange<'_>, gap| UnprovenOrigin {
            member: change.name.to_owned(),
            base: change
                .base_commit
                .as_ref()
                .map(|id| CommitId::new(id.hex())),
            gap,
        };
        let written = match baseline {
            ResolutionBaseline::Written(written) => written,
            ResolutionBaseline::Automerge(_) => {
                return Ok(changes
                    .first()
                    .map(|change| unproven(change, OriginGap::Automerge)));
            }
            ResolutionBaseline::Rebuilt { write, .. } => {
                let gap = || OriginGap::Rebuilt {
                    write: write.clone(),
                };
                return Ok(changes.first().map(|change| unproven(change, gap())));
            }
        };
        let baseline = self.commit(written.as_str())?;
        let expected = path_value_at(&baseline.tree(), path)?;
        let mut checked = HashSet::new();
        for change in changes {
            let Some(source) = &change.base_commit else {
                return Ok(Some(unproven(change, OriginGap::NoBaseCommit)));
            };
            if !checked.insert(source) {
                continue;
            }
            let not_from = |at: &JjCommitId| OriginGap::NotFromBaseline {
                baseline: written.clone(),
                at: CommitId::new(at.hex()),
            };
            let changed_at = |at: &JjCommitId| OriginGap::PathChanges {
                baseline: written.clone(),
                at: CommitId::new(at.hex()),
            };
            let source_commit = self
                .repo
                .store()
                .get_commit(source)
                .map_err(|error| store_error(&error))?;
            if path_value_at(&source_commit.tree(), path)? != expected {
                return Ok(Some(unproven(
                    change,
                    OriginGap::FileDiffers {
                        baseline: written.clone(),
                    },
                )));
            }
            let mut seen = HashSet::new();
            let mut pending = vec![(*source).clone()];
            while let Some(id) = pending.pop() {
                if &id == baseline.id() || !seen.insert(id.clone()) {
                    continue;
                }
                if seen.len() > MAX_ORIGIN_COMMITS {
                    let baseline = written.clone();
                    return Ok(Some(unproven(change, OriginGap::Bound { baseline })));
                }
                let commit = self
                    .repo
                    .store()
                    .get_commit(&id)
                    .map_err(|error| store_error(&error))?;
                if commit.parent_ids().is_empty() {
                    return Ok(Some(unproven(change, not_from(&id))));
                }
                for parent in commit.parent_ids() {
                    if !self.backend_is_ancestor(baseline.id(), parent)? {
                        return Ok(Some(unproven(change, not_from(parent))));
                    }
                    let parent_commit = self
                        .repo
                        .store()
                        .get_commit(parent)
                        .map_err(|error| store_error(&error))?;
                    if path_value_at(&parent_commit.tree(), path)? != expected {
                        return Ok(Some(unproven(change, changed_at(parent))));
                    }
                    pending.push(parent.clone());
                }
            }
        }
        Ok(None)
    }

    /// The files that the cut-only proof of `held` reads
    /// ([`placement::prove`]): `None` where one of them is not text of one
    /// mode, so the proof does not apply, whatever the members' origins.
    fn cut_proof_files(
        &self,
        (held, reference): (&MergedTreeValue, &jj_lib::commit::Commit),
        (steps, path): (&[Diff<MergedTreeValue>], &RepoPath),
        (adopt, baseline_value): (&CommitId, &MergedTreeValue),
    ) -> Result<Option<CutProofFiles>, JjError> {
        let reference_value = path_value_at(&reference.tree(), path)?;
        let adopt_value = path_value_at(&self.commit(adopt.as_str())?.tree(), path)?;
        let (
            Some((mode, reference)),
            Some((adopt_mode, adopted)),
            Some((base_mode, baseline)),
            Some((held_mode, held)),
        ) = (
            resolved_text_file(self, path, &reference_value)?,
            resolved_text_file(self, path, &adopt_value)?,
            resolved_text_file(self, path, baseline_value)?,
            resolved_text_file(self, path, held)?,
        )
        else {
            return Ok(None);
        };
        if mode != adopt_mode || mode != base_mode || mode != held_mode {
            return Ok(None);
        }
        let mut members = Vec::with_capacity(steps.len());
        for step in steps {
            let (Some((member_base_mode, base)), Some((member_tip_mode, tip))) = (
                resolved_text_file(self, path, &step.before)?,
                resolved_text_file(self, path, &step.after)?,
            ) else {
                return Ok(None);
            };
            if mode != member_base_mode || mode != member_tip_mode {
                return Ok(None);
            }
            members.push((base, tip));
        }
        Ok(Some(CutProofFiles {
            baseline,
            adopted,
            reference,
            held,
            members,
        }))
    }

    /// Whether `held`, a subject's value at `path`, carries there the file
    /// of a fix by hand whose reference is `reference`, by the order rule:
    /// the caller has read the two fast paths, the replay of the adopt's
    /// change and the reference's exact file, and neither carries it.
    ///
    /// The members that change the path are those of `members` whose tip
    /// `reference`'s history does not hold and whose base and tip differ
    /// there ([`Self::file_changes`]). Where none does, or one is a commit
    /// this repository does not hold, whose change is not read, the file is
    /// lacked. Where more than [`MAX_ORDERED_MEMBERS`] change it, it is
    /// undecided ([`Undecided::Bound`]). Otherwise their changes are applied
    /// one at a time from the reference's value, never as one flattened
    /// merge, in every order in which each comes after every other such
    /// member that is an ancestor of it, and members with no such relation
    /// in any order ([`OrderWalk`]): a step that leaves a conflict ends its
    /// order, and a member whose base cannot be read leaves no order clean.
    /// Where the clean complete orders give one value, the file is carried
    /// where `held` is that value and holds each line of the fix, and lacked
    /// where it is another value; where they give several, it is undecided
    /// ([`Undecided::Ambiguous`], [`order_results`]). Where no order is
    /// clean, it is lacked where the fix is shown undone from a baseline
    /// file of `adopt`, the adopt's commit with the baseline its fix is
    /// measured against ([`OrderWalk::fix_undone`]), and undecided otherwise
    /// ([`Undecided::NoCleanOrder`]). Every carry, a cut's unique-result
    /// proof's too, is then held to the fix's own lines
    /// ([`Self::fix_line_hold`]): a line of the fix that `held` lacks is lost
    /// where a member's own commits change it ([`ReferenceHold::Lost`]), and
    /// the fix lacked where no member's do.
    fn hold_of(
        &self,
        held: &MergedTreeValue,
        (reference, members): (&CommitId, &[(String, CommitId)]),
        (path, adopt): (&RepoPath, (&CommitId, ResolutionBaseline<'_>)),
    ) -> Result<ReferenceHold, JjError> {
        self.hold_of_with_cut((held, false), (reference, members), (path, adopt))
    }

    /// [`Self::hold_of`], with the cut-only unique-result proof where
    /// `for_cut` says so ([`Self::cut_hold`]).
    fn hold_of_with_cut(
        &self,
        (held, for_cut): (&MergedTreeValue, bool),
        (reference, members): (&CommitId, &[(String, CommitId)]),
        (path, adopt): (&RepoPath, (&CommitId, ResolutionBaseline<'_>)),
    ) -> Result<ReferenceHold, JjError> {
        let reference = self.commit(reference.as_str())?;
        let changes = match self.file_changes((&reference, members), path)? {
            Some(changes) if !changes.is_empty() => changes,
            _ => return Ok(ReferenceHold::Lacked),
        };
        let names = || -> Vec<String> {
            changes
                .iter()
                .map(|change| change.name.to_owned())
                .collect()
        };
        if changes.len() > MAX_ORDERED_MEMBERS {
            return Ok(ReferenceHold::Undecided(Undecided::Bound(names())));
        }
        let Some(steps) = changes
            .iter()
            .map(|change| Some(Diff::new(change.base.clone()?, change.at_tip.clone())))
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(ReferenceHold::Undecided(Undecided::NoCleanOrder(names())));
        };
        let after = built_on_masks(&changes);
        let mut walk = OrderWalk {
            repo: self,
            path,
            steps: &steps,
            after: &after,
            memo: HashMap::new(),
        };
        let ends = walk.ends(0, path_value_at(&reference.tree(), path)?)?;
        let by_order = match &*ends {
            [(end, ..)] if held.as_resolved() == Some(end) => ReferenceHold::Carried,
            [_] => ReferenceHold::Lacked,
            [] => {
                let cut_baseline = if for_cut && held.is_resolved() {
                    Some(path_value_at(&baseline_tree(self, adopt.1)?, path)?)
                } else {
                    None
                };
                if walk.fix_undone(held, (adopt.0, adopt.1, cut_baseline.as_ref()))? {
                    ReferenceHold::Lacked
                } else if let Some(baseline) = cut_baseline.as_ref() {
                    // A file the proof cannot read stays undecided whatever
                    // the members' origins, so its shape is read first.
                    let files = self.cut_proof_files(
                        (held, &reference),
                        (&steps, path),
                        (adopt.0, baseline),
                    )?;
                    match files {
                        None => ReferenceHold::Undecided(Undecided::NoCleanOrder(names())),
                        Some(files) => match self.member_origin_gap(adopt.1, &changes, path)? {
                            Some(origin) => {
                                ReferenceHold::Undecided(Undecided::UnprovenOrigin(names(), origin))
                            }
                            None => cut_proof_hold(
                                placement::prove(
                                    (
                                        &files.baseline,
                                        &files.adopted,
                                        &files.reference,
                                        &files.held,
                                    ),
                                    (&files.members, &after),
                                    true,
                                ),
                                &changes,
                            ),
                        },
                    }
                } else {
                    ReferenceHold::Undecided(Undecided::NoCleanOrder(names()))
                }
            }
            several => {
                let results = order_results(several, &changes);
                ReferenceHold::Undecided(Undecided::Ambiguous(results))
            }
        };
        match by_order {
            ReferenceHold::Carried => {
                self.fix_line_hold(held, (&reference, &changes), (path, adopt))
            }
            other => Ok(other),
        }
    }

    /// The hold of the fix by hand of `adopt`, the adopt's commit with the
    /// baseline its fix is measured against, at `path`, where the order rule
    /// reads `held`, the subject's value there, as carrying it: each line of
    /// the fix must be in `held` too, read as knives reads a member's own
    /// lines ([`own_lines`], [`MemberLines::read_path`]).
    ///
    /// The fix's own change is the adopt's value against each value its
    /// baseline gives there ([`fix_starts`]): the baseline's value where it
    /// holds one; for a conflict, each side as jj materializes the file, so
    /// a line that came in cleanly from one side is no line of the fix; and
    /// for a side that holds no file, the conflict's base. A line of that
    /// change is lost where `held` lacks it and `reference`, the file's
    /// reference, did not already lack it ([`MemberLines::carry_forward`]):
    /// the fix's lines as they stand in the reference. A path the reading
    /// cannot read there, a conflict or a file the fix adds that `held`
    /// changed past its lines, refuses nothing, as for a member. Each lost
    /// line is charged to each of `changes`, the members that change the
    /// file, whose own commits change it: the member's base holds it and its
    /// tip lacks it. Each member's base and tip are read once, and only
    /// where a line is lost.
    ///
    /// So the fix is carried where no line is lost. Where each lost line is
    /// charged to a member, the fix's lines are lost, each with the members
    /// it is charged to ([`ReferenceHold::Lost`]), as a line of another
    /// member that a member's own commits change is lost: `--allow-loss`
    /// records them. Where a lost line is charged to no member, the fix is
    /// lacked ([`ReferenceHold::Lacked`]), which no reason records.
    fn fix_line_hold(
        &self,
        held: &MergedTreeValue,
        (reference, changes): (&jj_lib::commit::Commit, &[FileChange<'_>]),
        (path, (adopt, baseline)): (&RepoPath, (&CommitId, ResolutionBaseline<'_>)),
    ) -> Result<ReferenceHold, JjError> {
        let store = self.repo.store();
        let adopted = path_value_at(&self.commit(adopt.as_str())?.tree(), path)?;
        let based = path_value_at(&baseline_tree(self, baseline)?, path)?;
        let tip = own_value(store, path, &adopted)?;
        let starts = fix_starts(store, path, &tip, &based)?;
        if starts.is_empty() {
            return Ok(ReferenceHold::Carried);
        }
        let mut subject = own_value(store, path, held)?;
        let mut at_reference = own_value(store, path, &path_value_at(&reference.tree(), path)?)?;
        // Each member's base and tip, read once the first time a line is lost.
        let mut ends: Option<Vec<Option<(own_lines::Value, own_lines::Value)>>> = None;
        let mut values = PathValues {
            path: path.as_internal_file_string().to_owned(),
            fork: own_lines::Value::Absent,
            tip,
            release: own_lines::Value::Absent,
        };
        let mut losses: Vec<FixLineLoss> = Vec::new();
        for start in starts {
            values.fork = start;
            // Each version is swapped in as the release for its reading and
            // back out, so no file is copied or read again.
            let mut read = |against: &mut own_lines::Value| {
                std::mem::swap(&mut values.release, against);
                let mut lines = MemberLines::new(String::new(), adopt.clone(), adopt.clone());
                lines.read_path(&values);
                std::mem::swap(&mut values.release, against);
                lines
            };
            let mut lacked = read(&mut subject);
            lacked.carry_forward(&read(&mut at_reference));
            let open: Vec<&own_lines::Lost> = lacked
                .lost
                .iter()
                .filter(|lost| !lost.carried_forward && !lost.kind.unreadable())
                .collect();
            if open.is_empty() {
                continue;
            }
            if ends.is_none() {
                ends = Some(member_ends(store, path, changes)?);
            }
            let Some(ends) = ends.as_mut() else {
                continue;
            };
            let mut charged = vec![false; open.len()];
            for (change, end) in changes.iter().zip(ends.iter_mut()) {
                let Some((base, at_tip)) = end else {
                    continue;
                };
                let (before, after) = (read(base), read(at_tip));
                let mut lines = Vec::new();
                for (lost, charged) in open.iter().zip(&mut charged) {
                    if !own_lines::lacks_entry(&before.lost, lost)
                        && own_lines::lacks_entry(&after.lost, lost)
                    {
                        *charged = true;
                        lines.push((*lost).clone());
                    }
                }
                if lines.is_empty() {
                    continue;
                }
                match losses.iter_mut().find(|loss| loss.commit == change.commit) {
                    Some(loss) => {
                        for line in lines {
                            if !loss.lines.contains(&line) {
                                loss.lines.push(line);
                            }
                        }
                    }
                    None => losses.push(FixLineLoss {
                        member: change.name.to_owned(),
                        commit: change.commit.clone(),
                        lines,
                    }),
                }
            }
            if charged.contains(&false) {
                return Ok(ReferenceHold::Lacked);
            }
        }
        Ok(if losses.is_empty() {
            ReferenceHold::Carried
        } else {
            ReferenceHold::Lost(losses)
        })
    }

    /// The change at `path` of each of `members` (each with its name) whose
    /// tip `reference`'s history does not hold and whose base and tip differ
    /// there, a member whose base there cannot be read among them, in the
    /// order of their names, so that the smallest order by name is the
    /// smallest by index ([`OrderWalk::ends`]). Each names the other members
    /// whose tip that history does not hold that it is built on: each one
    /// whose tip is an ancestor of its own. A member's base is read from the
    /// heads of its common ancestors with `reference` and of the tips of the
    /// members it is built on ([`Self::shared_base_value`]). `None` where a
    /// member is a commit this repository does not hold: its change is not
    /// read.
    fn file_changes<'m>(
        &self,
        (reference, members): (&jj_lib::commit::Commit, &'m [(String, CommitId)]),
        path: &RepoPath,
    ) -> Result<Option<Vec<FileChange<'m>>>, JjError> {
        let mut unheld: Vec<(&'m str, jj_lib::commit::Commit)> = Vec::new();
        for (name, member) in members {
            let Ok(tip) = self.commit(member.as_str()) else {
                return Ok(None);
            };
            if !unheld.iter().any(|(_, known)| known.id() == tip.id())
                && !self.backend_is_ancestor(tip.id(), reference.id())?
            {
                unheld.push((name.as_str(), tip));
            }
        }
        unheld.sort_by(|(first, one), (second, other)| {
            first
                .cmp(second)
                .then_with(|| one.id().as_bytes().cmp(other.id().as_bytes()))
        });
        let mut changes = Vec::new();
        for (member, (name, tip)) in unheld.iter().enumerate() {
            let (mut built_on, mut below_tips) = (Vec::new(), Vec::new());
            for (other, (_, below)) in unheld.iter().enumerate() {
                if other != member && self.backend_is_ancestor(below.id(), tip.id())? {
                    built_on.push(other);
                    below_tips.push(below.id());
                }
            }
            let (base, base_commit) =
                self.shared_base_value((tip, reference), &below_tips, path)?;
            let at_tip = path_value_at(&tip.tree(), path)?;
            if base.as_ref() != Some(&at_tip) {
                changes.push(FileChange {
                    name,
                    commit: commit_id(tip.id()),
                    member,
                    built_on,
                    base,
                    base_commit,
                    at_tip,
                });
            }
        }
        Ok(Some(changes))
    }

    /// The base at `path` of `member`'s change against `reference`, read
    /// from the heads of one set: their common ancestors, and `built_on`,
    /// the tip of each other member of the release being checked that is an
    /// ancestor of `member` and that `reference`'s history does not hold, so
    /// a change that both members hold counts once. With one head, its value
    /// there; with several that hold one value there, that value; with
    /// several that hold different values there, their merge read there
    /// ([`merge_commit_trees`], over their own common base, as Git's
    /// recursive merge reads it), then resolved ([`resolve_file_values`]),
    /// so a head that changed nothing there adds nothing. `None` where the
    /// base cannot be read: there is no head, or that merge leaves a conflict
    /// there.
    fn shared_base_value(
        &self,
        (member, reference): (&jj_lib::commit::Commit, &jj_lib::commit::Commit),
        built_on: &[&JjCommitId],
        path: &RepoPath,
    ) -> Result<(Option<MergedTreeValue>, Option<JjCommitId>), JjError> {
        let index = self.repo.index();
        let unread = |detail: String| JjError::Revision {
            revision: member.id().hex(),
            detail,
        };
        let (member_id, reference_id) = (
            std::slice::from_ref(member.id()),
            std::slice::from_ref(reference.id()),
        );
        let ancestors = block_on(index.common_ancestors(member_id, reference_id))
            .map_err(|error| unread(error.to_string()))?;
        let mut candidates = ancestors.iter().chain(built_on.iter().copied());
        let heads =
            block_on(index.heads(&mut candidates)).map_err(|error| unread(error.to_string()))?;
        let base_commit = if heads.len() == 1 {
            heads.first().cloned()
        } else {
            None
        };
        let (mut commits, mut values) = (Vec::new(), Vec::new());
        for head in &heads {
            let commit = self
                .repo
                .store()
                .get_commit(head)
                .map_err(|error| store_error(&error))?;
            values.push(path_value_at(&commit.tree(), path)?);
            commits.push(commit);
        }
        let Some((first, rest)) = values.split_first() else {
            return Ok((None, None));
        };
        if rest.iter().all(|value| value == first) {
            return Ok((Some(first.clone()), base_commit));
        }
        let merged = block_on(merge_commit_trees(self.repo.as_ref(), &commits))
            .map_err(|error| store_error(&error))?;
        let value = path_value_at(&merged, path)?;
        let resolved = block_on(resolve_file_values(self.repo.store(), path, value))
            .map_err(|error| store_error(&error))?;
        Ok((resolved.is_resolved().then_some(resolved), base_commit))
    }

    /// Whether `revision` holds a conflict at `path` (repository-internal,
    /// `/`-separated). A file, symlink or directory there is no conflict,
    /// and neither is nothing at all.
    pub fn conflicted_at(&self, revision: &CommitId, path: &str) -> Result<bool, JjError> {
        let path = internal_path(path)?;
        let tree = self.commit(revision.as_str())?.tree();
        let value = block_on(tree.path_value(path)).map_err(|error| store_error(&error))?;
        Ok(!value.is_resolved())
    }

    /// The paths of `paths` (repository-internal, `/`-separated) at which
    /// `revision` holds anything: a file, symlink, directory or conflict
    /// ([`tree_holds`]).
    pub fn held_paths(
        &self,
        revision: &CommitId,
        paths: &[String],
    ) -> Result<Vec<String>, JjError> {
        let tree = self.commit(revision.as_str())?.tree();
        let mut held = Vec::new();
        for path in paths {
            if tree_holds(&tree, path)? {
                held.push(path.clone());
            }
        }
        Ok(held)
    }

    /// The visible commits that share `revision`'s change id, other than
    /// `revision` itself: what a `jj rebase` (or a resolved conflict) left in
    /// the commit's place. Empty for a commit whose change was never rewritten
    /// or whose rewrites were all abandoned.
    ///
    /// A rewrite carries the change's intent, not necessarily its exact tree —
    /// a divergent change names several trees at once — so a caller reading
    /// "the member is here in rewritten form" must say that, not "identical".
    pub fn rewrites_of(&self, revision: &str) -> Result<Vec<CommitId>, JjError> {
        let commit = self.commit(revision)?;
        let resolved =
            block_on(self.repo.resolve_change_id(commit.change_id())).map_err(|error| {
                JjError::Revision {
                    revision: revision.to_owned(),
                    detail: error.to_string(),
                }
            })?;
        Ok(resolved
            .into_iter()
            .flat_map(|targets| {
                targets
                    .visible_with_offsets()
                    .map(|(_, id)| id.clone())
                    .collect::<Vec<_>>()
            })
            .filter(|id| id != commit.id())
            .map(|id| commit_id(&id))
            .collect())
    }

    /// Whether `visible` stands for `commit`, a recorded write or member: it
    /// is `commit`, a successor of it, or a commit with its tree.
    ///
    /// A successor is jj's rewrite of it: `commit` is among `visible`'s
    /// predecessors, transitively, as the operation log records them
    /// ([`jj_lib::evolution::walk_predecessors`]). jj leaves one when it
    /// rebases a release over a member rewritten in place. A commit with its
    /// tree carries its content whatever its change id, as a fast-forward
    /// copy pushed from another clone does, whose rewrite this repository
    /// never recorded, or a `jj duplicate` of it, which has a new change id.
    /// A commit that only shares the change id stands for nothing: the
    /// commit an `adopt` replaced has the adopt's change id, and lacks its
    /// fix.
    pub fn stands_for(&self, visible: &CommitId, commit: &CommitId) -> Result<bool, JjError> {
        let (visible, commit) = (
            self.commit(visible.as_str())?,
            self.commit(commit.as_str())?,
        );
        if visible.id() == commit.id() || visible.tree_ids() == commit.tree_ids() {
            return Ok(true);
        }
        is_predecessor(&self.repo, commit.id(), visible.id()).map_err(|detail| JjError::Revision {
            revision: visible.id().to_string(),
            detail,
        })
    }

    /// The visible rewrites of `commit` ([`Self::rewrites_of`]) that stand
    /// for it ([`Self::stands_for`]): its successors and its copies that keep
    /// its change id, never a commit it replaced. A copy with a new change id
    /// is no rewrite; a caller that holds copies too compares trees.
    pub fn standing_rewrites_of(&self, commit: &CommitId) -> Result<Vec<CommitId>, JjError> {
        let mut standing = Vec::new();
        for rewrite in self.rewrites_of(commit.as_str())? {
            if self.stands_for(&rewrite, commit)? {
                standing.push(rewrite);
            }
        }
        Ok(standing)
    }

    /// Whether `newer` replaced `older` with another tree: the operation log
    /// lists `older` among `newer`'s predecessors, transitively
    /// ([`is_predecessor`]), and the two trees differ. That is a commit an
    /// `adopt`, or a fix by hand that it adopted, rewrote into `newer`: it
    /// lacks the fix. A copy that only changed its metadata keeps the tree,
    /// so it is no such commit, and nor is a rewrite another clone made,
    /// whose operation this repository never recorded.
    pub fn replaced_by(&self, older: &CommitId, newer: &CommitId) -> Result<bool, JjError> {
        let (older, newer) = (self.commit(older.as_str())?, self.commit(newer.as_str())?);
        if older.id() == newer.id() || older.tree_ids() == newer.tree_ids() {
            return Ok(false);
        }
        is_predecessor(&self.repo, older.id(), newer.id()).map_err(|detail| JjError::Revision {
            revision: newer.id().to_string(),
            detail,
        })
    }

    /// The visible commits whose change id begins with `change`, the
    /// 12-character prefix a ledger event records (`ids::short_id`).
    ///
    /// A write pushed as a fast-forward copy keeps its change id, so a
    /// repository that never held the recorded commit still holds the copy
    /// under that id. A prefix two changes share names neither, and a prefix
    /// that is no change id here names nothing: guessing would take a member
    /// for an earlier write and drop it from the next composition.
    pub fn visible_commits_of_change(&self, change: &str) -> Result<Vec<CommitId>, JjError> {
        let Some(prefix) = HexPrefix::try_from_reverse_hex(change) else {
            return Ok(Vec::new());
        };
        let resolved = block_on(self.repo.resolve_change_id_prefix(&prefix)).map_err(|error| {
            JjError::Revision {
                revision: change.to_owned(),
                detail: error.to_string(),
            }
        })?;
        Ok(match resolved {
            PrefixResolution::SingleMatch(targets) => targets
                .visible_with_offsets()
                .map(|(_, id)| commit_id(id))
                .collect(),
            PrefixResolution::NoMatch | PrefixResolution::AmbiguousMatch => Vec::new(),
        })
    }

    /// Whether `release`'s tree is exactly `write`'s own change rebased onto
    /// `members` ([`Self::rebased_write`]); `composed` is what `write`
    /// composes.
    ///
    /// That is the tree a release holds when nothing but knives and jj
    /// changed it since the write: jj's own rebase of the write over a
    /// rewritten member, and a knives write onto the same members, which also
    /// writes the release-log union ([`union_release_logs`]), so either tree
    /// counts. A tree with conflicts compares by its ids like any other.
    /// It runs on the reading that keeps in memory what the rebase writes
    /// ([`Self::scratched`]).
    pub fn holds_rebased_write(
        &self,
        (write, composed): (&CommitId, &[CommitId]),
        members: &[CommitId],
        release: &CommitId,
    ) -> Result<bool, JjError> {
        let scratch = self.scratched()?;
        let release = scratch.commit(release.as_str())?;
        let (rebased, member_trees, written) = scratch.rebased_write((write, composed), members)?;
        if rebased.tree_ids() == release.tree_ids() {
            return Ok(true);
        }
        let (unioned, _) = union_release_logs(rebased, &member_trees, Some(&written))?;
        Ok(unioned.tree_ids() == release.tree_ids())
    }

    /// The tree a knives write of `write` onto `members` holds: its own
    /// change rebased onto them ([`Self::rebased_write`]) with the
    /// release-log union ([`union_release_logs`]).
    fn rebuilt_write(
        &self,
        (write, composed): (&CommitId, &[CommitId]),
        members: &[CommitId],
    ) -> Result<MergedTree, JjError> {
        let (rebased, member_trees, written) = self.rebased_write((write, composed), members)?;
        Ok(union_release_logs(rebased, &member_trees, Some(&written))?.0)
    }

    /// `write`'s own change rebased onto `members`: merge(`members`) +
    /// `write` - merge(`composed`), the step a release write takes
    /// ([`duplicated_from`]); the trees of `members`, in whose order a union
    /// writes the sides they hold; and `write`'s own tree, which a union puts
    /// under the blocks the members bring in.
    ///
    /// `composed` is what `write` composes: its parents less its carriers.
    ///
    /// Built in a transaction that is dropped, never committed, so it leaves
    /// nothing an operation names; its callers run on a reading whose commit
    /// store keeps what it writes in memory ([`Self::scratched`]), so nothing
    /// of it reaches the repository, and the trees it wrote stay readable
    /// from that reading's store.
    fn rebased_write(
        &self,
        (write, composed): (&CommitId, &[CommitId]),
        members: &[CommitId],
    ) -> Result<(MergedTree, Vec<MergedTree>, MergedTree), JjError> {
        let write = self.commit(write.as_str())?;
        let ids = |commits: &[CommitId]| {
            commits
                .iter()
                .map(|commit| Ok(self.commit(commit.as_str())?.id().clone()))
                .collect::<Result<Vec<_>, JjError>>()
        };
        let member_ids = ids(members)?;
        let composed_ids = ids(composed)?;
        let mut tx = self.repo.start_transaction();
        // A write whose every parent is an earlier write of its name composes
        // nothing; its own parents are then what it is measured from, as a
        // duplicate of it would be.
        let source = if composed_ids.is_empty() || composed_ids.as_slice() == write.parent_ids() {
            write.clone()
        } else {
            block_on(tx.repo_mut().new_commit(composed_ids, write.tree()).write())
                .map_err(|error| native_store_error(&error, self.repo.store()))?
        };
        let stats = block_on(duplicate_commits(
            tx.repo_mut(),
            std::slice::from_ref(source.id()),
            &HashMap::new(),
            &member_ids,
            &[],
        ))
        .map_err(|error| native_store_error(&error, self.repo.store()))?;
        let rebased = stats
            .duplicated_commits
            .into_values()
            .next()
            .ok_or_else(|| JjError::Revision {
                revision: write.id().to_string(),
                detail: "the duplicate produced no commit".to_owned(),
            })?;
        // Dropped, never committed: the probe leaves no trace in the op log.
        drop(tx);
        let member_trees = trees_of(self.repo.store(), &member_ids)?;
        Ok((rebased.tree(), member_trees, write.tree()))
    }

    /// Whether all that rests on `commits`, the refs and earlier writes of
    /// release `name`, is what that name published: every visible
    /// descendant of them is reachable from `name`'s ref on `publish_remote`
    /// or from a tagged commit among them and their descendants, and nothing
    /// else names any of those commits - no workspace has one checked out,
    /// and no ref but `name`'s own (local, on `publish_remote`, or jj's git
    /// view of it) and tags points at one, a divergent ref by any of its
    /// sides.
    ///
    /// A superseded cut kept only because its published resolution sits on
    /// it is kept on purpose: consumers were given that resolution, and the
    /// next cut redoes it under a new name, so a reap that keeps it has
    /// nothing for a person to act on.
    pub fn rests_only_on_published(
        &self,
        commits: &[CommitId],
        (name, publish_remote): (&str, &str),
    ) -> Result<bool, JjError> {
        let mut held: Vec<JjCommitId> = Vec::new();
        for commit in commits {
            let id = self.commit(commit.as_str())?.id().clone();
            if !held.contains(&id) {
                held.push(id);
            }
        }
        // Each commit's visible descendants, itself excluded: the
        // descendants of their children, read up to the visible heads only,
        // so a hidden commit among them is no descendant of another.
        let descendants: Vec<JjCommitId> = self
            .revset_ids(
                ResolvedRevsetExpression::commits(held.clone())
                    .children()
                    .dag_range_to(&ResolvedRevsetExpression::visible_heads()),
                name,
            )?
            .into_iter()
            .collect();
        // An empty working copy of this checkout on one of them is what
        // `jj new` leaves and jj drops when it moves on: it holds nothing.
        let here = workspace_name_at(&self.path).ok();
        let here = here.as_ref().map(WorkspaceName::as_str);
        let mut all = held.clone();
        all.extend(descendants.iter().cloned());
        let mut resting = Vec::new();
        for descendant in descendants {
            if !self.is_empty_working_copy_on(&descendant, here, &all)? {
                resting.push(descendant);
            }
        }
        let descendants = resting;
        // A keep for this checkout's working copy alone is no keep for what
        // the name published: the person moves the working copy on.
        if descendants.is_empty() {
            return Ok(false);
        }
        for descendant in &descendants {
            if !held.contains(descendant) {
                held.push(descendant.clone());
            }
        }
        let mut heads: Vec<JjCommitId> = Vec::new();
        for (reference, targets) in self.bookmark_targets() {
            let published = matches!(
                &reference,
                BookmarkRef::Remote { remote, .. } if remote.as_str() == publish_remote
            );
            let own = reference.branch().as_str() == name
                && (reference.is_local() || published || reference.is_git_view());
            if !own && targets.iter().any(|target| held.contains(target)) {
                return Ok(false);
            }
            // A divergent published ref names no one commit consumers were
            // given, so it reaches nothing.
            if own
                && published
                && let [tip] = targets.as_slice()
            {
                heads.push(tip.clone());
            }
        }
        let mut tagged: HashSet<JjCommitId> = HashSet::new();
        for (_, targets) in self.repo.view().tags() {
            tagged.extend(targets.local_target.adds().flatten().cloned());
            for (remote, remote_ref) in targets.remote_refs {
                if remote != jj_lib::git::REMOTE_NAME_FOR_LOCAL_GIT_REPO {
                    tagged.extend(remote_ref.target.adds().flatten().cloned());
                }
            }
        }
        for id in &held {
            if !checked_out_by(self, id).is_empty() {
                return Ok(false);
            }
            if tagged.contains(id) {
                heads.push(id.clone());
            }
        }
        for descendant in &descendants {
            let mut reached = false;
            for head in &heads {
                if self.backend_is_ancestor(descendant, head)? {
                    reached = true;
                    break;
                }
            }
            if !reached {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// What keeps `commit` besides release `name`'s own local ref and jj's
    /// git view of it (`name@git`), and besides this checkout's workspace:
    /// its working copy on the commit, or an empty, undescribed child of it
    /// that `jj new` drops. Another workspace's working copy on it, any
    /// other bookmark that names it (a divergent one included, by any of its
    /// sides) or a tag on it, or a descendant, each keeps it. `None` when
    /// nothing does, so `jj abandon` of it loses no one's work.
    pub fn what_else_keeps(
        &self,
        commit: &CommitId,
        name: &str,
    ) -> Result<Option<String>, JjError> {
        let id = self.commit(commit.as_str())?.id().clone();
        let here = workspace_name_at(&self.path).ok();
        let here = here.as_ref().map(WorkspaceName::as_str);
        let mut reasons = Vec::new();
        let others: Vec<String> = checked_out_by(self, &id)
            .into_iter()
            .filter(|workspace| Some(workspace.as_str()) != here)
            .collect();
        if !others.is_empty() {
            reasons.push(format!("it is the working copy of {}", others.join(", ")));
        }
        let mut names = Vec::new();
        for (reference, targets) in self.bookmark_targets() {
            let own = reference.branch().as_str() == name
                && (reference.is_local() || reference.is_git_view());
            if !own && targets.contains(&id) {
                names.push(reference.to_string());
            }
        }
        names.extend(
            self.tags_on(commit)?
                .into_iter()
                .map(|tag| format!("tag {tag}")),
        );
        if !names.is_empty() {
            reasons.push(format!("{} names it", names.join(", ")));
        }
        let mut staying = Vec::new();
        for descendant in self.descendants_of(&id)? {
            if !self.is_empty_working_copy_on(&descendant, here, std::slice::from_ref(&id))? {
                staying.push(descendant);
            }
        }
        if !staying.is_empty() {
            reasons.push(descendants_that_stay(
                self,
                &staying.iter().collect::<Vec<_>>(),
            )?);
        }
        Ok((!reasons.is_empty()).then(|| reasons.join("; ")))
    }

    /// Whether `id` is the working copy of workspace `here`, empty and
    /// undescribed, whose only parent is one of `on`: what `jj new` run
    /// there leaves behind and jj drops, so it rests on nothing.
    fn is_empty_working_copy_on(
        &self,
        id: &JjCommitId,
        here: Option<&str>,
        on: &[JjCommitId],
    ) -> Result<bool, JjError> {
        let Some(here) = here else {
            return Ok(false);
        };
        if !checked_out_by(self, id)
            .iter()
            .any(|workspace| workspace == here)
        {
            return Ok(false);
        }
        let commit = self
            .repo
            .store()
            .get_commit(id)
            .map_err(|error| store_error(&error))?;
        Ok(
            matches!(commit.parent_ids(), [parent] if on.contains(parent))
                && commit.description().is_empty()
                && block_on(commit.is_empty(self.repo.index()))
                    .map_err(|error| store_error(&error))?,
        )
    }

    /// The visible descendants of `id`, itself excluded.
    fn descendants_of(&self, id: &JjCommitId) -> Result<Vec<JjCommitId>, JjError> {
        let revision_error = |error: &dyn std::fmt::Display| JjError::Revision {
            revision: id.to_string(),
            detail: error.to_string(),
        };
        let revset = ResolvedRevsetExpression::commits(vec![id.clone()])
            .descendants()
            .evaluate(self.repo.as_ref())
            .map_err(|error| revision_error(&error))?;
        collect_stream(revset.stream())
            .into_iter()
            .filter(|descendant| descendant.as_ref().map_or(true, |found| found != id))
            .map(|descendant| descendant.map_err(|error| revision_error(&error)))
            .collect()
    }

    /// Why `commit` must not be abandoned because something rests on it, or
    /// `None` when nothing does: a workspace has it checked out, or it has any
    /// visible descendant, including a working copy that sits on it, whether it is
    /// empty or not. Abandoning a commit rebases whatever rests on it onto its
    /// parents. For a working copy that is a rewrite from outside its
    /// workspace, which can leave the workspace stale, and on a release merge's
    /// parents the rewritten copy is a fresh merge that can carry conflicts
    /// the release had resolved. A release edit ([`write_release`]) and the
    /// reap of a superseded cut both keep a commit by this one rule.
    pub fn what_rests_on(&self, commit: &CommitId) -> Result<Option<String>, JjError> {
        let commit = self.commit(commit.as_str())?;
        let reasons = self.rests_on(commit.id())?;
        Ok((!reasons.is_empty()).then(|| reasons.join("; ")))
    }

    /// Why the earlier release write `commit` must stay, or `None` when
    /// nothing keeps it: [`what_keeps`] in this repository's own view, by the
    /// rules a write applies to a stray earlier write. So a ref of the release
    /// name on its publish remote keeps it too: the next push replaces that
    /// ref, and until then it names the write.
    pub fn what_keeps_earlier_write(&self, commit: &CommitId) -> Result<Option<String>, JjError> {
        let commit = self.commit(commit.as_str())?;
        what_keeps(
            self,
            self.repo.as_ref(),
            &commit,
            &MovedName {
                name: "",
                publish_remote: None,
            },
        )
    }

    /// The reasons of [`Repo::what_rests_on`], one per kind of thing resting
    /// on `id`.
    fn rests_on(&self, id: &JjCommitId) -> Result<Vec<String>, JjError> {
        let mut reasons = Vec::new();
        let workspaces = checked_out_by(self, id);
        if !workspaces.is_empty() {
            reasons.push(format!(
                "it is the working copy of {}",
                workspaces.join(", ")
            ));
        }
        let descendants = self.descendants_of(id)?;
        if !descendants.is_empty() {
            reasons.push(descendants_that_stay(
                self,
                &descendants.iter().collect::<Vec<_>>(),
            )?);
        }
        Ok(reasons)
    }

    /// Merge commits reachable from `tip` but not from any of `bases` that join
    /// two or more lines none of the bases has, newest first.
    ///
    /// A feature branch forked from the trunk has none: every commit past the
    /// trunk is linear work. A merge whose parents are its own previous commit
    /// and a trunk commit — the branch pulled the trunk into itself — carries
    /// nothing beyond the trunk and its own work, and does not count. A merge
    /// with two or more parents outside the trunk — a release cut, another
    /// branch — means the branch carries everything that merge carried. Every
    /// known trunk position is a base, so a trunk view that is behind another
    /// does not turn upstream's own merges into the branch's.
    pub fn merges_between(
        &self,
        bases: &[CommitId],
        tip: &CommitId,
    ) -> Result<Vec<CommitId>, JjError> {
        Ok(self
            .merge_commits_between(bases, tip)?
            .into_iter()
            .filter_map(|(merge, joins)| joins.then_some(merge))
            .collect())
    }

    /// Every merge commit reachable from `tip` but not from any of `bases`,
    /// newest first, each with whether it joins two or more lines none of the
    /// bases has ([`Self::merges_between`]).
    ///
    /// A merge that joins fewer lines past the bases is still a commit of the
    /// range: a release cut one of whose members upstream has since merged by
    /// merge commit has one parent past the trunk, and a branch built on it
    /// still holds that release cut.
    pub fn merge_commits_between(
        &self,
        bases: &[CommitId],
        tip: &CommitId,
    ) -> Result<Vec<(CommitId, bool)>, JjError> {
        let bases = bases
            .iter()
            .map(|base| Ok(self.commit(base.as_str())?.id().clone()))
            .collect::<Result<Vec<_>, JjError>>()?;
        let commits = self.commits_between(&bases, tip)?;
        // Every parent of a commit in the range is reachable from the tip, so it
        // is beyond every base exactly when it is in the range.
        let in_range: HashSet<&JjCommitId> =
            commits.iter().map(jj_lib::commit::Commit::id).collect();
        Ok(commits
            .iter()
            .filter(|commit| commit.parent_ids().len() > 1)
            .map(|commit| {
                let joins = commit
                    .parent_ids()
                    .iter()
                    .filter(|parent| in_range.contains(parent))
                    .count()
                    > 1;
                (commit_id(commit.id()), joins)
            })
            .collect())
    }

    /// The tags naming `commit`, local or on any remote but jj's git view,
    /// sorted and each once.
    pub fn tags_on(&self, commit: &CommitId) -> Result<Vec<String>, JjError> {
        let id = self.commit(commit.as_str())?.id().clone();
        Ok(self.tag_names_at(&id))
    }

    /// [`Self::tags_on`] of `commit` by its full recorded identity, without
    /// reading its object, so that a commit this repository does not hold is
    /// answered too: a tag can name a published write that no fetch brought
    /// here. An identity that is not a full hex commit id is a read that
    /// failed, never a commit that no tag names.
    pub fn tags_naming(&self, commit: &CommitId) -> Result<Vec<String>, JjError> {
        let id = self.full_commit_id(commit.as_str())?;
        Ok(self.tag_names_at(&id))
    }

    /// The tags whose targets name `id`, local or on any remote but jj's git
    /// view, sorted and each once: the one comparison of [`Self::tags_on`]
    /// and [`Self::tags_naming`].
    fn tag_names_at(&self, id: &JjCommitId) -> Vec<String> {
        let mut names = BTreeSet::new();
        for (name, targets) in self.repo.view().tags() {
            let on_remote = targets
                .remote_refs
                .iter()
                .filter(|(remote, _)| *remote != jj_lib::git::REMOTE_NAME_FOR_LOCAL_GIT_REPO)
                .any(|(_, remote_ref)| {
                    remote_ref
                        .target
                        .adds()
                        .flatten()
                        .any(|target| target == id)
                });
            if on_remote
                || targets
                    .local_target
                    .adds()
                    .flatten()
                    .any(|target| target == id)
            {
                names.insert(name.as_str().to_owned());
            }
        }
        names.into_iter().collect()
    }

    /// Whether `id` is a full hex commit id of this repository's store: how
    /// a held object and a native ref target are named, never a prefix.
    pub fn is_full_commit_id(&self, id: &str) -> bool {
        self.full_commit_id(id).is_ok()
    }

    /// A validated full recorded identity, or the unique identity a legacy
    /// ledger prefix names among active recorded full ids and native refs.
    /// Prefixes use the ledger withdrawal minimum of twelve hex digits.
    pub fn recorded_commit_id<'a>(
        &self,
        recorded: &CommitId,
        active: impl IntoIterator<Item = &'a CommitId>,
    ) -> Result<CommitId, JjError> {
        let id = recorded.as_str();
        if let Ok(full) = self.full_commit_id(id) {
            return Ok(commit_id(&full));
        }
        let invalid = |detail: &str| JjError::Read {
            what: format!("recorded commit identity `{id}`"),
            detail: detail.to_owned(),
        };
        let prefix = HexPrefix::try_from_hex(id)
            .filter(|_| id.len() >= 12 && id.len() < self.repo.store().commit_id_length() * 2)
            .ok_or_else(|| invalid("it is not a full hex id or a validated ledger prefix"))?;
        let mut matches = BTreeSet::new();
        for candidate in active {
            if let Ok(full) = self.full_commit_id(candidate.as_str())
                && prefix.matches(&full)
            {
                matches.insert(full);
            }
        }
        for candidate in self.repo.view().all_referenced_commit_ids() {
            if prefix.matches(candidate) {
                matches.insert(candidate.clone());
            }
        }
        if matches.len() != 1 {
            return Err(invalid(if matches.is_empty() {
                "no active full recorded identity or native ref identifies this prefix"
            } else {
                "this ledger prefix is ambiguous between distinct full identities"
            }));
        }
        matches
            .first()
            .map(commit_id)
            .ok_or_else(|| invalid("no full identity identifies this prefix"))
    }

    /// `id` as a commit id of this repository's store, where it is a full
    /// hex one; otherwise a read that failed ([`JjError::Read`]).
    fn full_commit_id(&self, id: &str) -> Result<JjCommitId, JjError> {
        JjCommitId::try_from_hex(id)
            .filter(|wanted| wanted.as_bytes().len() == self.repo.store().commit_id_length())
            .ok_or_else(|| JjError::Read {
                what: format!("commit `{id}`"),
                detail: "it is not a full hex commit id".to_owned(),
            })
    }

    /// The commit that the remote ref `name@remote` names, read from this
    /// repository's view with its conflicts, for a check that requires that
    /// ref: `None` where the ref is absent here, which proves nothing.
    /// [`Self::bookmark_tips`] keeps only a ref that names one commit, so a
    /// conflicted ref would read as absent there; here it is a read that
    /// failed ([`JjError::Read`]), and so is a target this repository does
    /// not hold or whose object cannot be read ([`Self::held_commit`]).
    pub fn publish_ref(&self, name: &str, remote: &str) -> Result<Option<CommitId>, JjError> {
        let symbol = JjRefName::new(name).to_remote_symbol(JjRemoteName::new(remote));
        let target = &self.repo.view().get_remote_bookmark(symbol).target;
        let what = format!("the publish ref {name}@{remote}");
        if !target.is_resolved() {
            let sides: Vec<String> = target
                .adds()
                .flatten()
                .map(jj_lib::object_id::ObjectId::hex)
                .collect();
            return Err(JjError::Read {
                what,
                detail: format!("it is conflicted between {}", sides.join(" and ")),
            });
        }
        let Some(id) = target.as_normal() else {
            return Ok(None);
        };
        let hex = id.hex();
        match self.held_commit(&hex) {
            Ok(Some(commit)) => Ok(Some(commit)),
            Ok(None) => Err(JjError::Read {
                what,
                detail: format!("it names {hex}, which this repository does not hold"),
            }),
            Err(error) => Err(JjError::Read {
                what: format!("{what} at {hex}"),
                detail: error.to_string(),
            }),
        }
    }

    /// Merge commits of `bases..tip` that bring, through a parent other than
    /// their first, a commit no base has: a side line the branch carries in.
    ///
    /// With the release's members among `bases`, a merge whose side parents
    /// the release already carries brings nothing but the branch's own line
    /// (its first parent); one whose side parent is in the range carries that
    /// line's commits as the branch's own content.
    pub fn merges_with_side_lines(
        &self,
        bases: &[CommitId],
        tip: &CommitId,
    ) -> Result<Vec<CommitId>, JjError> {
        let bases = bases
            .iter()
            .map(|base| Ok(self.commit(base.as_str())?.id().clone()))
            .collect::<Result<Vec<_>, JjError>>()?;
        let commits = self.commits_between(&bases, tip)?;
        let in_range: HashSet<&JjCommitId> =
            commits.iter().map(jj_lib::commit::Commit::id).collect();
        Ok(commits
            .iter()
            .filter(|commit| {
                commit
                    .parent_ids()
                    .iter()
                    .skip(1)
                    .any(|parent| in_range.contains(parent))
            })
            .map(|commit| commit_id(commit.id()))
            .collect())
    }

    /// The commits of `bases..tip`, newest first: what `tip` brings that no
    /// base already has.
    pub fn commit_ids_between(
        &self,
        bases: &[CommitId],
        tip: &CommitId,
    ) -> Result<Vec<CommitId>, JjError> {
        let bases = bases
            .iter()
            .map(|base| Ok(self.commit(base.as_str())?.id().clone()))
            .collect::<Result<Vec<_>, JjError>>()?;
        let tip = self.commit(tip.as_str())?.id().clone();
        Ok(self
            .range_newest_first(&bases, &tip)?
            .iter()
            .map(commit_id)
            .collect())
    }

    /// A commit other than `commit` with exactly its tree, reachable from one
    /// of `heads` and not from `base`, newest first per head; `None` when there
    /// is none.
    ///
    /// A history rebuilt outside jj — recreated to strip trailers, say —
    /// carries the same trees under new commits that share no ancestry or
    /// change id with the old ones. Its tip tree is the member's content.
    pub fn same_tree_between(
        &self,
        commit: &CommitId,
        base: &CommitId,
        heads: &[CommitId],
    ) -> Result<Option<CommitId>, JjError> {
        let wanted = self.commit(commit.as_str())?;
        let base = self.commit(base.as_str())?.id().clone();
        for head in heads {
            let head = self.commit(head.as_str())?.id().clone();
            for id in self.range_newest_first(std::slice::from_ref(&base), &head)? {
                if &id == wanted.id() {
                    continue;
                }
                let candidate = self
                    .repo
                    .store()
                    .get_commit(&id)
                    .map_err(|error| store_error(&error))?;
                if candidate.tree_ids() == wanted.tree_ids() {
                    return Ok(Some(commit_id(&id)));
                }
            }
        }
        Ok(None)
    }

    /// The commits of `bases..tip`, newest first.
    fn commits_between(
        &self,
        bases: &[JjCommitId],
        tip: &CommitId,
    ) -> Result<Vec<jj_lib::commit::Commit>, JjError> {
        let tip = self.commit(tip.as_str())?.id().clone();
        self.range_newest_first(bases, &tip)?
            .iter()
            .map(|id| {
                self.repo
                    .store()
                    .get_commit(id)
                    .map_err(|error| store_error(&error))
            })
            .collect()
    }

    /// Change ids of every commit reachable from `tip` but not from `base`.
    ///
    /// A `jj rebase` rewrites commits — new commit ids, hidden predecessors —
    /// and keeps their change ids. A member's released parent therefore stops
    /// being an ancestor of the branch the moment the branch is rebased onto a
    /// newer trunk, while its change id is still on the branch. Matching by
    /// change id is how a rebased branch is recognised as the same member.
    pub fn change_ids_between(
        &self,
        base: &CommitId,
        tip: &CommitId,
    ) -> Result<BTreeSet<ChangeId>, JjError> {
        // The index holds each commit's change id, so the change ids of the
        // range's interior commits need no commit read; only `base` and `tip`
        // still resolve through `Self::commit`, which reads each from the
        // store and decodes it on a cache miss. Reading the range through
        // `commits_between` decoded every commit of it twice (the store caches
        // only the last 100 commits it read); a release cut asks this for each
        // local branch against each trunk position, and in a profile of one on
        // a fork that decoding was a third of the main thread's samples. The
        // walk the range would take reaches exactly the range: a commit of
        // `base..tip` reaches `tip` only through commits that are in it too.
        //
        // That holds while the index and the commits agree on each commit's
        // parents. jj-lib's git backend can read a commit with other parents
        // than the index recorded for it: a shallow root with the root commit
        // as its only parent, after a `git fetch --depth` cut a history the
        // index saw whole, and a commit a replace ref names, with parents that
        // depend on whether that replacement was in effect when jj indexed the
        // commit and is in effect now. Where this reading's backend lists
        // shallow roots, applies a replacement, or the repository holds any
        // `refs/replace/` ref (`Self::rewritten_parents`), the range is walked
        // through its commits as before. A replace ref deleted after jj
        // indexed through it leaves no trace to check: the index keeps the
        // replacement's parents, and so this range, until `jj debug reindex`.
        let base = self.commit(base.as_str())?.id().clone();
        if self.rewritten_parents {
            return Ok(self
                .commits_between(std::slice::from_ref(&base), tip)?
                .iter()
                .map(|commit| ChangeId::new(commit.change_id().to_string()))
                .collect());
        }
        let tip = self.commit(tip.as_str())?.id().clone();
        let revision = tip.hex();
        let revision_error = revset_error(&revision);
        let range = ResolvedRevsetExpression::commits(vec![base])
            .range(&ResolvedRevsetExpression::commit(tip));
        let revset = range.evaluate(self.repo.as_ref()).map_err(revision_error)?;
        collect_stream(revset.commit_change_ids())
            .into_iter()
            .map(|pair| {
                pair.map(|(_, change)| ChangeId::new(change.to_string()))
                    .map_err(revision_error)
            })
            .collect()
    }

    fn commit(&self, revision: &str) -> Result<jj_lib::commit::Commit, JjError> {
        // `name@remote` is a revset construct, not a symbol: jj-lib's resolver knows
        // change ids and local bookmarks, so asking it for `main@upstream` fails even
        // though the jj CLI resolves it. The remote ref is in the view, so read it there.
        if let Some((branch, remote)) = revision.split_once('@') {
            let wanted = BookmarkRef::Remote {
                branch: BranchName::new(branch),
                remote: RemoteName::new(remote),
            };
            if let Some(commit) = self.bookmark_tips()?.get(&wanted) {
                let id =
                    JjCommitId::try_from_hex(commit.as_str()).ok_or_else(|| JjError::Revision {
                        revision: revision.to_owned(),
                        detail: "remote ref is not a hex commit id".to_owned(),
                    })?;
                self.unconcealed(revision, &id)?;
                return self
                    .repo
                    .store()
                    .get_commit(&id)
                    .map_err(|error| JjError::Revision {
                        revision: revision.to_owned(),
                        detail: error.to_string(),
                    });
            }
        }
        let id = self
            .symbol_id(revision)
            .map_err(|error| JjError::Revision {
                revision: revision.to_owned(),
                detail: error.to_string(),
            })?;
        self.unconcealed(revision, &id)?;
        self.repo
            .store()
            .get_commit(&id)
            .map_err(|error| JjError::Revision {
                revision: revision.to_owned(),
                detail: error.to_string(),
            })
    }

    /// The commit jj-lib's symbol resolver reads `revision` as, with the
    /// same answer and the same error, except that a hex commit id or
    /// prefix the index does not hold fails without the resolver's "did you
    /// mean" list.
    ///
    /// Before it fails a symbol that names nothing, the resolver compares it
    /// with the view's tag and bookmark names for that list, and the list is
    /// not in the error's text. A fork's view holds some 620,000 ref names:
    /// in a profile of a release cut on one, 37% of the main thread's samples
    /// were in that search, for commit ids knives only needed to know were
    /// absent. So on this path `NoSuchRevision`'s `candidates` is empty
    /// because nothing searched, not because no name is similar.
    ///
    /// The resolver tries a tag of that name, then a bookmark, then a commit
    /// id prefix in the index, then a change id, which no hex string is
    /// (change ids use `k` to `z`), then its extensions, of which knives
    /// passes none. So a hex `revision` that names no tag or bookmark is the
    /// index's answer. Every other `revision` goes to the resolver. Re-check
    /// that order on every jj-lib bump (`DEFAULT_RESOLVERS` and
    /// `SymbolResolver::partial_resolvers` in jj-lib's `revset.rs`): a step
    /// added before the commit id prefix would be skipped here for a hex
    /// `revision`.
    fn symbol_id(&self, revision: &str) -> Result<JjCommitId, RevsetResolutionError> {
        let repo = self.repo.as_ref();
        let view = repo.view();
        let named = |name: &str| {
            view.get_local_tag(name.as_ref()).is_present()
                || view.get_local_bookmark(name.as_ref()).is_present()
        };
        if let Some(prefix) = HexPrefix::try_from_hex(revision)
            && !revision.is_empty()
            && !named(revision)
        {
            return match block_on(repo.index().resolve_commit_id_prefix(&prefix))
                .map_err(|error| RevsetResolutionError::Other(error.into()))?
            {
                PrefixResolution::SingleMatch(id) => Ok(id),
                PrefixResolution::AmbiguousMatch => {
                    Err(RevsetResolutionError::AmbiguousCommitIdPrefix(prefix.hex()))
                }
                PrefixResolution::NoMatch => Err(RevsetResolutionError::NoSuchRevision {
                    name: format_symbol(revision),
                    candidates: Vec::new(),
                }),
            };
        }
        let extensions: [Box<dyn SymbolResolverExtension>; 0] = [];
        let resolver = SymbolResolver::new(repo, &extensions);
        block_on(resolver.resolve_symbol(repo, revision))
    }

    /// `Ok` unless `id`, the commit `revision` names, is the one this
    /// reading takes for a commit the repository does not hold
    /// ([`Self::concealing`]).
    fn unconcealed(&self, revision: &str, id: &JjCommitId) -> Result<(), JjError> {
        if self.concealed.as_ref() == Some(id) {
            return Err(JjError::Revision {
                revision: revision.to_owned(),
                detail: "this reading takes it for a commit the repository does not hold"
                    .to_owned(),
            });
        }
        Ok(())
    }
}

/// Fetch every remote, then the release writes the requested publish remotes keep.
///
/// Every configured remote is fetched through jj porcelain, because fetch
/// updates git-backed remote state ([`fetch_remotes`]); then the release
/// writes are fetched from the publish remotes declared in the checkout
/// ([`crate::bind::Fork::declared_publish_remotes`]).
/// Returns one line for each published write it did not take, such as a
/// local root at another commit than the remote's, which is kept.
///
/// Concurrent fetches of one shared clone can lose a ref-update race. Those
/// failures are retried by [`fetch_command`]; every other failure returns at once.
pub fn fetch_all<'a>(
    repo: &Path,
    publish_remotes: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<String>, JjError> {
    fetch_remotes(repo)?;
    let mut notes = Vec::new();
    for remote in publish_remotes {
        notes.extend(fetch_published(repo, remote)?);
    }
    Ok(notes)
}

/// Fetch every configured remote with `jj git fetch --all-remotes`.
fn fetch_remotes(repo: &Path) -> Result<(), JjError> {
    let repo = path(repo);
    // `--ignore-working-copy` is not an optimisation here, it is what makes the
    // command usable at all in a shared repository. Without it, jj refuses with
    // "the working copy is stale" whenever another agent has moved the repo on
    // since this workspace last looked, which is the normal state of affairs
    // when several agents share a checkout. Fetching updates refs; it has no
    // business touching, or being blocked by, someone else's working copy.
    fetch_command(
        "jj",
        &[
            "--repository",
            &repo,
            "--ignore-working-copy",
            "git",
            "fetch",
            "--all-remotes",
        ],
    )?;
    Ok(())
}

/// Fetch the release writes `remote`, the fork's publish remote, keeps as
/// `refs/knives/{cuts,edits,adopts}/<full commit id>`, as each recording
/// command publishes them ([`crate::ledger_retention::Publication`]), and
/// make each one readable here. A remote that keeps none is no error.
///
/// git takes any update of a ref outside `refs/heads` and `refs/tags`, so
/// the refs are fetched into a staging namespace, never into `refs/knives/`
/// itself ([`crate::ledger_retention::published_refspecs`]), pruned of a ref
/// the remote no longer keeps, and each local root is then made from its
/// staged copy, create-only ([`crate::ledger_retention::take_published`]):
/// one at another commit is reported and kept. jj imports no ref outside
/// `refs/heads`, `refs/tags` and the remote-tracking refs, and resolves a
/// commit id only through its index, so the commit of every local root is
/// indexed as a hidden commit ([`index_hidden`]): knives resolves it, reads
/// its ancestry and its lines, and no commit becomes visible and no
/// bookmark is made. The working copy is not touched.
fn fetch_published(repo: &Path, remote: &str) -> Result<Vec<String>, JjError> {
    let checkout = path(repo);
    let refspecs = crate::ledger_retention::published_refspecs(remote);
    let mut args = vec![
        "-C",
        checkout.as_str(),
        "fetch",
        "--no-tags",
        "--no-write-fetch-head",
        "--prune",
        remote,
    ];
    args.extend(refspecs.iter().map(String::as_str));
    let _ = fetch_command("git", &args)?;
    let taken = crate::ledger_retention::take_published(repo, remote).map_err(|detail| {
        JjError::Published {
            remote: remote.to_owned(),
            detail,
        }
    })?;
    index_hidden(repo, &taken.roots)?;
    Ok(taken.reports)
}

/// Index each of `commits` that jj's index lacks, with each ancestor of it
/// that the index lacks, as a hidden commit, as jj keeps an abandoned one:
/// in the index, so that its full id resolves ([`Repo::commit`]) and
/// ancestry and revsets read it, and not among the view's heads, so that no
/// commit becomes visible, no bookmark is made, and a commit already
/// indexed, visible or not, is left as it is
/// ([`MutableRepo::index_commits`]). Where any is new, one operation,
/// described for the operation log, records them; the working copy is not
/// touched. Each commit must be one the store holds.
fn index_hidden(repo: &Path, commits: &[CommitId]) -> Result<(), JjError> {
    if commits.is_empty() {
        return Ok(());
    }
    let opened = Repo::open_to_write(repo)?;
    let index = opened.repo.index();
    let mut unindexed = Vec::new();
    for commit in commits {
        let unread = |detail: String| JjError::Revision {
            revision: commit.as_str().to_owned(),
            detail,
        };
        let id = JjCommitId::try_from_hex(commit.as_str())
            .ok_or_else(|| unread("not a hex commit id".to_owned()))?;
        if !block_on(index.has_id(&id)).map_err(|error| unread(error.to_string()))? {
            unindexed.push(
                opened
                    .repo
                    .store()
                    .get_commit(&id)
                    .map_err(|error| store_error(&error))?,
            );
        }
    }
    if unindexed.is_empty() {
        return Ok(());
    }
    let mut tx = opened.repo.start_transaction();
    let _ =
        block_on(tx.repo_mut().index_commits(&unindexed)).map_err(|error| store_error(&error))?;
    commit_mutation(
        &opened,
        tx,
        &format!(
            "knives: index {} published release write(s) as hidden commits",
            unindexed.len()
        ),
    )?;
    Ok(())
}

/// Reads pull refs directly from the git transport because jj-lib intentionally has no forge-ref API.
pub fn pull_heads(_repo: &Path, remote_url: &str) -> Result<BTreeMap<u64, String>, JjError> {
    let args = ls_remote_args(remote_url, &["refs/pull/*/head"]);
    let output = command_args("git", &args)?;
    output.lines().try_fold(BTreeMap::new(), |mut heads, line| {
        let (sha, reference) = line.split_once('\t').ok_or_else(|| JjError::Parse {
            detail: line.to_owned(),
        })?;
        let number = reference
            .strip_prefix("refs/pull/")
            .and_then(|value| value.strip_suffix("/head"))
            .ok_or_else(|| JjError::Parse {
                detail: line.to_owned(),
            })?
            .parse::<u64>()
            .map_err(|error| JjError::Parse {
                detail: error.to_string(),
            })?;
        heads.insert(number, sha.to_owned());
        Ok(heads)
    })
}

/// Live remote refs by pattern: one ls-remote round trip. The remote's truth,
/// not the last fetch's — reconciliation must compare against what is there NOW.
pub fn remote_refs(
    remote_url: &str,
    patterns: &[&str],
) -> Result<BTreeMap<String, CommitId>, JjError> {
    let args = ls_remote_args(remote_url, patterns);
    let output = command_args("git", &args)?;
    output.lines().try_fold(BTreeMap::new(), |mut refs, line| {
        let (sha, reference) = line.split_once('\t').ok_or_else(|| JjError::Parse {
            detail: line.to_owned(),
        })?;
        refs.insert(reference.to_owned(), CommitId::new(sha));
        Ok(refs)
    })
}

fn ls_remote_args<'a>(remote_url: &'a str, patterns: &[&'a str]) -> Vec<&'a str> {
    let mut args = Vec::with_capacity(patterns.len() + 3);
    args.extend(["ls-remote", "--", remote_url]);
    args.extend(patterns.iter().copied());
    args
}

/// Replays a branch onto `onto` as a dropped-transaction read, at the
/// repository's head operation.
///
/// The replays go into a commit store that keeps them in memory
/// ([`scratch::ScratchBackend`]): no operation, commit, ref or lock of them
/// reaches the repository, so a process killed at any moment of a probe
/// leaves nothing behind. [`Repo::probe_landed`] probes at the operation of
/// a reading already made.
pub fn probe_landed(
    repo: &Path,
    branch: &BranchName,
    onto: &str,
) -> Result<RebaseOutcome, JjError> {
    probe_revision(&Repo::open_scratch(repo)?, onto, branch.as_str(), onto)
        .map(|replay| replay.outcome)
}

impl Repo {
    /// [`probe_landed`] at the operation this reading was made at, so every
    /// probe of one report replays onto the same trunk, and none merges the
    /// operations other processes made since. Each probe loads its own such
    /// reading ([`Self::scratch`]), not the one [`Self::scratched`] keeps:
    /// probes run on several threads, and the git backend of one reading
    /// reads each tree under one lock.
    pub fn probe_landed(&self, branch: &BranchName, onto: &str) -> Result<RebaseOutcome, JjError> {
        probe_revision(&self.scratch()?, onto, branch.as_str(), onto).map(|replay| replay.outcome)
    }

    /// Whether any commit in `base..tip` is non-empty: work the base does not
    /// have.
    ///
    /// An empty range carries nothing — a tip the base already contains needs
    /// no replay to answer. A rebased-but-landed chain is all empty commits,
    /// so this one reading covers merge-commit, squash and rebase landings
    /// alike. It stays a read-only jj command, `jj log` of `empty`, read at
    /// the operation this reading is at (`--at-operation`), so a tip that
    /// only a stage holds ([`Stage::opened`]) is read as that stage holds it,
    /// and nothing it reads is written.
    pub fn carries_work_past(&self, base: &CommitId, tip: &CommitId) -> Result<bool, JjError> {
        let repo_path = path(&self.path);
        let operation = self.repo.op_id().hex();
        let range = format!("{}..{}", base.as_str(), tip.as_str());
        let states = command(
            "jj",
            [
                "--repository",
                &repo_path,
                "--ignore-working-copy",
                "--at-operation",
                &operation,
                "log",
                "--no-graph",
                "-r",
                &range,
                "-T",
                "empty ++ \"\\n\"",
            ],
        )?;
        Ok(states.lines().any(|line| line.trim() == "false"))
    }
}

/// `revision`'s tree, as the synthetic commit of a replay of `base..revision`
/// onto `target` carries it: every release log whose block `target` already
/// holds keeps `base`'s content instead.
///
/// A union holds a member's block between other members' blocks, so the
/// member's insertion replayed onto it conflicts where a neighbouring block
/// ends, although nothing of the member is missing. Where
/// [`changelog_union::masks`] reads the replay that way, the log carries no
/// change, and the rest of the member is judged as it always was. Only a log
/// that is one regular file in all three trees is read; anything else replays
/// as it is, and a conflict there is the replay's own answer.
fn replayed_tree(
    base: &MergedTree,
    revision: MergedTree,
    target: &MergedTree,
) -> Result<MergedTree, JjError> {
    let store = revision.store();
    let mut masked = Vec::new();
    for entry in collect_stream(base.diff(&revision, &EverythingMatcher)) {
        if !changelog_union::eligible(entry.path.as_internal_file_string()) {
            continue;
        }
        let values = entry.values.map_err(|error| store_error(&error))?;
        let Ok(Some(TreeValue::File {
            id,
            executable,
            copy_id,
        })) = values.before.into_resolved()
        else {
            continue;
        };
        let Some(base_content) =
            file_content(store, &entry.path, &id).map_err(|error| store_error(&error))?
        else {
            continue;
        };
        let Some(member_content) = regular_file_content(store, &entry.path, &values.after)? else {
            continue;
        };
        let target_value =
            block_on(target.path_value(&entry.path)).map_err(|error| store_error(&error))?;
        let Some(target_content) = regular_file_content(store, &entry.path, &target_value)? else {
            continue;
        };
        if changelog_union::masks(
            &target_content,
            &base_content,
            &member_content,
            store.merge_options(),
        ) {
            masked.push((
                entry.path,
                TreeValue::File {
                    id,
                    executable,
                    copy_id,
                },
            ));
        }
    }
    if masked.is_empty() {
        return Ok(revision);
    }
    let mut builder = MergedTreeBuilder::new(revision);
    for (path, value) in masked {
        builder.set_or_remove(path, Some(value));
    }
    block_on(builder.write_tree_resolved()).map_err(|error| store_error(&error))
}

/// A scratch child of `base` with `tree`, rebased onto `onto` in `tx`, which
/// the caller drops unwritten.
fn replayed_commit(
    tx: &mut Transaction,
    (base, tree): (&JjCommitId, MergedTree),
    onto: &JjCommitId,
) -> Result<jj_lib::commit::Commit, JjError> {
    let synthetic = block_on(tx.repo_mut().new_commit(vec![base.clone()], tree).write())
        .map_err(|error| native_store_error(&error, tx.repo().store()))?;
    block_on(rebase_commit(tx.repo_mut(), synthetic, vec![onto.clone()]))
        .map_err(|error| native_store_error(&error, tx.repo().store()))
}

fn check_directory_resolutions(
    revision: &MergedTree,
    target: &MergedTree,
    directories: &[RepoPathBuf],
    uncarried: &mut Vec<String>,
) -> Result<(), JjError> {
    if directories.is_empty() {
        return Ok(());
    }
    // Equal directory terms can hide a change in the order of a child's
    // uncanceled terms. Compare leaves even when directory terms cancel.
    let matcher = PrefixMatcher::new(directories);
    let mut diff = revision.diff(target, &matcher);
    while let Some(entry) = next_stream_item(diff.as_mut()) {
        let values = entry.values.map_err(|error| store_error(&error))?;
        let authored = values.before.simplify();
        if authored.is_absent() || authored == values.after.simplify() {
            continue;
        }
        // Extra files in the target do not count. Report an uncarried leaf
        // at its own path and at the directory that replaced the conflict.
        let dir = directories.iter().find(|dir| entry.path.starts_with(dir));
        for path in std::iter::once(&entry.path).chain(dir) {
            let path = path.as_internal_file_string();
            if !uncarried.iter().any(|existing| existing == path) {
                uncarried.push(path.to_owned());
            }
        }
    }
    Ok(())
}

/// The paths of the change `resolution` holds against `base`, the tree of
/// its baseline ([`baseline_tree`]), that `onto` does not carry, each
/// repository-internal, replayed in `tx`, which the caller drops unwritten.
/// Each path is judged on its own: `onto` carries a path when the replay
/// leaves it as `onto` holds it there, whatever the replay does at another
/// path.
///
/// A path that the baseline left conflicted and the resolution holds
/// otherwise is a conflict resolved by hand. No three-way replay over a
/// conflict can read it, so `onto` carries it when it holds the
/// resolution's value there. Every other path replays: `base`, with each
/// resolved path set to the resolution's value, becomes a scratch commit on
/// `resolution`'s parents, and the replay rebases a child of it, with the
/// resolution's tree, onto `onto` ([`replayed_commit`]), with a release log
/// `onto` holds as a union left out ([`replayed_tree`]). A path where the
/// replayed tree differs from `onto`'s, a conflict included, is one `onto`
/// does not carry.
fn uncarried_change(
    tx: &mut Transaction,
    (base, resolution): (MergedTree, &jj_lib::commit::Commit),
    onto: &jj_lib::commit::Commit,
) -> Result<Vec<String>, JjError> {
    let (revision, target) = (resolution.tree(), onto.tree());
    let mut uncarried = Vec::new();
    let mut resolved = Vec::new();
    let mut directory_resolutions: Vec<RepoPathBuf> = Vec::new();
    for entry in collect_stream(base.diff(&revision, &EverythingMatcher)) {
        let mut values = entry.values.map_err(|error| store_error(&error))?;
        if directory_resolutions
            .iter()
            .any(|path| entry.path.starts_with(path))
        {
            continue;
        }
        if values.before.is_resolved() {
            continue;
        }
        // The tree walk emits a deletion at a file-to-directory transition
        // before visiting the contents of the directory.
        if values.after.is_absent() {
            values.after =
                block_on(revision.path_value(&entry.path)).map_err(|error| store_error(&error))?;
            if !values.after.is_absent() {
                // Compare this entire resolution against the target. The
                // tree walk's later child entries are not separate edits.
                directory_resolutions.push(entry.path.clone());
            }
        }
        let held = block_on(target.path_value(&entry.path)).map_err(|error| store_error(&error))?;
        // Check the replacement's type here and its authored leaves below.
        let carried = if directory_resolutions.last() == Some(&entry.path) {
            held.is_tree()
        } else {
            held == values.after
        };
        if !carried {
            uncarried.push(entry.path.as_internal_file_string().to_owned());
        }
        resolved.push((entry.path, values));
    }
    check_directory_resolutions(&revision, &target, &directory_resolutions, &mut uncarried)?;
    let base = if resolved.is_empty() {
        base
    } else {
        // Pad the new conflicts to the widest override, growing the base only
        // if needed. If the base was wider, leave its extra terms untouched.
        let base_sides = base.tree_ids().num_sides();
        let override_sides = resolved
            .iter()
            .map(|(_, values)| values.after.num_sides())
            .fold(1, usize::max);
        let base = if override_sides > base_sides {
            let store = base.store().clone();
            let mut ids = base.into_tree_ids();
            ids.pad_to(override_sides, store.empty_tree_id());
            MergedTree::new(store, ids, ConflictLabels::unlabeled())
        } else {
            base
        };
        let mut builder = MergedTreeBuilder::new(base);
        for (path, values) in resolved {
            let mut value = values.after;
            if !value.is_resolved() {
                value.pad_to(override_sides, &None);
                if base_sides > override_sides {
                    let mut before = values.before;
                    for (term, replacement) in before.iter_mut().zip(value) {
                        *term = replacement;
                    }
                    value = before;
                }
            }
            builder
                .set_or_remove_terms(path, value)
                .map_err(|error| store_error(&BackendError::Other(error.into())))?;
        }
        block_on(builder.write_tree_resolved()).map_err(|error| store_error(&error))?
    };
    let tree = replayed_tree(&base, revision, &target)?;
    let base = block_on(
        tx.repo_mut()
            .new_commit(resolution.parent_ids().to_vec(), base)
            .write(),
    )
    .map_err(|error| native_store_error(&error, tx.repo().store()))?;
    let replayed = replayed_commit(tx, (base.id(), tree), onto.id())?.tree();
    for entry in collect_stream(target.diff(&replayed, &EverythingMatcher)) {
        entry.values.map_err(|error| store_error(&error))?;
        if directory_resolutions
            .iter()
            .any(|path| entry.path.starts_with(path))
        {
            continue;
        }
        let path = entry.path.as_internal_file_string().to_owned();
        if !uncarried.contains(&path) {
            uncarried.push(path);
        }
    }
    Ok(uncarried)
}

/// The content `value` holds at `path` when it is one resolved regular file,
/// or `None` for anything else: absent, a symlink, a directory, a conflict.
fn regular_file_content(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    value: &MergedTreeValue,
) -> Result<Option<Vec<u8>>, JjError> {
    let Some(Some(TreeValue::File { id, .. })) = value.as_resolved() else {
        return Ok(None);
    };
    file_content(store, path, id).map_err(|error| store_error(&error))
}

/// The content of the file `id` at `path`, or `None` where it is not one
/// resolved text.
fn file_content(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    id: &FileId,
) -> BackendResult<Option<Vec<u8>>> {
    let content = block_on(extract_as_single_hunk(
        &Merge::normal(id.clone()),
        store,
        path,
    ))?;
    Ok(content.into_resolved().ok().map(Vec::from))
}

/// What `value`, one tree's value at `path`, holds as [`own_lines`] reads
/// it: a conflict, a regular file with its executable bit and content, a
/// symlink by its target, a submodule by its commit, or no file at all, for
/// nothing there or a directory.
fn own_value(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    value: &MergedTreeValue,
) -> Result<own_lines::Value, JjError> {
    stored_value(store, path, value).map_err(|error| store_error(&error))
}

/// [`own_value`] with the store's own error, so that a reader can tell a
/// value the store refuses to read ([`BackendError::ReadAccessDenied`]) from
/// any other failure: spec R11's placement reads that value as a conflict
/// ([`edit`]), where every other reader fails.
fn stored_value(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    value: &MergedTreeValue,
) -> BackendResult<own_lines::Value> {
    Ok(match value.as_resolved() {
        None => own_lines::Value::Conflict,
        Some(Some(TreeValue::File { id, executable, .. })) => file_content(store, path, id)?
            .map_or(own_lines::Value::Conflict, |content| {
                own_lines::Value::File {
                    executable: *executable,
                    content,
                }
            }),
        Some(Some(TreeValue::Symlink(id))) => own_lines::Value::Symlink {
            target: block_on(store.read_symlink(path, id))?,
        },
        Some(Some(TreeValue::GitSubmodule(id))) => own_lines::Value::Submodule { commit: id.hex() },
        // Nothing at the path, or a directory: no file.
        Some(_) => own_lines::Value::Absent,
    })
}

/// The texts of a conflict at one path as jj materializes the file
/// ([`conflict_texts`]).
struct ConflictTexts {
    /// The merged executable bit, `None` where it is in conflict.
    executable: Option<bool>,
    /// Each base, a removed term: its text and its own executable bit,
    /// `None` where it holds no file.
    bases: Vec<Option<(Vec<u8>, bool)>>,
    /// Each side, an added term: its text and its own executable bit, `None`
    /// where it holds no file.
    sides: Vec<Option<(Vec<u8>, bool)>>,
}

/// The texts of `value`, a conflict at `path`, as jj materializes the file
/// ([`edit::materialized`]): for each term, the file's merged content
/// outside its conflict regions with that term's own text in each region
/// ([`jj_lib::files::merge`], the split of hunks jj writes its markers by),
/// with the term's own executable bit, or `None` where the term holds no
/// file. jj materializes the conflict with the term pairs whose files
/// cancel dropped, as an octopus merge stores them, so each bit is read
/// from `value` simplified the same way, by file id alone. Where the
/// contents merge cleanly, each term that holds a file has the one merged
/// text. `None` where jj does not write the conflict as text (a symlink,
/// directory or submodule conflict, or a value the store refuses to read),
/// and where the texts and the simplified terms do not match one to one.
fn conflict_texts(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    value: MergedTreeValue,
) -> Result<Option<ConflictTexts>, JjError> {
    let bit = |term: &Option<TreeValue>| match term {
        Some(TreeValue::File { executable, .. }) => Some(*executable),
        _ => None,
    };
    let simplified = value.simplify_by(|term| match term {
        Some(TreeValue::File { id, .. }) => Some(id.clone()),
        _ => None,
    });
    let base_bits: Vec<Option<bool>> = simplified.removes().map(bit).collect();
    let side_bits: Vec<Option<bool>> = simplified.adds().map(bit).collect();
    let jj_lib::conflicts::MaterializedTreeValue::FileConflict(file) =
        edit::materialized(store, path, value)?
    else {
        return Ok(None);
    };
    if file.ids.removes().count() != base_bits.len() || file.ids.adds().count() != side_bits.len() {
        return Ok(None);
    }
    let merged = jj_lib::files::merge(&file.contents, store.merge_options());
    if let Some(text) = merged.as_resolved() {
        let each = |bits: &[Option<bool>]| -> Vec<Option<(Vec<u8>, bool)>> {
            bits.iter()
                .map(|own| own.map(|own| (text.to_vec(), own)))
                .collect()
        };
        return Ok(Some(ConflictTexts {
            executable: file.executable,
            bases: each(&base_bits),
            sides: each(&side_bits),
        }));
    }
    let (bases, sides) = merged.into_removes_adds();
    let (bases, sides): (Vec<_>, Vec<_>) = (bases.collect(), sides.collect());
    if bases.len() != base_bits.len() || sides.len() != side_bits.len() {
        return Ok(None);
    }
    Ok(Some(ConflictTexts {
        executable: file.executable,
        bases: held_texts(bases, &base_bits),
        sides: held_texts(sides, &side_bits),
    }))
}

/// Each of `texts` paired with the executable bit of its term in `bits`,
/// which the caller checks hold one bit per text: the text and the bit, or
/// `None` where the term holds no file ([`conflict_texts`]).
fn held_texts<T: Into<Vec<u8>>>(
    texts: Vec<T>,
    bits: &[Option<bool>],
) -> Vec<Option<(Vec<u8>, bool)>> {
    texts
        .into_iter()
        .zip(bits)
        .map(|(text, own)| own.map(|own| (text.into(), own)))
        .collect()
}

/// The values that the own change of a fix by hand at `path` is read from
/// ([`Repo::fix_line_hold`]), each once and none equal to `tip`, the
/// adopt's value there: `based`, its baseline's value there, where that
/// holds one value. Where the baseline holds a conflict that jj writes as
/// text ([`conflict_texts`]), each side as jj materializes the file, its
/// merged content outside the conflict regions with that side's text in
/// each region, so a line that came in cleanly from one side, from the trunk
/// or from another member, is no line of the fix. A side that holds no
/// file, as the side that deletes the file in a modify/delete conflict, is
/// read as each base of the conflict that holds one, with that base's own
/// executable bit: the fix's lines against it are its changes over that
/// base, the other side's kept edits and the fix's own, and a line neither
/// side touched is none of them. Where jj cancels every such base against a
/// side that holds the same file, as where that side changed only the
/// executable bit, each base of `based` as stored that holds a file is read
/// as its own value. Only a conflict of more than two sides can have a side
/// with no file and no base that holds one; that side is read as no file,
/// so every line of the adopt's file is the fix's against it.
/// Where both sides added the file, each side holds one and is read as jj
/// materializes it. A side that holds a file has the conflict's merged
/// executable bit, so a bit that came in cleanly from one side is no change
/// of the fix, or its own bit where the merged bit is in conflict. A
/// conflict that jj does not write as text (a symlink, directory or
/// submodule among its terms) is read side by side, each side's whole
/// value.
fn fix_starts(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    tip: &own_lines::Value,
    based: &MergedTreeValue,
) -> Result<Vec<own_lines::Value>, JjError> {
    let mut starts: Vec<own_lines::Value> = Vec::new();
    let mut keep = |start: own_lines::Value| {
        if start != *tip && !starts.contains(&start) {
            starts.push(start);
        }
    };
    if based.is_resolved() {
        keep(own_value(store, path, based)?);
        return Ok(starts);
    }
    let Some(texts) = conflict_texts(store, path, based.clone())? else {
        for side in based.adds() {
            keep(own_value(store, path, &Merge::resolved(side.clone()))?);
        }
        return Ok(starts);
    };
    let has_base = texts.bases.iter().any(Option::is_some);
    for side in texts.sides {
        match side {
            Some((content, own)) => keep(own_lines::Value::File {
                executable: texts.executable.unwrap_or(own),
                content,
            }),
            None if has_base => {
                for (content, executable) in texts.bases.iter().flatten() {
                    keep(own_lines::Value::File {
                        executable: *executable,
                        content: content.clone(),
                    });
                }
            }
            None => {
                let mut stored = false;
                for base in based.removes().flatten() {
                    keep(own_value(
                        store,
                        path,
                        &Merge::resolved(Some(base.clone())),
                    )?);
                    stored = true;
                }
                if !stored {
                    keep(own_lines::Value::Absent);
                }
            }
        }
    }
    Ok(starts)
}

/// The base and the tip at `path` of each of `changes`, the members that
/// change it, as [`own_lines`] reads them, in their order; `None` for one
/// whose base cannot be read ([`Repo::fix_line_hold`]).
fn member_ends(
    store: &jj_lib::store::Store,
    path: &RepoPath,
    changes: &[FileChange<'_>],
) -> Result<Vec<Option<(own_lines::Value, own_lines::Value)>>, JjError> {
    changes
        .iter()
        .map(|change| {
            change
                .base
                .as_ref()
                .map(|base| {
                    Ok((
                        own_value(store, path, base)?,
                        own_value(store, path, &change.at_tip)?,
                    ))
                })
                .transpose()
        })
        .collect()
}

/// What `tree` holds at `path`: a file, symlink, directory or conflict, or
/// nothing.
fn path_value_at(tree: &MergedTree, path: &RepoPath) -> Result<MergedTreeValue, JjError> {
    block_on(tree.path_value(path)).map_err(|error| store_error(&error))
}

/// `path` as a repository-internal path, `/`-separated.
fn internal_path(path: &str) -> Result<&RepoPath, JjError> {
    RepoPath::from_internal_string(path).map_err(|error| JjError::Revision {
        revision: path.to_owned(),
        detail: error.to_string(),
    })
}

/// Whether `path` names a file that a tree can hold.
///
/// It must be a repository-internal path, `/`-separated, that jj can read,
/// and not the root. A string with an empty component, such as `a//b`, `/x`
/// or `x/`, names no file, and nothing holds it.
pub fn is_repository_path(path: &str) -> bool {
    RepoPath::from_internal_string(path).is_ok_and(|path| !path.is_root())
}

/// Whether `tree` holds anything at `path` (repository-internal,
/// `/`-separated): a file, symlink, directory or conflict. A string that
/// names no file, the empty one or one jj cannot read as a path, is held by
/// nothing.
fn tree_holds(tree: &MergedTree, path: &str) -> Result<bool, JjError> {
    let Ok(path) = RepoPath::from_internal_string(path) else {
        return Ok(false);
    };
    if path.is_root() {
        return Ok(false);
    }
    let value = block_on(tree.path_value(path)).map_err(|error| store_error(&error))?;
    Ok(!value.is_absent())
}

/// What a replay of a range holds, and how many of its commits it replayed.
#[derive(Debug)]
struct Replay {
    outcome: RebaseOutcome,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "read by the tests of where a replay stops")
    )]
    replayed: usize,
}

/// Replays `base..revision` onto a target and classifies the resulting content.
///
/// A read, not a mutation, in the same dropped-transaction style as
/// [`Repo::uncarried_resolution_paths`], on a reading whose commit store keeps
/// the replays in memory ([`Repo::scratch`]). Each commit is placed where `jj
/// duplicate -r <range> -d <onto>` puts it, by the rewrite that command runs
/// (see [`replay_range`]).
fn probe_revision(repo: &Repo, base: &str, revision: &str, onto: &str) -> Result<Replay, JjError> {
    let base = repo.commit(base)?;
    let revision = repo.commit(revision)?;
    let onto = repo.commit(onto)?;
    let targets = repo.range_newest_first(std::slice::from_ref(base.id()), revision.id())?;
    if targets.is_empty() {
        // Nothing to replay: the range holds no commit that `onto` lacks, so
        // its content is already there. A merge without squashing lands here.
        return Ok(Replay {
            outcome: RebaseOutcome::Empty,
            replayed: 0,
        });
    }
    let mut tx = repo.repo.start_transaction();
    let replay = replay_range(tx.repo_mut(), &targets, onto.id())?;
    drop(tx);
    Ok(replay)
}

/// Replays `targets` — a `base..tip` range, children before parents — onto
/// `onto`, parents first, and classifies what the replays hold.
///
/// Placement is `jj duplicate`'s: a commit none of whose parents is in the
/// range goes onto `onto`, and every other commit onto the replays of its
/// in-range parents. That is exactly what `duplicate_commits` computes for a
/// `base..tip` range, since no parent outside such a range has an ancestor
/// inside it.
///
/// Every replay counts, not just the first: a branch of several commits
/// replays as several, and judging it by one of them answers a different
/// question. The first conflicted replay ends the replay, because it already
/// decides the outcome and because replaying past it does not scale: a commit
/// replayed onto a conflicted parent carries that conflict with its own change
/// added, so down a long branch the unresolved conflict can grow, and the later
/// replays then cost far more than the first. On the branches measured for this
/// change, replaying the whole range never finished.
fn replay_range(
    mut_repo: &mut MutableRepo,
    targets: &[JjCommitId],
    onto: &JjCommitId,
) -> Result<Replay, JjError> {
    let mut replays: HashMap<&JjCommitId, JjCommitId> = HashMap::new();
    let mut all_empty = true;
    for original in targets.iter().rev() {
        let commit = mut_repo
            .store()
            .get_commit(original)
            .map_err(|error| store_error(&error))?;
        let mut parents = Vec::new();
        for parent in commit.parent_ids() {
            if let Some(replayed) = replays.get(parent)
                && !parents.contains(replayed)
            {
                parents.push(replayed.clone());
            }
        }
        if parents.is_empty() {
            parents.push(onto.clone());
        }
        let rewriter = CommitRewriter::new(mut_repo, commit, parents);
        let replayed = block_on(async {
            rewriter
                .rebase()
                .await?
                .clear_rewrite_source()
                .generate_new_change_id()
                .write()
                .await
        })
        .map_err(|error| native_store_error(&error, mut_repo.store()))?;
        if replayed.has_conflict() {
            return Ok(Replay {
                outcome: RebaseOutcome::Conflicted,
                replayed: replays.len() + 1,
            });
        }
        all_empty = all_empty
            && block_on(replayed.is_empty(mut_repo.index()))
                .map_err(|error| store_error(&error))?;
        let _ = replays.insert(original, replayed.id().clone());
    }
    Ok(Replay {
        outcome: if all_empty {
            RebaseOutcome::Empty
        } else {
            RebaseOutcome::CleanNonEmpty
        },
        replayed: replays.len(),
    })
}

/// A backend failure while probing, named for the store that failed.
fn store_error(error: &jj_lib::backend::BackendError) -> JjError {
    JjError::Open {
        path: "commit store".to_owned(),
        detail: error.to_string(),
    }
}

fn native_store_error(error: &BackendError, store: &jj_lib::store::Store) -> JjError {
    native_open_error(&"commit store", error, store)
}

/// jj-lib's git backend of `store`, where a [`scratch::ScratchBackend`] reads
/// through one too.
fn git_backend(store: &jj_lib::store::Store) -> Option<&GitBackend> {
    store.backend_impl::<GitBackend>().or_else(|| {
        store
            .backend_impl::<scratch::ScratchBackend>()
            .map(scratch::ScratchBackend::git)
    })
}

/// Whether git lists shallow roots for `store`'s repository now, or cannot
/// read its list, as gix reads it for jj-lib's git backend. A repository on
/// another backend lists none.
fn git_lists_shallow_roots(store: &jj_lib::store::Store) -> bool {
    git_backend(store).is_some_and(|backend| {
        !backend
            .git_repo()
            .shallow_commits()
            .is_ok_and(|roots| roots.is_none())
    })
}

/// Whether jj-lib's git backend for `repo` may read a commit with other
/// parents than `repo`'s index recorded for it ([`Repo::change_ids_between`]),
/// as far as a cheap check can tell, given whether git listed shallow roots
/// before `repo`'s loader read any commit (`shallow_before`). A repository on
/// another backend reads the parents its index holds.
///
/// The backend applies the replace refs gix found when it opened the
/// repository, and reads git's shallow roots once, at its first commit read,
/// and keeps them while the store lives. So this reads one of `repo`'s heads
/// through the backend, to make that first read happen now if the load did
/// not, and takes the backend for one that lists shallow roots if git listed
/// them before or after it. A backend that could not read a head, so that
/// its list may still be read later, counts as one that rewrites parents.
///
/// Replace refs count in two ways: a replacement in effect for this reading,
/// and any ref under `refs/replace/`, in effect or not. The index keeps the
/// parents jj read when it indexed a commit, so a replacement in effect then
/// and not now (`GIT_NO_REPLACE_OBJECTS=1` or `core.useReplaceRefs=false`
/// for this process) also makes the two differ while its ref stays. A list
/// that cannot be read counts as one with a ref. What no check here can see
/// is a replace ref that was deleted after jj indexed through it: the index
/// keeps the replacement's parents until `jj debug reindex`.
fn backend_may_rewrite_parents(repo: &ReadonlyRepo, shallow_before: bool) -> bool {
    let store = repo.store();
    let Some(backend) = git_backend(store) else {
        return false;
    };
    let root = store.root_commit_id();
    let read = repo
        .view()
        .heads()
        .iter()
        .filter(|head| *head != root)
        .any(|head| block_on(backend.read_commit(head)).is_ok());
    let git = backend.git_repo();
    let replaced = git.objects.store_ref().replacements().next().is_some();
    let listed = git.references().map_or(true, |platform| {
        platform
            .prefixed("refs/replace/")
            .map_or(true, |mut refs| refs.next().is_some())
    });
    !read || shallow_before || git_lists_shallow_roots(store) || replaced || listed
}

fn native_open_error(
    at: &dyn std::fmt::Display,
    error: &(dyn std::error::Error + 'static),
    store: &jj_lib::store::Store,
) -> JjError {
    let path = at.to_string();
    let detail = error.to_string();
    if let Some(lock) = native_ref_lock(error, store) {
        JjError::OpenRefLocked { path, detail, lock }
    } else {
        JjError::Open { path, detail }
    }
}

fn native_ref_lock(
    error: &(dyn std::error::Error + 'static),
    store: &jj_lib::store::Store,
) -> Option<PathBuf> {
    ref_lock::from_native(error, || {
        let backend = git_backend(store)?;
        Some(backend.git_repo().common_dir().to_owned())
    })
}

fn native_ref_error_detail(
    mut detail: String,
    error: &(dyn std::error::Error + 'static),
    store: &jj_lib::store::Store,
) -> String {
    if let Some(lock) = native_ref_lock(error, store) {
        ref_lock::append_advice(&mut detail, &lock);
    }
    detail
}

/// A failure to evaluate a revset that reads `revision`, named for it.
fn revset_error(revision: &str) -> impl Fn(RevsetEvaluationError) -> JjError + Copy {
    move |error| JjError::Revision {
        revision: revision.to_owned(),
        detail: error.to_string(),
    }
}

/// What a directory is to a checkout, read from its `.jj/repo` pointer and the
/// name its working-copy state records.
///
/// This is the proof `finish` needs before removing a directory and `start`
/// needs before adopting one. With `workspaces` free to point anywhere, the
/// path knives derives for a branch can hold anything — another repository's
/// workspace, a workspace of this checkout registered under another name, or a
/// directory that was never one — and `jj workspace forget` exits 0 for a name
/// it does not know, so it proves nothing. Store identity alone is one field
/// short: a live workspace of this checkout named `other` sitting at the path
/// would read as ours and be removed. The checkout itself has a store there,
/// not a pointer, so it is never its own workspace. A symbolic link at the path
/// is reported as one rather than followed: `remove_dir_all` unlinks a link
/// instead of descending, so acting on what it points at would say "removed"
/// about a directory that is still there.
#[derive(Debug, PartialEq, Eq)]
pub enum WorkspaceIdentity {
    /// A workspace of the checkout, with the name its working copy records.
    Ours(WorkspaceName),
    /// A workspace of the checkout whose working-copy state could not be read, so
    /// its name is unknown; the detail says why.
    Unreadable(String),
    /// A workspace of another repository: the store its pointer names.
    Foreign(PathBuf),
    /// A repository in its own right — `.jj/repo` is a store, not a pointer — which
    /// is what the checkout itself, or another checkout, looks like from here.
    Repository,
    /// A symbolic link, with its target.
    SymbolicLink(PathBuf),
    /// No jj workspace at all: nothing claims to be one here.
    NotAWorkspace,
}

pub fn workspace_identity(directory: &Path, checkout: &Path) -> WorkspaceIdentity {
    if let Ok(target) = std::fs::read_link(directory) {
        return WorkspaceIdentity::SymbolicLink(target);
    }
    let pointer = directory.join(".jj").join("repo");
    // A pointer this code cannot even look at is not a missing one: `.jj` may
    // be there, unreadable, with work under it.
    match std::fs::metadata(&pointer) {
        Ok(found) if found.is_dir() => return WorkspaceIdentity::Repository,
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return WorkspaceIdentity::NotAWorkspace;
        }
        Err(error) => return WorkspaceIdentity::Unreadable(error.to_string()),
    }
    // A `.jj/repo` that cannot be resolved is a workspace this code cannot
    // read, not a directory that is no workspace: something here claims to be
    // one, and what claims that must not be forgotten or removed as if it had
    // nothing in it.
    let store = match Repo::repository_store_path(directory) {
        Ok(store) => store,
        Err(error) => return WorkspaceIdentity::Unreadable(error.to_string()),
    };
    let Ok(expected) = Repo::repository_store_path(checkout) else {
        return WorkspaceIdentity::Unreadable(format!(
            "the repository of {} could not be read",
            checkout.display()
        ));
    };
    // One store reached through two spellings is one repository: the canonical
    // spelling joins a bind mount to its source only where the mount table can
    // be read, and the device and inode join them where it cannot.
    if !crate::spelling::FileId::same(&store, &expected) {
        return WorkspaceIdentity::Foreign(store);
    }
    match workspace_name_at(directory) {
        Ok(name) => WorkspaceIdentity::Ours(name),
        Err(error) => WorkspaceIdentity::Unreadable(error.to_string()),
    }
}

/// Whether `directory` is `checkout`'s workspace named `name`.
pub fn is_workspace_named(directory: &Path, checkout: &Path, name: &WorkspaceName) -> bool {
    workspace_identity(directory, checkout) == WorkspaceIdentity::Ours(name.clone())
}

fn load_workspace(path: &Path, settings: &UserSettings) -> Result<Workspace, WorkspaceLoadError> {
    default_workspace_loader_factory().create(path)?.load(
        settings,
        &default_backend_factories(),
        &default_working_copy_factories(),
    )
}

/// The workspace name a directory's working-copy state records.
fn workspace_name_at(directory: &Path) -> Result<WorkspaceName, JjError> {
    let settings = repo_settings(directory, Signing::Off)?;
    let workspace = load_workspace(directory, &settings).map_err(|error| JjError::Open {
        path: directory.display().to_string(),
        detail: error.to_string(),
    })?;
    Ok(WorkspaceName::new(workspace.workspace_name().as_str()))
}

/// Uses jj porcelain because workspace creation updates jj's workspace metadata and filesystem layout.
///
/// The destination's parent is created first: a configured `workspaces`
/// directory need not exist yet, and the released `jj` refuses a destination
/// whose parent is missing (`Cannot access …: No such file or directory`).
/// Wait for a known packed-ref lock before jj can create a partial workspace.
/// Other failures keep jj's original error and only clean up an empty destination.
pub fn add_workspace(
    repo: &Path,
    name: &str,
    destination: &Path,
    revision: &str,
) -> Result<(), JjError> {
    wait_for_workspace_packed_refs(repo)?;
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(|error| JjError::Process {
            program: format!("create {}", parent.display()),
            detail: error.to_string(),
        })?;
    }
    let existed = destination.exists();
    let repo = path(repo);
    let shown = path(destination);
    let added = command(
        "jj",
        [
            "--repository",
            &repo,
            "workspace",
            "add",
            "--name",
            name,
            "-r",
            revision,
            &shown,
        ],
    );
    if added.is_err() && !existed && is_empty_directory(destination) {
        let _ = std::fs::remove_dir(destination);
    }
    added.map(|_| ())
}

/// Observe, but never take or remove, the packed-ref lock. Match Gitoxide's
/// quadratic, jittered wait, bounded by the configured time when it is finite.
fn wait_for_workspace_packed_refs(repo: &Path) -> Result<(), JjError> {
    let Ok(git_dir) = backing_git_dir(repo) else {
        return Ok(());
    };
    let Some(common) =
        ref_lock::common_dir(crate::bind::git_command().arg("--git-dir").arg(&git_dir))
    else {
        return Ok(());
    };
    if ref_lock::local_packed_refs_lock(&common).is_none() {
        return Ok(());
    }

    let timeout_ms = workspace_packed_refs_timeout(&git_dir)?;
    // Gitoxide treats any negative value as waiting forever.
    let timeout = u64::try_from(timeout_ms).map_or(Duration::MAX, Duration::from_millis);
    let started = std::time::Instant::now();
    let mut attempt = 1_u64;
    while let Some(lock) = ref_lock::local_packed_refs_lock(&common) {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(JjError::Process {
                program: "jj workspace add".to_owned(),
                detail: format!(
                    "refusing to create a workspace while a packed-ref lock exists\n{}",
                    ref_lock::Advice(&lock)
                ),
            });
        }
        let millis = (attempt * attempt).min(1000);
        let jittered = millis * (750 + crate::lock::random_u64() % 501) / 1000;
        std::thread::sleep(Duration::from_millis(jittered.max(1)).min(remaining));
        attempt = (attempt + 1).min(32);
    }
    Ok(())
}

fn workspace_packed_refs_timeout(git_dir: &Path) -> Result<i64, JjError> {
    const PROGRAM: &str = "git config --get core.packedRefsTimeout";
    let output = crate::bind::without_repository_variables(&mut Command::new("git"))
        .env_remove("GIT_CONFIG")
        .arg("--git-dir")
        .arg(git_dir)
        .args([
            "config",
            "--includes",
            "--type=int",
            "--get",
            "core.packedRefsTimeout",
        ])
        .output()
        .map_err(|error| JjError::Process {
            program: PROGRAM.to_owned(),
            detail: error.to_string(),
        })?;
    match output.status.code() {
        Some(0) => String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .map_err(|error: std::num::ParseIntError| JjError::Parse {
                detail: format!("{PROGRAM}: {error}"),
            }),
        // `git config --get` exits 1 without output when the key is absent.
        // In that case Gitoxide waits 1000ms for the packed-ref lock.
        Some(1) if output.stdout.is_empty() && output.stderr.is_empty() => Ok(1000),
        _ => Err(JjError::Command {
            program: PROGRAM.to_owned(),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        }),
    }
}

fn is_empty_directory(directory: &Path) -> bool {
    std::fs::read_dir(directory).is_ok_and(|mut entries| entries.next().is_none())
}

/// Removes the Git worktree registration at `destination` when git itself
/// reports it `prunable` — its working tree is gone — and says what it found.
///
/// A colocated `jj workspace add` registers the new directory as a Git worktree
/// under `.git/worktrees/<name>` and `jj workspace forget` unregisters it. A
/// directory removed before the forget (by hand, or by a jj that did not
/// unlink) leaves the registration behind, and the next `add` at that path
/// fails on it. Only a prunable registration is touched: `git worktree remove`
/// on a live one would delete its directory. A locked registration is never
/// prunable and stays; with nothing at its path it is reported
/// [`StaleRegistration::Locked`], since the path may be another machine's live
/// workspace in a shared store.
pub fn remove_prunable_worktree(
    checkout: &Path,
    destination: &Path,
) -> Result<StaleRegistration, JjError> {
    remove_stale_worktree(checkout, destination, StaleLock::Kept)
}

/// [`remove_prunable_worktree`] for a workspace being finished, which also
/// unlocks and removes a locked registration whose directory is gone.
///
/// A lock keeps another tool's prune off a live workspace; the workspace
/// `finish` ends is not live, and git would otherwise keep its registration,
/// so the next `start` at that path fails on "a missing but locked worktree".
/// The lock is overridden whatever its reason. Only the registration at
/// `destination` is touched, and only while nothing is at that path.
pub fn remove_finished_worktree(
    checkout: &Path,
    destination: &Path,
) -> Result<StaleRegistration, JjError> {
    remove_stale_worktree(checkout, destination, StaleLock::Cleared)
}

/// What became of the Git worktree registration at a workspace path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleRegistration {
    /// None was registered there, or its directory is present.
    None,
    /// The registration's directory was gone, and the registration is removed.
    Removed,
    /// The registration is locked and nothing is at its path; it was kept.
    Locked,
    /// The registration's working tree is gone, but something that is not a
    /// directory — a dangling symbolic link, a file — is at its path. Kept:
    /// git will not remove a registration whose path it cannot validate, and
    /// what is there is not knives' to delete. [`path_occupant`] names it.
    Occupied,
}

/// What is at `path`, for a message about a path that holds something other
/// than a directory: `a dangling symbolic link to <target>`, or `a file`.
pub fn path_occupant(path: &Path) -> String {
    match std::fs::read_link(path) {
        Ok(target) if !path.exists() => {
            format!("a dangling symbolic link to {}", target.display())
        }
        Ok(target) => format!("a symbolic link to {}", target.display()),
        Err(_) => "a file".to_owned(),
    }
}

/// What [`remove_stale_worktree`] does with a locked registration whose
/// directory is gone.
#[derive(Clone, Copy)]
enum StaleLock {
    Kept,
    Cleared,
}

fn remove_stale_worktree(
    checkout: &Path,
    destination: &Path,
    stale_lock: StaleLock,
) -> Result<StaleRegistration, JjError> {
    let checkout = path(checkout);
    let listing = command("git", ["-C", &checkout, "worktree", "list", "--porcelain"])?;
    // Newer git lists a worktree whose path is now a symbolic link under the
    // link's target, so the target names the registration at `destination` too.
    let mut wanted = vec![comparable_path(destination)];
    if let Ok(target) = std::fs::read_link(destination) {
        let target = destination
            .parent()
            .map_or_else(|| target.clone(), |parent| parent.join(&target));
        wanted.push(comparable_path(&lexically_normal(&target)));
    }
    let Some((entry, registered)) = listing.split("\n\n").find_map(|entry| {
        entry
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("worktree "))
            .filter(|registered| wanted.contains(&comparable_path(Path::new(registered))))
            .map(|registered| (entry, registered))
    }) else {
        return Ok(StaleRegistration::None);
    };
    let prunable = entry.lines().any(|line| line.starts_with("prunable"));
    let locked = entry
        .lines()
        .any(|line| line == "locked" || line.starts_with("locked "));
    let vanished = matches!(
        std::fs::symlink_metadata(destination),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    );
    // A registration whose path holds something other than a directory has no
    // working tree there, whatever git says of it.
    if !vanished && !destination.is_dir() {
        return Ok(StaleRegistration::Occupied);
    }
    // git finds a registration by the path it recorded, which may spell the
    // directory through another mount than `destination` does.
    if locked && vanished {
        match stale_lock {
            StaleLock::Kept => return Ok(StaleRegistration::Locked),
            StaleLock::Cleared => {
                command("git", ["-C", &checkout, "worktree", "unlock", registered])?;
            }
        }
    } else if !prunable {
        return Ok(StaleRegistration::None);
    }
    command("git", ["-C", &checkout, "worktree", "remove", registered])?;
    Ok(StaleRegistration::Removed)
}

/// `directory` with its parent spelled canonically ([`crate::spelling::canonical`]),
/// so a path git recorded through one spelling of a directory — resolved
/// through symbolic links, read through a bind mount — compares equal to the
/// one this tool computed through another. The directory itself need not exist.
fn comparable_path(directory: &Path) -> PathBuf {
    match (directory.parent(), directory.file_name()) {
        (Some(parent), Some(name)) => crate::spelling::canonical(parent)
            .map_or_else(|_| directory.to_path_buf(), |parent| parent.join(name)),
        _ => directory.to_path_buf(),
    }
}

pub(crate) enum OriginTrunk {
    NotRepository,
    Missing,
    Reference(String),
}

pub(crate) fn origin_trunk(consumer: &Path) -> Result<OriginTrunk, JjError> {
    let consumer = path(consumer);
    let Some(inside_work_tree) = command_or_none(command(
        "git",
        ["-C", &consumer, "rev-parse", "--is-inside-work-tree"],
    ))?
    else {
        return Ok(OriginTrunk::NotRepository);
    };
    if inside_work_tree.trim() != "true" {
        return Ok(OriginTrunk::NotRepository);
    }

    if let Some(branch) = command_or_none(command(
        "git",
        ["-C", &consumer, "rev-parse", "--abbrev-ref", "origin/HEAD"],
    ))? {
        let branch = branch.trim();
        if branch.starts_with("origin/") && branch != "origin/HEAD" {
            return Ok(OriginTrunk::Reference(branch.to_owned()));
        }
    }

    for branch in ["origin/main", "origin/master"] {
        if command_or_none(command(
            "git",
            ["-C", &consumer, "rev-parse", "--verify", branch],
        ))?
        .is_some()
        {
            return Ok(OriginTrunk::Reference(branch.to_owned()));
        }
    }
    Ok(OriginTrunk::Missing)
}

/// Reads a consumer pin file from the published default branch so a stale checkout
/// cannot produce a false BEHIND finding.
///
/// Returns `Ok(None)` when the path is not a repository or its origin trunk, ref,
/// or file is absent. Propagates process and parsing failures rather than treating
/// an unavailable Git command as missing consumer data.
pub fn file_at_origin_trunk(
    consumer: &Path,
    file: &str,
) -> Result<Option<(String, usize)>, JjError> {
    let OriginTrunk::Reference(branch) = origin_trunk(consumer)? else {
        return Ok(None);
    };
    file_at_ref(consumer, &branch, file)
}

pub(crate) fn file_at_ref(
    consumer: &Path,
    branch: &str,
    file: &str,
) -> Result<Option<(String, usize)>, JjError> {
    let consumer = path(consumer);
    let revision = format!("{branch}:{file}");
    let Some(content) = command_or_none(command("git", ["-C", &consumer, "show", &revision]))?
    else {
        return Ok(None);
    };
    let behind = match command(
        "git",
        ["-C", &consumer, "rev-list", "--count", branch, "^HEAD"],
    ) {
        Ok(behind) => behind,
        Err(JjError::Command { .. }) => return Ok(Some((content, 0))),
        Err(error) => return Err(error),
    };
    let behind = behind
        .trim()
        .parse::<usize>()
        .map_err(|error| JjError::Parse {
            detail: error.to_string(),
        })?;
    Ok(Some((content, behind)))
}

/// Uses jj porcelain because jj-lib's tree-diff iterator exposes repository paths, not CLI-normalized strings.
pub fn changed_files(repo: &Path, revision: &str) -> Result<Vec<String>, JjError> {
    changed_files_for_diff_args(repo, &["-r", revision])
}

/// Files that differ between two commits.
///
/// A tree diff, not a revset range. `jj diff -r 'A..B'` fails with "Cannot diff revsets with
/// gaps in" whenever B is not a clean descendant of A, which on a fork is the common case;
/// `--from`/`--to` compares two trees and always has an answer.
pub fn changed_files_between(repo: &Path, from: &str, to: &str) -> Result<Vec<String>, JjError> {
    changed_files_for_diff_args(repo, &["--from", from, "--to", to])
}

/// One file's text at `revision`, or `None` when the revision has no such path.
///
/// Only jj's "No such path" reads as `None`; an unresolvable revision or any
/// other failure is an error, so a mistyped trunk never reads as "no template".
pub fn file_text(repo: &Path, revision: &str, file: &str) -> Result<Option<String>, JjError> {
    let repo_path = path(repo);
    // `jj file show` resolves a bare path against the caller's cwd, not the
    // repository; the `root:` fileset names it repo-relative from anywhere.
    let fileset = format!(
        "root:\"{}\"",
        file.replace('\\', "\\\\").replace('"', "\\\"")
    );
    match command(
        "jj",
        [
            "--repository",
            repo_path.as_str(),
            "--ignore-working-copy",
            "file",
            "show",
            "-r",
            revision,
            fileset.as_str(),
        ],
    ) {
        Ok(text) => Ok(Some(text)),
        Err(JjError::Command { stderr, .. }) if stderr.contains("No such path") => Ok(None),
        Err(error) => Err(error),
    }
}

/// The `--git` diff between two commits with no context lines, so every `+`
/// line is an addition and hunk headers give exact new-file line numbers.
///
/// Decoded lossily: a branch that adds a Latin-1 or binary file is still a
/// diff to scan, and a replacement character never completes a configured term.
pub fn diff_git(repo: &Path, from: &str, to: &str) -> Result<String, JjError> {
    let repo_path = path(repo);
    command_output(
        "jj",
        &[
            "--repository",
            repo_path.as_str(),
            "--ignore-working-copy",
            "diff",
            "--git",
            "--context",
            "0",
            "--from",
            from,
            "--to",
            to,
        ],
    )
    .map(|(stdout, _)| stdout)
}

fn changed_files_for_diff_args(repo: &Path, diff_args: &[&str]) -> Result<Vec<String>, JjError> {
    let repo_path = path(repo);
    let mut args = vec![
        "--repository",
        repo_path.as_str(),
        "--ignore-working-copy",
        "diff",
        "--name-only",
    ];
    args.extend_from_slice(diff_args);
    let output = process_limit::output(
        crate::bind::without_repository_variables(&mut Command::new("jj"))
            .current_dir(repo)
            .args(args),
    )
    .map_err(|error| JjError::Process {
        program: "jj".to_owned(),
        detail: error.to_string(),
    })?;
    if !output.status.success() {
        return Err(JjError::Command {
            program: "jj".to_owned(),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    let output = String::from_utf8(output.stdout).map_err(|error| JjError::Parse {
        detail: error.to_string(),
    })?;
    Ok(output
        .lines()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

/// Array form, for the common fixed-shape invocation.
fn command<const N: usize>(program: &str, args: [&str; N]) -> Result<String, JjError> {
    command_args(program, &args)
        .map_err(|error| diagnose_local_command_failure(program, &args, error))
}

/// How many times one fetch may run while its ref updates keep failing.
///
/// Measured on one shared clone with fetches running in other sessions: most
/// losers win on the second attempt, and under continuous contention three
/// attempts still failed 8 runs in 20. Five keep the whole wait under 1.5 s.
const FETCH_ATTEMPTS: u8 = 5;
/// The linear retry step. Each wait adds up to one more step of jitter.
const FETCH_RETRY_STEP_MILLIS: u64 = 100;

/// Run a fetch, retrying only when another writer holds or won its ref update.
///
/// A fetch is idempotent: the next attempt updates whatever refs the winning
/// writer left behind. git reports every ref-lock failure as `cannot lock ref`,
/// so one that is no race (a lock file a crashed git left behind, a ref
/// directory it may not write) reads the same and costs the retries before
/// its error returns. Every other error returns unchanged on its first attempt.
fn fetch_command(program: &str, args: &[&str]) -> Result<String, JjError> {
    let mut retries = 0;
    loop {
        let trace = ref_lock::FetchTrace::new();
        match command_args_with_trace(program, args, trace.as_ref()) {
            Err(JjError::Command { stderr, .. })
                if retries + 1 < FETCH_ATTEMPTS && is_ref_update_race(&stderr) =>
            {
                retries += 1;
                std::thread::sleep(fetch_retry_pause(retries));
            }
            result => {
                return result.map_err(|error| {
                    diagnose_fetch_failure((program, args), error, retries, trace.as_ref())
                });
            }
        }
    }
}

fn diagnose_local_command_failure(program: &str, args: &[&str], mut error: JjError) -> JjError {
    if program == "jj"
        && let ["--repository", repo, ..] = args
        && let JjError::Command { stderr, .. } = &mut error
    {
        ref_lock::append_from_stderr(stderr, || backing_git_common_dir(Path::new(repo)));
    }
    error
}

fn diagnose_fetch_failure(
    (program, args): (&str, &[&str]),
    mut error: JjError,
    retries: u8,
    trace: Option<&ref_lock::FetchTrace>,
) -> JjError {
    if let JjError::Command { stderr, .. } = &mut error {
        let jj_fetch_repo = match (program, args) {
            (
                "jj",
                [
                    "--repository",
                    repo,
                    "--ignore-working-copy",
                    "git",
                    "fetch",
                    "--all-remotes",
                ],
            ) => Some(Path::new(repo)),
            _ => None,
        };
        let lock = trace.and_then(|trace| match (program, args) {
            ("jj", _) => jj_fetch_repo.and_then(|repo| {
                trace.jj_fetch_obstruction(stderr, || backing_git_common_dir(repo))
            }),
            (
                "git",
                [
                    "-C",
                    repo,
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--prune",
                    _,
                    specs @ ..,
                ],
            ) => trace.obstruction(
                || ref_lock::common_dir(&mut crate::bind::git(Path::new(repo))),
                specs,
            ),
            ("git", ["--git-dir", git_dir, "fetch", _, specs @ ..]) => trace.obstruction(
                || ref_lock::common_dir(crate::bind::git_command().args(["--git-dir", git_dir])),
                specs,
            ),
            _ => None,
        });
        let rejected_locks = if retries > 0
            && let Some(repo) = jj_fetch_repo
        {
            ref_lock::from_jj_fetch_rejection(stderr, || backing_git_common_dir(repo))
        } else {
            Vec::new()
        };
        if retries > 0 && is_ref_update_race(stderr) {
            let _ = write!(
                stderr,
                "; fetch was retried {retries} times after ref-update failures"
            );
        }
        for lock in lock.into_iter().chain(rejected_locks) {
            ref_lock::append_advice(stderr, &lock);
        }
    }
    error
}

fn backing_git_common_dir(repo: &Path) -> Option<PathBuf> {
    let git_dir = backing_git_dir(repo).ok()?;
    ref_lock::common_dir(crate::bind::git_command().arg("--git-dir").arg(git_dir))
}

fn is_ref_update_race(stderr: &str) -> bool {
    stderr.contains("Failed to update refs")
        || stderr.contains("cannot lock ref")
        || (stderr.contains("Unable to create '") && stderr.contains(".lock': File exists"))
}

fn fetch_retry_pause(retry: u8) -> Duration {
    Duration::from_millis(
        FETCH_RETRY_STEP_MILLIS * u64::from(retry)
            + crate::lock::random_u64() % FETCH_RETRY_STEP_MILLIS,
    )
}

/// Runs a dynamically shaped command and returns both output streams on success.
/// jj's colour is off here as in [`command_args`].
fn command_output(program: &str, args: &[&str]) -> Result<(String, String), JjError> {
    let mut command = Command::new(program);
    crate::bind::without_repository_variables(&mut command);
    if program == "jj" {
        command.arg("--color=never");
    }
    let output = process_limit::output(command.args(args)).map_err(|error| JjError::Process {
        program: program.to_owned(),
        detail: error.to_string(),
    })?;
    if !output.status.success() {
        let error = JjError::Command {
            program: format!("{program} {}", args.join(" ")),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        };
        return Err(diagnose_local_command_failure(program, args, error));
    }
    Ok((
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// Every jj spawn here is parsed, so jj's colour is off whatever `ui.color`
/// says: `always` would otherwise thread escape codes into ids and TOML.
fn command_args(program: &str, args: &[&str]) -> Result<String, JjError> {
    command_args_with_trace(program, args, None)
}

fn command_args_with_trace(
    program: &str,
    args: &[&str],
    trace: Option<&ref_lock::FetchTrace>,
) -> Result<String, JjError> {
    let mut command = Command::new(program);
    crate::bind::without_repository_variables(&mut command);
    if program == "jj" {
        command.arg("--color=never");
    } else if program == "git" && matches!(args, ["-C" | "--git-dir", _, "fetch", ..]) {
        ref_lock::git_messages_in_english(&mut command);
    }
    if let Some(trace) = trace {
        trace.capture(&mut command);
    }
    let output = process_limit::output(command.args(args)).map_err(|error| JjError::Process {
        program: program.to_owned(),
        detail: error.to_string(),
    })?;
    if output.status.success() {
        String::from_utf8(output.stdout).map_err(|error| JjError::Parse {
            detail: error.to_string(),
        })
    } else {
        Err(JjError::Command {
            program: program.to_owned(),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

fn command_or_none(result: Result<String, JjError>) -> Result<Option<String>, JjError> {
    match result {
        Ok(output) => Ok(Some(output)),
        Err(JjError::Command { .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Drive a jj-lib future to completion without an executor.
///
/// Sound only because every future polled here resolves without a wakeup:
/// jj-lib's default store, index and working-copy implementations are
/// synchronous behind async signatures (as of the sjawhar/jj 0.46.0 build
/// pinned when this was written, `Index::is_ancestor` and `common_ancestors`
/// included; for the 0.48.0 build pinned in Cargo.toml now, the git store's
/// commit and tree reads and the default index's `resolve_commit_id_prefix`,
/// `has_id`, `is_ancestor` and `common_ancestors` were re-read and still
/// are). The one that waits, a gitattributes filter driver's, waits on a
/// oneshot its worker thread fills, and the loop below polls it again until
/// that thread is done. A future that waited for a wakeup an executor gives
/// would spin here forever, since the noop waker never fires. Re-check this on
/// every jj-lib bump; the day it stops holding, replace with a real executor
/// such as `pollster`.
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        std::thread::yield_now();
    }
}

fn commit_id(id: &JjCommitId) -> CommitId {
    CommitId::new(id.to_string())
}

fn path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// One release write — a fresh flat merge or a duplicate of a prior cut —
/// applied and bookmarked as a single described operation.
#[derive(Debug)]
pub struct ReleaseWrite<'a> {
    /// Duplicate this commit onto the new parents; `None` builds a fresh flat
    /// merge of exactly `parents`.
    pub source: Option<&'a CommitId>,
    pub parents: &'a [CommitId],
    /// What the source's own change is measured against ([`Measured`]).
    pub measured: Measured<'a>,
    /// `None` keeps the source's own message (fresh merges must name one).
    pub message: Option<&'a str>,
    /// Point this bookmark at the written commit, sideways moves allowed —
    /// callers that pass one have already established the move is safe (see
    /// [`set_bookmark_anywhere`]). When it named the source, the write replaces
    /// the source, which is abandoned once nothing else rests on it.
    pub bookmark: Option<&'a str>,
    /// The remote the bookmark publishes to. Its tracked ref of the bookmark
    /// is the published position the next push replaces, so it does not keep
    /// a replaced source.
    pub publish_remote: Option<&'a str>,
    /// Every earlier write of the bookmark's name this repository holds
    /// ([`crate::release_model::EarlierWrites`]). Each one that is a visible
    /// head nothing rests on — a replaced commit once kept for a working copy
    /// that has since moved on — is abandoned in the same operation, and so
    /// is each one the write itself leaves a head nothing holds
    /// ([`hide_exposed`]), unless the written commit carries conflicts.
    /// Unknown ones are skipped.
    pub earlier: &'a [CommitId],
    /// The operation-log description, `knives: …` by convention.
    pub operation: &'a str,
}

/// What a release write's source is measured against: the merge its own
/// change, its tree against that merge, is taken from ([`duplicated_from`]).
/// A fresh merge, which has no source, reads neither.
#[derive(Debug, Clone, Copy)]
pub enum Measured<'a> {
    /// Its own parents less these, the parents that are earlier writes of
    /// the name, never members
    /// ([`crate::release_model::EarlierWrites::carriers`]). With any, the
    /// source is first written again on its other parents with its own tree,
    /// so what the source resolved over a carrier becomes its own change and
    /// the duplicate keeps it.
    WithoutCarriers(&'a [CommitId]),
    /// The merge of these commits: every member of a release that holds
    /// members it does not merge as parents
    /// ([`crate::release_model::ReleaseReading::measured`]). For a release
    /// of plain commits they are the members its record keeps, its carrier's
    /// recorded members, none of them a parent of the source; for a release
    /// that merges a member onto its carrier, its member parents and the
    /// members its record keeps through that carrier. The source is first
    /// written again on them with its own tree, so its own change is what it
    /// holds over their merge: the plain commits' change over the carrier's
    /// tree, with what the carrier resolved over its members, or what the
    /// release resolved over its members; and the duplicate keeps it, as it
    /// keeps a fix by hand over a carrier. No plain commit and no carrier is
    /// a parent of what is written.
    Against(&'a [CommitId]),
}

impl Measured<'_> {
    /// `source`'s parents, or the commits in `repo` that its own change is
    /// measured against ([`duplicated_from`]).
    fn parents(
        self,
        repo: &Repo,
        source: &jj_lib::commit::Commit,
    ) -> Result<Vec<JjCommitId>, JjError> {
        match self {
            Self::WithoutCarriers(carriers) => Ok(without_carriers(source, carriers)),
            Self::Against(members) => Ok(resolved_parents(repo, members)?.1),
        }
    }
}

/// What a release write made, and what became of the commit it replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseWritten {
    pub commit: CommitId,
    /// The written commit's change id, which the edit event records.
    pub change: ChangeId,
    /// The source the bookmark moved off, when it named the source.
    pub replaced: Option<ReplacedRelease>,
    /// Earlier writes of the name ([`ReleaseWrite::earlier`]) abandoned here:
    /// visible heads nothing rests on any more.
    pub abandoned_earlier: Vec<CommitId>,
    /// The heads this write exposed and hid in the same operation
    /// ([`hide_exposed`]).
    pub hidden: Vec<HiddenHead>,
    /// The release logs the write resolved itself, as the union of their sides.
    pub unions: Vec<UnionedFile>,
    /// Whether the written commit holds its source's tree; `false` for a
    /// fresh merge, which has no source.
    pub same_tree_as_source: bool,
}

/// A commit a knives write abandoned because the write left it a visible
/// head nothing holds ([`hide_exposed`]), and why it was the write's to hide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenHead {
    pub commit: CommitId,
    /// The visible commit that rewrote it, or `None` when it is an earlier
    /// write of the name.
    pub superseded_by: Option<CommitId>,
}

/// A release log a release write resolved itself, as the union of its sides
/// ([`changelog_union`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnionedFile {
    /// The repository-internal path, `/`-separated.
    pub path: String,
    /// The first line of each block the union wrote, in the order written.
    /// Read as UTF-8 with replacement, because these only name the blocks to
    /// a reader; the file holds the bytes verbatim.
    pub first_lines: Vec<String>,
    /// Each `### ` heading the union left in more than one block of one
    /// section, where the blocks at a place are not plain `### ` lists in a
    /// file's one `[Unreleased]` section
    /// ([`changelog_union::Union::left_twice`]). Read as UTF-8 with
    /// replacement, as `first_lines` is.
    pub left_twice: Vec<String>,
}

/// A release log whose one `[Unreleased]` section holds a `### ` heading
/// more than once ([`repeated_headings`]).
///
/// It is in a tree that a release command writes or records, whoever placed
/// its lines. The command changes no line for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatedHeadings {
    /// The repository-internal path, `/`-separated.
    pub path: String,
    /// Each such heading line, without its line terminator, and how many
    /// times the section holds it, in the order the section first holds each.
    /// Read as UTF-8 with replacement, as [`UnionedFile::first_lines`] is.
    pub headings: Vec<(String, usize)>,
}

/// The commit a release write replaced under its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacedRelease {
    pub commit: CommitId,
    /// Why it stays; `None` when it was abandoned.
    pub kept: Option<String>,
}

/// A file an edit wrote as the plain merge of its new parents
/// ([`EditCandidate`]): the release's own change there answers a conflict
/// that this merge does not leave (spec R11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainMergedFile {
    /// The repository-internal path, `/`-separated.
    pub path: String,
    /// Whether the written release leaves the file conflicted.
    pub conflicted: bool,
    /// Whether the release had also changed lines outside that conflict, a
    /// hand change the plain merge does not carry ([`edit::changed_outside`]).
    pub hand_change_left_out: bool,
}

/// Write a release commit — and optionally its bookmark — as ONE operation.
///
/// Explicit commit ids, never bookmark names: a name can move between the
/// moment a release is planned and the moment it is cut, and the whole point of
/// a dated release is that it pins specific commits.
///
/// Flat by construction. A nested integration node was considered and rejected:
/// it makes dropping a landed parent harder, forces staleness detection to
/// recurse, and destroys the empty-merge invariant that makes a cut verifiable.
///
/// An empty parent set is refused rather than passed on: a caller that computed
/// its way to no parents would report the change it meant to make while the
/// composition stayed exactly as it was.
///
/// Never touches a working copy. The porcelain this replaces (`jj new
/// --no-edit`, `jj duplicate`) moved the working copy of whoever was working in the default
/// workspace on top of the release merge unless flagged off; a jj-lib write
/// cannot make that mistake, and it reports the created commit directly
/// instead of through parsed human-facing output.
///
/// A duplicate moved under the name its source carried replaces that source,
/// which would otherwise stay behind as a head no bookmark names. It is
/// abandoned in the same operation unless something else rests on it
/// ([`what_keeps`]) — a working copy on it or above it among them, since
/// rewriting that from here would leave the workspace stale.
///
/// The commit written already carries the union of every release log whose
/// conflict is one ([`union_release_logs`]), so whether it still carries
/// conflicts — which decides whether earlier writes are swept — is read after
/// the union.
///
/// A source with carriers is duplicated from an in-between commit on its
/// other parents ([`duplicated_from`]), which the same operation abandons, so
/// the write still leaves one new visible commit. Abandoning the source can
/// leave a carrier, or what sat behind one, a visible head nothing holds; the
/// same operation hides each such head that is an earlier write of the name
/// or superseded ([`hide_exposed`]).
pub fn write_release(
    writing: Writing<'_>,
    write: &ReleaseWrite<'_>,
) -> Result<ReleaseWritten, JjError> {
    validate_parents(write.source, write.parents)?;
    let repo = writing.open()?;
    let mut tx = repo.repo.start_transaction();
    let built = built_release(&repo, &mut tx, write)?;
    finished_release(writing, &repo, tx, write, built)
}

/// What [`built_release`] wrote in a transaction.
struct BuiltRelease {
    written: jj_lib::commit::Commit,
    /// The write's source, when it duplicates one.
    source: Option<jj_lib::commit::Commit>,
    unions: Vec<UnionedFile>,
}

/// The release commit `write` describes, written into `tx` and not yet
/// named: a duplicate of its source onto its parents, or a fresh merge of
/// them, with the release-log union. An edit writes its duplicate by spec
/// R11's rule instead ([`edit`]).
fn built_release(
    repo: &Repo,
    tx: &mut Transaction,
    write: &ReleaseWrite<'_>,
) -> Result<BuiltRelease, JjError> {
    let (parent_commits, parent_ids) = resolved_parents(repo, write.parents)?;
    let Some(source) = write.source else {
        let (written, unions) = merged_release(
            tx,
            (&parent_commits, parent_ids),
            write.message.unwrap_or_default(),
        )?;
        return Ok(BuiltRelease {
            written,
            source: None,
            unions,
        });
    };
    let source = repo.commit(source.as_str())?;
    let measured = write.measured.parents(repo, &source)?;
    let (written, unions, _) =
        duplicated_from(tx, (&source, write.message), measured, (&parent_ids, None))?;
    Ok(BuiltRelease {
        written,
        source: Some(source),
        unions,
    })
}

/// Name `built`, the commit [`built_release`] or an edit ([`edit`]) wrote
/// into `tx`, as `write` says, and commit `tx` as one operation: the
/// bookmark moved, a replaced source abandoned unless something rests on
/// it, the earlier writes that nothing holds swept, and the heads this
/// exposes hidden ([`hide_exposed`]).
#[allow(
    clippy::too_many_arguments,
    reason = "the writer, loaded view, transaction, request and built commit are independently owned mutation inputs"
)]
fn finished_release(
    mut writing: Writing<'_>,
    repo: &Repo,
    tx: Transaction,
    write: &ReleaseWrite<'_>,
    built: BuiltRelease,
) -> Result<ReleaseWritten, JjError> {
    let source = built.source.as_ref().map(|commit| commit_id(commit.id()));
    let (tx, written) = finish_release_changes(repo, tx, write, built, true)?;
    if let Writing::Staged(stage) = &mut writing {
        stage.releases.push(ReleaseRetention {
            at: repo.repo.op_id().clone(),
            source,
            parents: write.parents.to_vec(),
            bookmark: write.bookmark.map(str::to_owned),
            remote: write.publish_remote.map(str::to_owned),
            earlier: write.earlier.to_vec(),
            sweep_earlier: true,
            expected: written.clone(),
        });
    }
    writing.end(repo, tx, write.operation)?;
    Ok(written)
}

/// Apply the release's bookmark and retention rules without publishing anything.
/// The stage reuses this exact code to check those decisions at the new head.
#[allow(
    clippy::too_many_arguments,
    reason = "the loaded view, transaction, request, built commit and retention sweep policy are distinct mutation inputs"
)]
fn finish_release_changes(
    repo: &Repo,
    mut tx: Transaction,
    write: &ReleaseWrite<'_>,
    built: BuiltRelease,
    sweep_earlier: bool,
) -> Result<(Transaction, ReleaseWritten), JjError> {
    let BuiltRelease {
        written,
        source,
        unions,
    } = built;
    let same_tree_as_source = source
        .as_ref()
        .is_some_and(|source| source.tree_ids() == written.tree_ids());
    let mut replaced = None;
    let mut abandoned_earlier = Vec::new();
    let moved = MovedName {
        name: write.bookmark.unwrap_or_default(),
        publish_remote: write.bookmark.and(write.publish_remote),
    };
    if let Some(name) = write.bookmark {
        let ref_name = JjRefName::new(name);
        let source = source.filter(|source| {
            repo.repo
                .view()
                .get_local_bookmark(ref_name)
                .adds()
                .flatten()
                .any(|id| id == source.id())
        });
        tx.repo_mut()
            .set_local_bookmark_target(ref_name, RefTarget::normal(written.id().clone()));
        if let Some(source) = source {
            let kept = what_keeps(repo, tx.repo(), &source, &moved)?;
            if kept.is_none() {
                tx.repo_mut().record_abandoned_commit(&source);
            }
            replaced = Some(ReplacedRelease {
                commit: commit_id(source.id()),
                kept,
            });
        }
        // A stray is no published position this push replaces, so it gets no
        // publish-ref exemption. While the written release carries conflicts,
        // earlier writes are the record of their last resolution (on a fixed
        // branch, the superseded cuts), so none is swept: reap's rule.
        let stray_rules = MovedName {
            name,
            publish_remote: None,
        };
        let written_id = commit_id(written.id());
        let strays = if written.has_conflict() || !sweep_earlier {
            Vec::new()
        } else {
            unheld_heads(repo, tx.repo(), write.earlier, &stray_rules)?
        };
        for stray in strays {
            let stray_id = commit_id(stray.id());
            if stray_id != written_id
                && write.source != Some(&stray_id)
                && !write.parents.contains(&stray_id)
            {
                tx.repo_mut().record_abandoned_commit(&stray);
                abandoned_earlier.push(stray_id);
            }
        }
    }
    let hidden = hide_exposed(
        &mut tx,
        &Exposure {
            earlier: write.earlier,
            moved,
            conflicted: written.has_conflict(),
        },
    )?;
    let written_id = commit_id(written.id());
    Ok((
        tx,
        ReleaseWritten {
            commit: written_id,
            change: ChangeId::new(written.change_id().to_string()),
            replaced,
            abandoned_earlier,
            hidden,
            unions,
            same_tree_as_source,
        },
    ))
}

/// The bookmark a release write moved, and where it publishes.
struct MovedName<'a> {
    name: &'a str,
    publish_remote: Option<&'a str>,
}

/// What a transaction that records an abandon may hide of the heads it
/// exposes ([`hide_exposed`]).
struct Exposure<'a> {
    /// Every earlier write of the names the transaction writes or retires
    /// ([`crate::release_model::EarlierWrites`]).
    earlier: &'a [CommitId],
    /// The name the transaction moved: its tracked ref on its publish remote
    /// is the position the next push replaces, so it holds nothing.
    moved: MovedName<'a>,
    /// Whether the release the call site names carries conflicts. While it
    /// does, its earlier writes are the record of their last resolution, so
    /// nothing is hidden: reap's rule.
    conflicted: bool,
}

/// Abandon, in `tx` and until none is left, each visible head the
/// transaction exposed — one that was no visible head when it began — that
/// nothing holds in the transaction's own view ([`holds_in_view`]) and that
/// is an earlier write of the name or superseded ([`successor_of`]). Returns
/// what it abandoned, in order.
///
/// Abandoning a release makes each parent no other visible commit reaches a
/// head: a carrier the write left out, or, once that carrier is hidden in
/// turn, what sat behind it — an older carrier, or a member commit only the
/// carriers still held. Left visible, each is a head no name reaches, which
/// audit reports, and on a fixed branch it appears at the next push. A commit
/// is hidden here only when it is knives' own earlier write or a newer
/// version of it stays visible; anything else the write exposed (a member
/// with no bookmark, an older version of a member nothing rewrote) stays for
/// a person to decide about.
fn hide_exposed(tx: &mut Transaction, exposure: &Exposure<'_>) -> Result<Vec<HiddenHead>, JjError> {
    block_on(tx.repo_mut().rebase_descendants())
        .map_err(|error| native_store_error(&error, tx.repo().store()))?;
    if exposure.conflicted {
        return Ok(Vec::new());
    }
    let begun: HashSet<JjCommitId> = tx.base_repo().view().heads().iter().cloned().collect();
    let mut hidden: Vec<HiddenHead> = Vec::new();
    loop {
        let mut exposed: Vec<JjCommitId> = tx
            .repo()
            .view()
            .heads()
            .iter()
            .filter(|head| !begun.contains(*head))
            .cloned()
            .collect();
        // The view's heads are a set: sorted, identical runs hide and report
        // in the same order.
        exposed.sort();
        let mut abandoned = Vec::new();
        for id in exposed {
            let hex = commit_id(&id);
            // A commit already abandoned here is never visible again; the
            // guard only makes the loop's end independent of jj-lib's heads.
            if hidden.iter().any(|done| done.commit == hex) {
                continue;
            }
            let commit = tx
                .repo()
                .store()
                .get_commit(&id)
                .map_err(|error| store_error(&error))?;
            if holds_in_view(tx.repo(), &commit, &exposure.moved) {
                continue;
            }
            let superseded_by = if exposure.earlier.contains(&hex) {
                None
            } else if let Some(successor) = successor_of(tx, &commit)? {
                Some(commit_id(&successor))
            } else {
                continue;
            };
            hidden.push(HiddenHead {
                commit: hex,
                superseded_by,
            });
            abandoned.push(commit);
        }
        if abandoned.is_empty() {
            return Ok(hidden);
        }
        for commit in &abandoned {
            tx.repo_mut().record_abandoned_commit(commit);
        }
        block_on(tx.repo_mut().rebase_descendants())
            .map_err(|error| native_store_error(&error, tx.repo().store()))?;
    }
}

/// Whether anything holds `commit` in `view_repo`'s own view: a ref that
/// names it ([`names_of`]), a workspace with it checked out, or jj's default
/// pins ([`assert_mutable`]), which keep knives' own abandons off what a
/// remote still names, as [`what_keeps`] does. A head has no descendant, so
/// nothing rests on it.
fn holds_in_view(
    view_repo: &dyn jj_lib::repo::Repo,
    commit: &jj_lib::commit::Commit,
    moved: &MovedName<'_>,
) -> bool {
    let view = view_repo.view();
    !names_of(view, commit.id(), moved).is_empty()
        || view.wc_commit_ids().values().any(|id| id == commit.id())
        || assert_mutable(view_repo, std::slice::from_ref(commit)).is_err()
}

/// The visible commit of `commit`'s change, other than `commit`, that
/// rewrote it, or `None`: the commit is superseded when a newer version of it
/// is still visible.
///
/// Sharing a change id is not enough: a member reworded after its release
/// was pushed comes back under the next fast-forward rebase as an older
/// version beside the newer one, and the newer one is the one that rewrote
/// nothing. So each other visible commit of the change is walked back
/// through the operation log ([`is_predecessor`]). The walk reads the
/// repository the transaction began from, so a rewrite made in this same
/// transaction is not seen and its commit is kept.
fn successor_of(
    tx: &Transaction,
    commit: &jj_lib::commit::Commit,
) -> Result<Option<JjCommitId>, JjError> {
    let walk_error = |detail: String| JjError::Revision {
        revision: commit.id().to_string(),
        detail,
    };
    let resolved = block_on(tx.repo().resolve_change_id(commit.change_id()))
        .map_err(|error| walk_error(error.to_string()))?;
    let siblings: Vec<JjCommitId> = resolved
        .into_iter()
        .flat_map(|targets| {
            targets
                .visible_with_offsets()
                .map(|(_, id)| id.clone())
                .collect::<Vec<_>>()
        })
        .filter(|id| id != commit.id())
        .collect();
    for sibling in siblings {
        if is_predecessor(tx.base_repo(), commit.id(), &sibling).map_err(walk_error)? {
            return Ok(Some(sibling));
        }
    }
    Ok(None)
}

/// Whether `commit` is among `successor`'s predecessors, transitively, as
/// `repo`'s operation log records them: `successor` is walked back
/// ([`jj_lib::evolution::walk_predecessors`]), stopping at the first entry
/// that lists `commit` as a predecessor. `Err` is the walk's error, said.
fn is_predecessor(
    repo: &Arc<ReadonlyRepo>,
    commit: &JjCommitId,
    successor: &JjCommitId,
) -> Result<bool, String> {
    let mut walk = std::pin::pin!(jj_lib::evolution::walk_predecessors(
        repo,
        std::slice::from_ref(successor),
    ));
    while let Some(entry) = block_on(std::future::poll_fn(|context| {
        walk.as_mut().poll_next(context)
    })) {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.predecessor_ids().contains(commit) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Which of `candidates` are visible heads nothing rests on ([`what_keeps`]),
/// judged in `view_repo`. A candidate this repository cannot resolve (a write
/// another machine made, or one already gone) is skipped, and so is one that
/// is hidden or has descendants.
fn unheld_heads(
    repo: &Repo,
    view_repo: &dyn jj_lib::repo::Repo,
    candidates: &[CommitId],
    moved: &MovedName<'_>,
) -> Result<Vec<jj_lib::commit::Commit>, JjError> {
    let heads = repo.repo.view().heads();
    let mut unheld: Vec<jj_lib::commit::Commit> = Vec::new();
    for candidate in candidates {
        let Ok(commit) = repo.commit(candidate.as_str()) else {
            continue;
        };
        if !heads.contains(commit.id()) || unheld.iter().any(|seen| seen.id() == commit.id()) {
            continue;
        }
        if what_keeps(repo, view_repo, &commit, moved)?.is_none() {
            unheld.push(commit);
        }
    }
    Ok(unheld)
}

/// What [`abandon_unheld_writes`] abandoned.
#[derive(Debug, Default)]
pub struct UnheldWrites {
    /// The candidates that were visible heads nothing rests on.
    pub abandoned: Vec<CommitId>,
    /// The heads abandoning them exposed, hidden in the same operation
    /// ([`hide_exposed`]).
    pub hidden: Vec<HiddenHead>,
}

/// Abandon the unheld heads among `candidates`, as ONE described operation.
///
/// The candidates are commits the ledger says knives wrote under a release
/// name; one is abandoned when it is a visible head nothing rests on
/// ([`unheld_heads`]). What that exposes is hidden too when it is another of
/// them or superseded ([`hide_exposed`]), unless `release`, the release
/// whose conflicts count here, carries conflicts.
pub fn abandon_unheld_writes(
    repo: &Path,
    candidates: &[CommitId],
    release: Option<&CommitId>,
    operation: &str,
) -> Result<UnheldWrites, JjError> {
    let repo = Repo::open_to_write(repo)?;
    let moved = MovedName {
        name: "",
        publish_remote: None,
    };
    let mut tx = repo.repo.start_transaction();
    let unheld = unheld_heads(&repo, tx.repo(), candidates, &moved)?;
    if unheld.is_empty() {
        return Ok(UnheldWrites::default());
    }
    for commit in &unheld {
        tx.repo_mut().record_abandoned_commit(commit);
    }
    let conflicted = match release {
        Some(release) => repo.commit(release.as_str())?.has_conflict(),
        None => false,
    };
    let hidden = hide_exposed(
        &mut tx,
        &Exposure {
            earlier: candidates,
            moved,
            conflicted,
        },
    )?;
    commit_mutation(&repo, tx, operation)?;
    Ok(UnheldWrites {
        abandoned: unheld.iter().map(|commit| commit_id(commit.id())).collect(),
        hidden,
    })
}

/// Why a replaced release commit must stay, judged in `view_repo` — the
/// write's transaction, the name already moved — or `None` when nothing else
/// rests on it.
///
/// It stays for a bookmark or tag on it, local or on any remote
/// ([`names_of`]); for anything that rests on it ([`Repo::what_rests_on`]: a
/// workspace with it checked out, or any visible descendant, including a
/// working copy that sits on it); or for anything jj's default rule pins
/// ([`assert_mutable`]). A commit someone else can still reach by name is
/// theirs to keep.
fn what_keeps(
    repo: &Repo,
    view_repo: &dyn jj_lib::repo::Repo,
    commit: &jj_lib::commit::Commit,
    moved: &MovedName<'_>,
) -> Result<Option<String>, JjError> {
    let mut reasons = names_of(view_repo.view(), commit.id(), moved);
    reasons.extend(repo.rests_on(commit.id())?);
    if let Err(error) = assert_mutable(view_repo, std::slice::from_ref(commit)) {
        reasons.push(error.to_string());
    }
    Ok((!reasons.is_empty()).then(|| reasons.join("; ")))
}

/// The refs in `view` that name `id`, as reasons to keep it: each local
/// bookmark on it, then one sentence for every remote bookmark and tag, local
/// or remote, that names it. Two refs do not count: the colocated git view
/// (`@git`), which shows a moved name at its old commit until the operation
/// exports refs, and the moved name's tracked ref on its publish remote, the
/// published position the next push replaces.
fn names_of(view: &jj_lib::view::View, id: &JjCommitId, moved: &MovedName<'_>) -> Vec<String> {
    let mut reasons = Vec::new();
    let mut named = Vec::new();
    for (name, targets) in view.bookmarks() {
        if targets
            .local_target
            .adds()
            .flatten()
            .any(|target| target == id)
        {
            reasons.push(format!("bookmark {} points at it", name.as_str()));
        }
        for (remote, remote_ref) in &targets.remote_refs {
            let published_position = name.as_str() == moved.name
                && moved.publish_remote == Some(remote.as_str())
                && remote_ref.is_tracked();
            if *remote != jj_lib::git::REMOTE_NAME_FOR_LOCAL_GIT_REPO
                && !published_position
                && remote_ref
                    .target
                    .adds()
                    .flatten()
                    .any(|target| target == id)
            {
                named.push(format!("{}@{}", name.as_str(), remote.as_str()));
            }
        }
    }
    for (name, targets) in view.tags() {
        let remotes = targets
            .remote_refs
            .iter()
            .filter(|(remote, _)| *remote != jj_lib::git::REMOTE_NAME_FOR_LOCAL_GIT_REPO);
        if targets
            .local_target
            .adds()
            .flatten()
            .any(|target| target == id)
            || remotes.clone().any(|(_, remote_ref)| {
                remote_ref
                    .target
                    .adds()
                    .flatten()
                    .any(|target| target == id)
            })
        {
            named.push(format!("tag {}", name.as_str()));
        }
    }
    if !named.is_empty() {
        reasons.push(format!("{} names it", named.join(", ")));
    }
    reasons
}

/// Refuse an empty or repeated parent set before anything is written.
///
/// The porcelain silently DEDUPED a repeated parent, which is how "a branch's
/// work was dropped" once looked; a jj-lib write would happily record the
/// duplicate instead. Both are wrong: the composition is the parent set, so a
/// repeat is always a caller bug.
fn validate_parents(source: Option<&CommitId>, parents: &[CommitId]) -> Result<(), JjError> {
    if parents.is_empty() {
        return Err(JjError::Revision {
            revision: source.map_or_else(
                || "a fresh merge".to_owned(),
                |source| source.as_str().to_owned(),
            ),
            detail: "a release write needs at least one destination parent".to_owned(),
        });
    }
    let mut seen = BTreeSet::new();
    for parent in parents {
        if !seen.insert(parent.as_str()) {
            return Err(JjError::Revision {
                revision: parent.as_str().to_owned(),
                detail: "a release cannot carry the same parent twice".to_owned(),
            });
        }
    }
    Ok(())
}

/// Every parent as a resolved commit, alongside its backend id.
fn resolved_parents(
    repo: &Repo,
    parents: &[CommitId],
) -> Result<(Vec<jj_lib::commit::Commit>, Vec<JjCommitId>), JjError> {
    let commits: Vec<jj_lib::commit::Commit> = parents
        .iter()
        .map(|parent| repo.commit(parent.as_str()))
        .collect::<Result<_, _>>()?;
    let ids = commits.iter().map(|commit| commit.id().clone()).collect();
    Ok((commits, ids))
}

/// A fresh flat merge of the parents, described, with every release log whose
/// conflict is a union written resolved, and those logs.
///
/// A fresh merge replaces no earlier release, so a union writes the sides in
/// the parent order ([`union_release_logs`]).
fn merged_release(
    tx: &mut Transaction,
    (parent_commits, parent_ids): (&[jj_lib::commit::Commit], Vec<JjCommitId>),
    message: &str,
) -> Result<(jj_lib::commit::Commit, Vec<UnionedFile>), JjError> {
    let tree = block_on(merge_commit_trees(tx.repo(), parent_commits))
        .map_err(|error| store_error(&error))?;
    let parent_trees: Vec<MergedTree> = parent_commits
        .iter()
        .map(jj_lib::commit::Commit::tree)
        .collect();
    let (tree, unions) = union_release_logs(tree, &parent_trees, None)?;
    let commit = block_on(
        tx.repo_mut()
            .new_commit(parent_ids, tree)
            .set_description(message)
            .write(),
    )
    .map_err(|error| native_store_error(&error, tx.repo().store()))?;
    Ok((commit, unions))
}

/// `source`'s parents with `carriers`, its parents that are earlier writes of
/// its name, left out: what a duplicate of it measures it against
/// ([`duplicated_from`]).
fn without_carriers(source: &jj_lib::commit::Commit, carriers: &[CommitId]) -> Vec<JjCommitId> {
    source
        .parent_ids()
        .iter()
        .filter(|parent| !carriers.contains(&commit_id(parent)))
        .cloned()
        .collect()
}

/// What [`duplicated_release`] wrote: the duplicate, the release logs the
/// union wrote in it, and the files spec R11's rule wrote as the plain merge
/// of the new parents.
type Duplicated = (
    jj_lib::commit::Commit,
    Vec<UnionedFile>,
    Vec<PlainMergedFile>,
);

/// [`duplicated_release`] of `source`, its own change measured against the
/// merge of `measured` ([`Measured`]): its parents less its carriers
/// ([`without_carriers`]), or every member of a release that holds members
/// it does not merge as parents: the members that the record of a release
/// of plain commits keeps, or the member parents and the members that the
/// record of a release that merges a member onto its carrier keeps through
/// it.
///
/// A duplicate replays the source's own change, its tree against the merge
/// of its parents, onto the new parents. With a carrier among those parents
/// the merge already holds every resolution the carrier holds, so the
/// source's own change is empty there and a duplicate onto the members alone
/// loses them; a release of plain commits has its plain commits as parents,
/// and a duplicate onto its members would lose every plain commit's change
/// but the last; and a release that keeps members through its carrier holds
/// what it resolved over them only over that carrier. So a source whose
/// parents are not `measured` is first written again as an in-between
/// commit on `measured` with its own tree, description and author, which
/// makes those resolutions, or that change, its own change; that commit is
/// duplicated; and it is recorded abandoned in the same transaction, so the
/// write still leaves one new visible commit. A new commit, never a rewrite
/// of the source: a rewrite would record the source rewritten and move
/// everything resting on it, a working copy included. `parents` are the new
/// parents, as [`duplicated_release`] takes them.
fn duplicated_from(
    tx: &mut Transaction,
    (source, message): (&jj_lib::commit::Commit, Option<&str>),
    measured: Vec<JjCommitId>,
    parents: (&[JjCommitId], Option<&edit::Ruling>),
) -> Result<Duplicated, JjError> {
    if measured.as_slice() == source.parent_ids() {
        return duplicated_release(tx, (source, message), parents);
    }
    if measured.is_empty() {
        return Err(JjError::Revision {
            revision: source.id().to_string(),
            detail: "every parent of the release is an earlier write of it, so there is no \
                     member to write it on"
                .to_owned(),
        });
    }
    let in_between = block_on(
        tx.repo_mut()
            .new_commit(measured, source.tree())
            .set_description(source.description())
            .set_author(source.author().clone())
            .write(),
    )
    .map_err(|error| native_store_error(&error, tx.repo().store()))?;
    let written = duplicated_release(tx, (&in_between, message), parents)?;
    tx.repo_mut().record_abandoned_commit(&in_between);
    Ok(written)
}

/// The duplicate of `source` onto `parent_ids`, message optionally replaced,
/// with every release log whose conflict is a union written resolved, and
/// those logs.
///
/// Where `ruled` holds what spec R11's rule reads of an edit
/// ([`edit::Ruling`]), the plain merge of the new parents among it, the
/// duplicate is first written by that rule ([`edit::ruled_tree`]), and the
/// files it wrote as that plain merge are returned too; `None` (a cut, a
/// rebase's write) keeps the duplicate as it is. Where the rule, a keep that
/// re-applied a resolution, or the union changed the tree, it goes into
/// the duplicate by rewriting it in the same transaction, so the write
/// leaves one visible commit with the duplicate's change id. The union writes
/// the sides the new parents hold in their order; `source` is the earlier
/// release: its content of a log goes under the blocks the new parents bring
/// in.
fn duplicated_release(
    tx: &mut Transaction,
    (source, message): (&jj_lib::commit::Commit, Option<&str>),
    (parent_ids, ruled): (&[JjCommitId], Option<&edit::Ruling>),
) -> Result<Duplicated, JjError> {
    let mut descriptions = HashMap::new();
    if let Some(message) = message {
        descriptions.insert(source.id().clone(), message.to_owned());
    }
    let stats = block_on(duplicate_commits(
        tx.repo_mut(),
        std::slice::from_ref(source.id()),
        &descriptions,
        parent_ids,
        &[],
    ))
    .map_err(|error| native_store_error(&error, tx.repo().store()))?;
    let duplicate = stats
        .duplicated_commits
        .into_values()
        .next()
        .ok_or_else(|| JjError::Revision {
            revision: source.id().to_string(),
            detail: "the duplicate produced no commit".to_owned(),
        })?;
    let (tree, plain) = match ruled {
        Some(ruling) => edit::ruled_tree(tx.repo(), (source, &duplicate), ruling)?,
        None => (duplicate.tree(), Vec::new()),
    };
    let parent_trees = trees_of(tx.repo().store(), parent_ids)?;
    let (tree, unions) = union_release_logs(tree, &parent_trees, Some(&source.tree()))?;
    if plain.is_empty() && unions.is_empty() && tree.tree_ids() == duplicate.tree_ids() {
        return Ok((duplicate, unions, Vec::new()));
    }
    let mut plain_merged = Vec::with_capacity(plain.len());
    for (path, hand_change_left_out) in plain {
        let written = block_on(tree.path_value(&path)).map_err(|error| store_error(&error))?;
        plain_merged.push(PlainMergedFile {
            path: path.as_internal_file_string().to_owned(),
            conflicted: !written.is_resolved(),
            hand_change_left_out,
        });
    }
    let rewritten = block_on(async {
        tx.repo_mut()
            .rewrite_commit(&duplicate)
            .await
            .set_tree(tree)
            .write()
            .await
    })
    .map_err(|error| native_store_error(&error, tx.repo().store()))?;
    Ok((rewritten, unions, plain_merged))
}

/// `tree` with every release log whose conflict is a union
/// ([`changelog_union::union_of`]) written resolved, and those logs.
///
/// A log is unioned only when every term of its conflict is a regular file
/// with one executable bit. A side that deleted the file, a symlink, a
/// directory, a mode change, or two sides adding the file with no base is a
/// disagreement about more than the text, and stays a person's.
/// `parents` are the trees of the release's parents, in its order: the sides
/// they hold are written in that order ([`sides_in_parent_order`]).
/// `earlier_release` is the tree of the release this write replaces, where
/// there is one; its content of a log goes under the blocks the write brings
/// in, as a person writing the resolution by hand puts it.
fn union_release_logs(
    tree: MergedTree,
    parents: &[MergedTree],
    earlier_release: Option<&MergedTree>,
) -> Result<(MergedTree, Vec<UnionedFile>), JjError> {
    if !tree.has_conflict() {
        return Ok((tree, Vec::new()));
    }
    let store = tree.store().clone();
    let mut resolutions = Vec::new();
    let mut unions = Vec::new();
    let mut conflicts = tree.conflicts();
    while let Some((path, value)) = next_stream_item(conflicts.as_mut()) {
        let value = value.map_err(|error| store_error(&error))?;
        if !changelog_union::eligible(path.as_internal_file_string()) {
            continue;
        }
        // The terms the union reads are the conflict's own: a side and the
        // base it is measured from cancel when they are equal.
        let value = sides_in_parent_order(value.simplify(), &path, parents)?;
        let Some(files) = regular_files(&value) else {
            continue;
        };
        let contents = block_on(extract_as_single_hunk(&files.ids, &store, &path))
            .map_err(|error| store_error(&error))?;
        let earlier = match earlier_release {
            Some(earlier) => {
                let value =
                    block_on(earlier.path_value(&path)).map_err(|error| store_error(&error))?;
                regular_file_content(&store, &path, &value)?
            }
            None => None,
        };
        let Some(union) =
            changelog_union::union_of(&contents, earlier.as_deref(), store.merge_options())
        else {
            continue;
        };
        let id = block_on(store.write_file(&path, &mut union.content.as_slice()))
            .map_err(|error| store_error(&error))?;
        unions.push(UnionedFile {
            path: path.as_internal_file_string().to_owned(),
            first_lines: union
                .first_lines
                .iter()
                .map(|line| String::from_utf8_lossy(line).into_owned())
                .collect(),
            left_twice: union
                .left_twice
                .iter()
                .map(|heading| String::from_utf8_lossy(heading).into_owned())
                .collect(),
        });
        let resolved = TreeValue::File {
            id,
            executable: files.executable,
            copy_id: files.copy_id,
        };
        resolutions.push((path, resolved));
    }
    if resolutions.is_empty() {
        return Ok((tree, unions));
    }
    let mut builder = MergedTreeBuilder::new(tree);
    for (path, value) in resolutions {
        builder.set_or_remove(path, Some(value));
    }
    let tree = block_on(builder.write_tree_resolved()).map_err(|error| store_error(&error))?;
    Ok((tree, unions))
}

/// `value`, a conflict at `path`, with the sides that `parents` hold put in
/// the order of those parents, in the places the conflict gave them; a side
/// no parent holds stays where it was.
///
/// A union writes a conflict's sides in the conflict's order
/// ([`changelog_union::union_of`]), and jj builds that order as it merges:
/// the sjawhar/jj fork from 0.46.0, the jj-lib here and the jj binary alike,
/// merges three or more commits in the order of their commit ids
/// (sjawhar/jj#4), which differ from one run to the next. Read in that order,
/// the same members would give a different union each time. A parent holds a
/// side where its file at `path` has the side's file id; the first such parent
/// places it.
pub(super) fn sides_in_parent_order(
    value: MergedTreeValue,
    path: &RepoPath,
    parents: &[MergedTree],
) -> Result<MergedTreeValue, JjError> {
    if value.is_resolved() {
        return Ok(value);
    }
    let mut held = Vec::with_capacity(parents.len());
    for parent in parents {
        let at_path = block_on(parent.path_value(path)).map_err(|error| store_error(&error))?;
        held.push(
            at_path
                .as_resolved()
                .and_then(|term| file_id(term.as_ref()))
                .cloned(),
        );
    }
    let sides: Vec<(Option<usize>, &Option<TreeValue>)> = value
        .adds()
        .map(|side| {
            let parent = file_id(side.as_ref())
                .and_then(|id| held.iter().position(|file| file.as_ref() == Some(id)));
            (parent, side)
        })
        .collect();
    let mut by_parent: Vec<(usize, &Option<TreeValue>)> = sides
        .iter()
        .filter_map(|&(parent, side)| parent.map(|parent| (parent, side)))
        .collect();
    by_parent.sort_by_key(|&(parent, _)| parent);
    let mut by_parent = by_parent.into_iter().map(|(_, side)| side);
    let adds: Vec<Option<TreeValue>> = sides
        .iter()
        .map(|&(parent, side)| match parent {
            Some(_) => by_parent.next().unwrap_or(side),
            None => side,
        })
        .cloned()
        .collect();
    Ok(Merge::from_removes_adds(value.removes().cloned(), adds))
}

/// The file id of `term`, where it is a regular file.
const fn file_id(term: Option<&TreeValue>) -> Option<&FileId> {
    match term {
        Some(TreeValue::File { id, .. }) => Some(id),
        _ => None,
    }
}

/// The trees of the commits `ids` names, in that order.
fn trees_of(
    store: &Arc<jj_lib::store::Store>,
    ids: &[JjCommitId],
) -> Result<Vec<MergedTree>, JjError> {
    ids.iter()
        .map(|id| {
            store
                .get_commit(id)
                .map(|commit| commit.tree())
                .map_err(|error| store_error(&error))
        })
        .collect()
}

/// [`Repo::repeated_headings`] in the repository at `repo` as it stands now.
pub fn repeated_headings(repo: &Path, revision: &str) -> Result<Vec<RepeatedHeadings>, JjError> {
    Repo::open(repo)?.repeated_headings(revision)
}

/// A conflict whose every term is a regular file of one mode: the terms'
/// file ids, the executable bit they share, and a side's copy id for the
/// resolution to keep.
struct RegularFiles {
    ids: Merge<Option<FileId>>,
    executable: bool,
    copy_id: CopyId,
}

/// The conflict `value` as [`RegularFiles`], or `None` when any term is not a
/// regular file or the terms disagree about the executable bit.
fn regular_files(value: &MergedTreeValue) -> Option<RegularFiles> {
    let Some(TreeValue::File {
        executable,
        copy_id,
        ..
    }) = value.first()
    else {
        return None;
    };
    let ids = value
        .try_map(|term| match term {
            Some(TreeValue::File {
                id,
                executable: term_executable,
                ..
            }) if term_executable == executable => Ok(Some(id.clone())),
            _ => Err(()),
        })
        .ok()?;
    Some(RegularFiles {
        ids,
        executable: *executable,
        copy_id: copy_id.clone(),
    })
}

/// The release a hand resolution is measured against.
#[derive(Debug, Clone, Copy)]
pub enum ResolutionBaseline<'a> {
    /// The recorded write the resolution equals: the commit knives itself
    /// wrote, conflicts and unions as it left them.
    Written(&'a CommitId),
    /// A recorded write this repository holds, rebuilt on the resolution's
    /// `members` as a knives write onto them builds it: `write`'s own change,
    /// its tree against the merge of `composed`, what it composes (its
    /// parents less its carriers), rebased onto them with the release-log
    /// union, the tree [`Repo::holds_rebased_write`] reads. A member
    /// rewritten in place, which makes jj rebase the release, is then no
    /// change of the resolution's.
    Rebuilt {
        write: &'a CommitId,
        composed: &'a [CommitId],
        members: &'a [CommitId],
    },
    /// A fresh flat merge of these parents with the release-log union, as a
    /// release write makes one ([`merged_release`]). A write made on another
    /// machine before its resolution was pushed is not in this repository,
    /// and this is the only stand-in for it here.
    Automerge(&'a [CommitId]),
}

/// What a hand resolution changed against its baseline, each path once, in
/// the order the trees list them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ResolutionChanges {
    /// Repository-internal paths the baseline left conflicted and the
    /// resolution holds otherwise: what a person resolved.
    pub resolved: Vec<String>,
    /// Repository-internal paths the baseline held without a conflict and the
    /// resolution changed: a repair or a renumber, never a resolution.
    pub beyond: Vec<String>,
    /// What the baseline held at each of those paths: the one file of a path
    /// it held resolved, each side's file of a path it left conflicted, and
    /// nothing where it held no regular file.
    pub baseline: BTreeMap<String, Vec<Vec<u8>>>,
}

/// The tree `baseline` stands for: the written commit's, the write rebuilt
/// on the members ([`Repo::rebuilt_write`]), or a fresh automerge of the
/// parents with the release-log union ([`merged_release`]).
///
/// A rebuilt write and the automerge are built in scratch transactions that
/// are dropped unwritten, so reading a baseline writes nothing an operation
/// names. Every reading that builds one runs on a reading whose commit store
/// keeps what it writes in memory ([`Repo::scratched`]), so nothing of it
/// reaches the repository, and the trees it wrote stay readable from that
/// reading's store. Their union is the one every release write makes.
fn baseline_tree(repo: &Repo, baseline: ResolutionBaseline<'_>) -> Result<MergedTree, JjError> {
    Ok(match baseline {
        ResolutionBaseline::Written(commit) => repo.commit(commit.as_str())?.tree(),
        ResolutionBaseline::Rebuilt {
            write,
            composed,
            members,
        } => repo.rebuilt_write((write, composed), members)?,
        ResolutionBaseline::Automerge(parents) => {
            validate_parents(None, parents)?;
            let (parent_commits, parent_ids) = resolved_parents(repo, parents)?;
            let mut scratch = repo.repo.start_transaction();
            let (merged, _) = merged_release(&mut scratch, (&parent_commits, parent_ids), "")?;
            merged.tree()
        }
    })
}

/// Every path whose content differs between `baseline` ([`baseline_tree`])
/// and `resolution`, sorted by whether the baseline held a conflict there,
/// with the content the baseline held at each.
///
/// Measuring a resolution writes nothing an operation names, and nothing
/// into the repository: it runs on the reading that keeps what the baseline
/// writes in memory ([`Repo::scratched`]). The baseline's union is the one
/// every release write makes, so a release log the union resolves is no
/// conflict of the baseline, and a log a person changed past it is a change
/// beyond the conflicts.
pub fn resolution_changes(
    repo: &Repo,
    baseline: ResolutionBaseline<'_>,
    resolution: &CommitId,
) -> Result<ResolutionChanges, JjError> {
    let repo = repo.scratched()?;
    let resolution = repo.commit(resolution.as_str())?.tree();
    let baseline = baseline_tree(repo, baseline)?;
    let store = repo.repo.store();
    let mut changes = ResolutionChanges::default();
    for entry in collect_stream(baseline.diff(&resolution, &EverythingMatcher)) {
        let values = entry.values.map_err(|error| store_error(&error))?;
        let path = entry.path.as_internal_file_string().to_owned();
        let sides = if values.before.is_resolved() {
            changes.beyond.push(path.clone());
            regular_file_content(store, &entry.path, &values.before)?
                .into_iter()
                .collect()
        } else {
            changes.resolved.push(path.clone());
            let mut sides = Vec::new();
            for term in values.before.adds() {
                if let Some(TreeValue::File { id, .. }) = term {
                    sides.extend(
                        file_content(store, &entry.path, id)
                            .map_err(|error| store_error(&error))?,
                    );
                }
            }
            sides
        };
        changes.baseline.insert(path, sides);
    }
    Ok(changes)
}

/// What one cut is made of, owned so a candidate can be rebuilt verbatim.
#[derive(Debug, Clone)]
pub struct CutSpec {
    /// Duplicate this commit onto the parents; `None` builds a fresh flat merge.
    pub source: Option<CommitId>,
    pub parents: Vec<CommitId>,
    /// The parents of `source` that are earlier writes of its name, left out
    /// of what the duplicate measures it against ([`without_carriers`],
    /// [`duplicated_from`]).
    pub carriers: Vec<CommitId>,
    pub message: String,
}

/// A release commit built in a scratch transaction that is never committed.
///
/// The cut audit needs to READ the merge it is judging. Committing the merge
/// first meant a failed audit had to compensate with an abandon, and a crash
/// between the two operations stranded an anonymous merge. A candidate gives
/// the audit a real commit to read — conflicts, member lines, tree drift —
/// inside a transaction that simply evaporates afterwards: a failed audit
/// writes nothing at all. [`Candidate::stage`] rebuilds the spec in a fresh
/// transaction and refuses if the rebuilt tree differs from the audited one,
/// so the verdict provably applies to what ships.
pub struct Candidate {
    repo: Repo,
    tx: Transaction,
    spec: CutSpec,
    commit: jj_lib::commit::Commit,
    unions: Vec<UnionedFile>,
}

impl std::fmt::Debug for Candidate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Candidate")
            .field("spec", &self.spec)
            .field("commit", self.commit.id())
            .finish_non_exhaustive()
    }
}

/// Build `spec`'s release commit in a scratch transaction, for auditing.
///
/// The reading's commit store keeps what it writes in memory: the candidate
/// and the probes of it write nothing into the repository.
pub fn candidate_release(repo: &Path, spec: CutSpec) -> Result<Candidate, JjError> {
    validate_parents(spec.source.as_ref(), &spec.parents)?;
    let repo = Repo::open_scratch(repo)?;
    let mut tx = repo.repo.start_transaction();
    let (commit, unions) = spec_commit(&repo, &mut tx, &spec)?;
    Ok(Candidate {
        repo,
        tx,
        spec,
        commit,
        unions,
    })
}

/// The release commit `spec` describes, written into `tx`, and the release
/// logs it unioned. A source with carriers goes through the in-between commit
/// a release write uses ([`duplicated_from`]), in the audited candidate and in
/// the published rebuild alike, so both hold the same tree. A cut keeps the
/// duplicate as it is: spec R11's rule is an edit's.
fn spec_commit(
    repo: &Repo,
    tx: &mut Transaction,
    spec: &CutSpec,
) -> Result<(jj_lib::commit::Commit, Vec<UnionedFile>), JjError> {
    let (parent_commits, parent_ids) = resolved_parents(repo, &spec.parents)?;
    if let Some(source) = &spec.source {
        let source = repo.commit(source.as_str())?;
        let (commit, unions, _) = duplicated_from(
            tx,
            (&source, Some(&spec.message)),
            without_carriers(&source, &spec.carriers),
            (&parent_ids, None),
        )?;
        Ok((commit, unions))
    } else {
        merged_release(tx, (&parent_commits, parent_ids), &spec.message)
    }
}

impl Candidate {
    /// The scratch candidate's parents, tree and message, without rebuilding it.
    pub fn facts(&self) -> WriteFacts {
        WriteFacts::of(&self.commit)
    }

    /// Rebuild the audited spec in a fresh transaction with the user's
    /// signing settings, point `bookmark` at it, and stage the result as ONE
    /// unpublished operation: creation, audit and naming never exist as
    /// separate states, and nothing is visible until [`Staged::land`].
    /// Refuses when the rebuilt tree differs from the audited tree, so the
    /// audit's verdict provably applies to what ships.
    ///
    /// `earlier` are the earlier writes of the release the cut duplicates and
    /// `publish_remote` where `bookmark` publishes: what the cut leaves a head
    /// nothing holds is hidden in the same operation when it is one of them or
    /// superseded ([`hide_exposed`]), unless the cut carries conflicts. The
    /// stage keeps those decisions, which the landing makes again at the head
    /// it lands on. A recording command roots and pushes the staged commit
    /// outside any transaction and its fork's lock
    /// ([`crate::ledger_retention::Publication::root`],
    /// [`crate::ledger_retention::Publication::push`]).
    /// The bookmark-motion guard runs here only, in the first pass: the
    /// second pass stages no cut, and the landing's compare-and-swap refuses
    /// any change to the bookmark this stage moves, the one thing that could
    /// change the guard's answer ([`Staged::land`]).
    #[allow(
        clippy::too_many_arguments,
        reason = "the audited candidate, stage, bookmark motion, retention context and operation description are independent inputs"
    )]
    pub fn stage(
        self,
        stage: &mut Stage,
        (bookmark, motion): (&str, BookmarkMotion),
        (earlier, publish_remote): (&[CommitId], Option<&str>),
        operation: &str,
    ) -> Result<StagedCut, JjError> {
        let Self {
            repo: _,
            tx,
            spec,
            commit: audited,
            unions: _,
        } = self;
        // The audited scratch — candidate and probe leftovers — evaporates
        // before anything real is written.
        drop(tx);
        let repo = stage.opened_to_write()?;
        let mut tx = repo.repo.start_transaction();
        // The rebuild unions what the candidate unioned: the tree check below
        // holds it to that.
        let (written, _) = spec_commit(&repo, &mut tx, &spec)?;
        if written.tree_ids() != audited.tree_ids() {
            return Err(JjError::Revision {
                revision: commit_id(audited.id()).as_str().to_owned(),
                detail: "the rebuilt cut's tree differs from the audited candidate".to_owned(),
            });
        }
        guard_bookmark_motion(tx.repo(), (bookmark, written.id()), motion)?;
        tx.repo_mut().set_local_bookmark_target(
            JjRefName::new(bookmark),
            RefTarget::normal(written.id().clone()),
        );
        let hidden = hide_exposed(
            &mut tx,
            &Exposure {
                earlier,
                moved: MovedName {
                    name: bookmark,
                    publish_remote,
                },
                conflicted: written.has_conflict(),
            },
        )?;
        stage.releases.push(ReleaseRetention {
            at: repo.repo.op_id().clone(),
            source: None,
            parents: spec.parents,
            bookmark: Some(bookmark.to_owned()),
            remote: publish_remote.map(str::to_owned),
            earlier: earlier.to_vec(),
            sweep_earlier: false,
            expected: ReleaseWritten {
                commit: commit_id(written.id()),
                change: ChangeId::new(written.change_id().to_string()),
                replaced: None,
                abandoned_earlier: Vec::new(),
                hidden: hidden.clone(),
                unions: Vec::new(),
                same_tree_as_source: false,
            },
        });
        stage.commit(&repo, tx, operation)?;
        Ok(StagedCut {
            facts: WriteFacts::of(&written),
            hidden,
        })
    }

    pub fn commit_id(&self) -> CommitId {
        commit_id(self.commit.id())
    }

    /// Whether the candidate is exactly `other`: the same tree on the same
    /// parent commits. A rebuilt member with the same content is a different
    /// parent, so a cut of it is a new composition even though nothing in the
    /// tree changed.
    pub fn matches(&self, other: &str) -> Result<bool, JjError> {
        let other = self.repo.commit(other)?;
        Ok(other.tree_ids() == self.commit.tree_ids()
            && other.parent_ids() == self.commit.parent_ids())
    }

    pub fn parent_count(&self) -> usize {
        self.commit.parent_ids().len()
    }

    /// The parents the candidate was built on, in order: its spec's
    /// ([`CutSpec::parents`]).
    pub fn parents(&self) -> &[CommitId] {
        &self.spec.parents
    }

    /// The release logs the candidate holds as the union of their sides; a
    /// publish rebuilds the same tree, so they are what ships.
    pub fn unions(&self) -> &[UnionedFile] {
        &self.unions
    }

    /// Files the candidate's tree leaves conflicted ([`conflicted_paths`]).
    pub fn conflicted_files(&self) -> Result<Vec<String>, JjError> {
        conflicted_paths(&self.commit.tree())
    }

    /// [`Repo::member_lines`] with the candidate as the release, read from
    /// its tree in its scratch transaction.
    pub fn member_lines(
        &self,
        label: &str,
        (fork_point, tip): (&CommitId, &CommitId),
    ) -> Result<MemberLines, JjError> {
        self.repo.member_lines_in(
            label,
            (fork_point, tip),
            (&self.commit.tree(), &EverythingMatcher),
        )
    }

    /// The paths of the change `resolution` holds against `baseline`, the
    /// change [`resolution_changes`] measures, that the candidate does not
    /// carry, replayed onto it in its own scratch transaction
    /// ([`uncarried_change`]).
    pub fn uncarried_resolution_paths(
        &mut self,
        baseline: ResolutionBaseline<'_>,
        resolution: &CommitId,
    ) -> Result<Vec<String>, JjError> {
        let resolution = self.repo.commit(resolution.as_str())?;
        let base = baseline_tree(&self.repo, baseline)?;
        uncarried_change(&mut self.tx, (base, &resolution), &self.commit)
    }

    /// Whether the candidate holds the same value as `other` at `path`
    /// (repository-internal, `/`-separated): the same file, symlink,
    /// directory or conflict, or nothing at either.
    pub fn same_path_value(&self, other: &CommitId, path: &str) -> Result<bool, JjError> {
        let path = internal_path(path)?;
        let theirs = self.repo.commit(other.as_str())?.tree();
        let held =
            block_on(self.commit.tree().path_value(path)).map_err(|error| store_error(&error))?;
        let wanted = block_on(theirs.path_value(path)).map_err(|error| store_error(&error))?;
        Ok(held == wanted)
    }

    /// [`Repo::cut_reference_hold`] with the candidate as the subject, read
    /// from its tree in its scratch transaction.
    pub fn reference_hold(
        &self,
        (reference, members): (&CommitId, &[(String, CommitId)]),
        (path, adopt): (&str, (&CommitId, ResolutionBaseline<'_>)),
    ) -> Result<ReferenceHold, JjError> {
        let path = internal_path(path)?;
        let held = path_value_at(&self.commit.tree(), path)?;
        self.repo
            .cut_hold(&held, (reference, members), (path, adopt))
    }

    /// Paths whose content differs between `previous` and the candidate.
    pub fn changed_files_since(&self, previous: &str) -> Result<Vec<String>, JjError> {
        let previous = self.repo.commit(previous)?;
        let previous_tree = previous.tree();
        let candidate_tree = self.commit.tree();
        let mut files = Vec::new();
        for entry in collect_stream(previous_tree.diff(&candidate_tree, &EverythingMatcher)) {
            entry.values.map_err(|error| store_error(&error))?;
            files.push(entry.path.as_internal_file_string().to_owned());
        }
        Ok(files)
    }
}

/// The exact signed write an audited cut staged ([`Candidate::stage`]),
/// with the heads it hides in the same operation ([`hide_exposed`]).
#[derive(Debug)]
pub struct StagedCut {
    pub facts: WriteFacts,
    pub hidden: Vec<HiddenHead>,
}

fn next_stream_item<S: futures_core::Stream + ?Sized>(mut stream: Pin<&mut S>) -> Option<S::Item> {
    block_on(std::future::poll_fn(|context| {
        stream.as_mut().poll_next(context)
    }))
}

/// Drain a jj-lib stream with the same noop-waker loop [`block_on`] uses.
fn collect_stream<S: futures_core::Stream>(stream: S) -> Vec<S::Item> {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut stream = std::pin::pin!(stream);
    let mut items = Vec::new();
    loop {
        match stream.as_mut().poll_next(&mut context) {
            Poll::Ready(Some(item)) => items.push(item),
            Poll::Ready(None) => return items,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

/// A ref jj's stock configuration treats as an immutability pin.
struct ImmutablePin {
    commit: JjCommitId,
    label: String,
}

/// The pins `builtin_immutable_heads()` names under jj's defaults:
/// `trunk() | tags() | untracked_remote_bookmarks() | untracked_remote_tags()`.
/// Every remote tag is pinned, tracked or not, and trunk is read wider than
/// jj's alias — a trunk-named bookmark on ANY remote rather than one chosen
/// remote's — which can only refuse more, never less, and no knives verb
/// rewrites trunk ancestry on purpose.
fn immutable_pins(repo: &dyn jj_lib::repo::Repo) -> Vec<ImmutablePin> {
    let mut pins = Vec::new();
    let view = repo.view();
    for (name, targets) in view.tags() {
        for id in targets.local_target.adds().flatten() {
            pins.push(ImmutablePin {
                commit: id.clone(),
                label: format!("tag {}", name.as_str()),
            });
        }
        for (remote, remote_ref) in targets.remote_refs {
            for id in remote_ref.target.adds().flatten() {
                pins.push(ImmutablePin {
                    commit: id.clone(),
                    label: format!("tag {}@{}", name.as_str(), remote.as_str()),
                });
            }
        }
    }
    for (name, targets) in view.bookmarks() {
        let trunkish = matches!(name.as_str(), "main" | "master" | "trunk");
        for (remote, remote_ref) in targets.remote_refs {
            if trunkish || !remote_ref.is_tracked() {
                for id in remote_ref.target.adds().flatten() {
                    pins.push(ImmutablePin {
                        commit: id.clone(),
                        label: format!("{}@{}", name.as_str(), remote.as_str()),
                    });
                }
            }
        }
    }
    pins
}

/// Refuse to rewrite what jj's default configuration would refuse to rewrite.
///
/// The jj CLI enforces `immutable_heads()` on every rewriting command; jj-lib
/// deliberately does not, so this is the library-side equivalent — and it keeps
/// jj's default pin set on purpose, stricter than the rule a managed fork runs
/// under ([`crate::config::RepoEntry::immutable_heads`]): a rebase may move a member
/// out from under a stale remote ref, but knives' own describe, abandon and reap
/// never rewrite anything a remote still names. The reap flow DEPENDS on the
/// refusal: a superseded cut pinned by someone else's untracked remote ref must
/// land in `forgotten_only`, never be abandoned.
fn assert_mutable(
    repo: &dyn jj_lib::repo::Repo,
    targets: &[jj_lib::commit::Commit],
) -> Result<(), JjError> {
    let pins = immutable_pins(repo);
    for target in targets {
        for pin in &pins {
            let pinned =
                block_on(repo.index().is_ancestor(target.id(), &pin.commit)).map_err(|error| {
                    JjError::Revision {
                        revision: target.id().to_string(),
                        detail: error.to_string(),
                    }
                })?;
            if pinned {
                return Err(JjError::Immutable {
                    commit: short_id(&target.id().to_string()).to_owned(),
                    pin: pin.label.clone(),
                });
            }
        }
    }
    Ok(())
}

/// Publish one mutation as ONE described operation.
///
/// Descendants are rebased first (bookmarks and working copies follow
/// their rewritten commits, as under the CLI), the git refs are exported so
/// `git` and `gh` in a colocated checkout see the result immediately rather
/// than at someone's next jj command, and the transaction commits under
/// `description`. Failure before the commit writes nothing at all.
///
/// Deliberately no git IMPORT here: nothing moves git refs between jj commands
/// in a knives-managed checkout, every jj porcelain run (knives sync included)
/// imports anyway, and import options are behavior configuration — behavior
/// stays at jj's defaults (#18).
fn commit_mutation(repo: &Repo, tx: Transaction, description: &str) -> Result<(), JjError> {
    let mut tx = tx;
    block_on(tx.repo_mut().rebase_descendants())
        .map_err(|error| native_store_error(&error, repo.repo.store()))?;
    let stats = jj_lib::git::export_refs(tx.repo_mut()).map_err(|error| JjError::Open {
        path: repo.path.display().to_string(),
        detail: native_ref_error_detail(
            format!("could not export git refs: {error}"),
            &error,
            repo.repo.store(),
        ),
    })?;
    for (symbol, reason) in stats
        .failed_bookmarks
        .iter()
        .chain(stats.failed_tags.iter())
    {
        let detail = native_ref_error_detail(
            format!("could not export {symbol:?} to git: {reason:?}"),
            reason,
            repo.repo.store(),
        );
        eprintln!("knives: {detail}");
    }
    block_on(tx.commit(description)).map_err(|error| JjError::Open {
        path: repo.path.display().to_string(),
        detail: format!("could not commit the operation: {error}"),
    })?;
    Ok(())
}

/// Whether the commits a loaded repository writes are signed.
#[derive(Clone, Copy, Debug)]
enum Signing {
    /// jj's default: nothing is signed. For reads and for scratch
    /// transactions that are never committed, such as the landed probes and a
    /// cut's audit candidate: nothing they write is ever published, and a
    /// signature per throwaway commit would run the signing program once per
    /// replayed commit, and fail every read where no key is reachable. The one
    /// write a load itself publishes, the merge of divergent operations, still
    /// signs ([`Repo::head_operation`]).
    Off,
    /// The user's own `signing` settings. For a transaction that is committed.
    AsUser,
}

/// jj's stock configuration, plus the writer identity (`user.*`) and, with
/// [`Signing::AsUser`], the commit-signing settings (`signing.*`), taken from
/// the configuration a jj CLI process started here would resolve for this
/// workspace ([`resolved_jj_config`]).
///
/// Every behavioral setting of knives' own in-process jj deliberately stays at
/// jj's defaults (#18), with two exceptions, each because the commit could not
/// be published without it: `user.name` and `user.email`, since a commit with
/// an empty author could never be pushed; and the whole `signing` table
/// (`behavior`, `backend`, `key`, `backends.*`), since a commit the user's
/// signing policy requires but knives wrote unsigned is refused by a branch
/// that requires signatures or shows Unverified, and re-signing it by hand
/// changes its id. Each resolved layer keeps its source and precedence, so jj
/// merges these tables key by key as it would. jj-lib signs as it writes:
/// `StoreFactories::load_repo` builds the store's signer from these
/// settings, and every commit builder's write applies `signing.behavior` to the
/// commit it writes. The one setting knives states for the *checkout* — the
/// fork's `immutable_heads()`, written by `start` into the repository's own
/// config for the jj CLI ([`crate::config::RepoEntry::immutable_heads`]) — is
/// not read here: in-process rewrites keep jj's default pins
/// ([`assert_mutable`]).
fn repo_settings(path: &Path, signing: Signing) -> Result<UserSettings, JjError> {
    let open_error = |detail: String| JjError::Open {
        path: path.display().to_string(),
        detail,
    };
    let resolved = resolved_jj_config(path)?;
    let tables: &[&str] = match signing {
        Signing::Off => &["user"],
        Signing::AsUser => &["user", "signing"],
    };
    let mut config = StackedConfig::with_defaults();
    for layer in resolved.layers() {
        let mut kept = ConfigLayer::empty(layer.source);
        for table in tables {
            if let Some(item) = layer.data.get(table) {
                kept.data.insert(table, item.clone());
            }
        }
        if !kept.is_empty() {
            config.add_layer(kept);
        }
    }
    UserSettings::from_config_and_home_dir(config, jj_home_dir())
        .map_err(|error| open_error(error.to_string()))
}

/// The home directory as the jj CLI reads it (`ConfigEnv`): `$HOME`, made
/// canonical where it can be. jj expands a leading `~/` in a path setting, such
/// as `signing.key`, to it.
fn jj_home_dir() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.canonicalize().unwrap_or(home))
}

/// The configuration a jj CLI process started in this environment would
/// resolve for the workspace at `workspace`, defaults and command-line
/// arguments aside. It follows jj-cli 0.45/0.46 `cli/src/config.rs` (identical
/// in both for these parts) and `cli/src/cli_util.rs`:
///
/// - Layers, lowest precedence first (`config_from_environment`): system
///   (`/etc/jj/config.toml`, then `/etc/jj/conf.d/*.toml`, only while
///   `$JJ_CONFIG` is unset; `resolve_system`), user, repo, workspace, then the
///   `JJ_USER`/`JJ_EMAIL` overrides (`env_overrides_layer`).
/// - User files (`resolve_user`): each `$JJ_CONFIG` entry in order, a later one
///   winning, a directory contributing its `*.toml` files in sorted order;
///   otherwise `~/.jjconfig.toml`, then `<config dir>/jj/config.toml`, then
///   `<config dir>/jj/conf.d/*.toml`, where the config dir is an absolute
///   `$XDG_CONFIG_HOME`, else `~/.config` (etcetera's XDG strategy). A path
///   that does not exist is skipped; one that cannot parse is an error.
/// - Repo and workspace files: the per-id file under `<config dir>/jj/repos/`
///   (`workspaces/`) that the store's `config-id` (the workspace's
///   `.jj/workspace-config-id`) names, else the legacy `.jj/repo/config.toml`
///   (`.jj/workspace-config.toml`), read where jj's `SecureConfig` finds them.
///   jj also migrates or copies those files on first contact; knives only
///   reads, and jj's copy holds the same content.
/// - Scopes are resolved by jj-lib's own `jj_lib::config::resolve` with the
///   context `ConfigEnv::resolve_config` fills: the canonical home directory,
///   the repository path (`<workspace root>/.jj/repo`, or the canonical store
///   a secondary workspace's pointer names, as `DefaultWorkspaceLoader` reads
///   it), the canonical workspace root, the repository's commit backend, the
///   hostname, every UTF-8 environment variable, and no command name — so
///   `--when.commands` scopes never apply.
fn resolved_jj_config(workspace: &Path) -> Result<StackedConfig, JjError> {
    let config_error = |detail: String| JjError::Open {
        path: workspace.display().to_string(),
        detail,
    };
    let jj_config = std::env::var("JJ_CONFIG").ok();
    let raw_home = std::env::home_dir();
    let home = jj_home_dir();
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| raw_home.map(|home| home.join(".config")));
    let root_config_dir = config_dir.as_ref().map(|dir| dir.join("jj"));
    let workspace_root = workspace
        .canonicalize()
        .map_err(|error| config_error(error.to_string()))?;
    let jj_dir = workspace_root.join(".jj");
    let repo_path = if jj_dir.join("repo").is_file() {
        Repo::repository_store_path(&workspace_root)?
    } else {
        jj_dir.join("repo")
    };

    let mut files: Vec<(ConfigSource, PathBuf)> = Vec::new();
    if let Some(paths) = &jj_config {
        files.extend(
            std::env::split_paths(paths)
                .filter(|path| !path.as_os_str().is_empty())
                .map(|path| (ConfigSource::User, path)),
        );
    } else {
        files.push((ConfigSource::System, PathBuf::from("/etc/jj/config.toml")));
        files.push((ConfigSource::System, PathBuf::from("/etc/jj/conf.d")));
        if let Some(home) = &home {
            files.push((ConfigSource::User, home.join(".jjconfig.toml")));
        }
        if let Some(root) = &root_config_dir {
            files.push((ConfigSource::User, root.join("config.toml")));
            files.push((ConfigSource::User, root.join("conf.d")));
        }
    }
    if let Some(root) = &root_config_dir {
        let repo = secure_config_file(&repo_path, ("config-id", "config.toml"), root, "repos")?;
        files.push((ConfigSource::Repo, repo));
        let own = secure_config_file(
            &jj_dir,
            ("workspace-config-id", "workspace-config.toml"),
            root,
            "workspaces",
        )?;
        files.push((ConfigSource::Workspace, own));
    }

    let mut raw = StackedConfig::empty();
    for (source, path) in files {
        if !path.exists() {
            continue;
        }
        if path.is_dir() {
            raw.load_dir(source, &path)
        } else {
            raw.load_file(source, path)
        }
        .map_err(|error| config_error(error.to_string()))?;
    }
    let mut overrides = ConfigLayer::empty(ConfigSource::EnvOverrides);
    for (variable, key) in [("JJ_USER", "user.name"), ("JJ_EMAIL", "user.email")] {
        if let Ok(value) = std::env::var(variable) {
            overrides
                .set_value(key, value)
                .map_err(|error| config_error(error.to_string()))?;
        }
    }
    raw.add_layer(overrides);

    let uname = rustix::system::uname();
    let environment: HashMap<String, String> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let commit_backend_name = read_commit_backend_type(&repo_path).ok();
    let context = ConfigResolutionContext {
        home_dir: home.as_deref(),
        repo_path: Some(&repo_path),
        workspace_path: Some(&workspace_root),
        commit_backend_name: commit_backend_name.as_deref(),
        command: None,
        hostname: uname.nodename().to_str().unwrap_or(""),
        environment: &environment,
    };
    jj_lib::config::resolve(&raw, &context).map_err(|error| config_error(error.to_string()))
}

/// The repo or workspace config file jj's `SecureConfig` reads for the
/// directory `dir` (`.jj/repo` or `.jj`): the file under `root/kind/` its id
/// file names, else the legacy file inside `dir`. A malformed id is an error,
/// as it is to jj.
fn secure_config_file(
    dir: &Path,
    (id_name, legacy_name): (&str, &str),
    root: &Path,
    kind: &str,
) -> Result<PathBuf, JjError> {
    let id_path = dir.join(id_name);
    match std::fs::read_to_string(&id_path) {
        Ok(id) => {
            if id.len() != 20 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(JjError::Parse {
                    detail: format!("{}: malformed config id", id_path.display()),
                });
            }
            Ok(root.join(kind).join(id).join("config.toml"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(dir.join(legacy_name)),
        Err(error) => Err(JjError::Open {
            path: id_path.display().to_string(),
            detail: error.to_string(),
        }),
    }
}

const IMMUTABLE_HEADS_KEY: &str = "revset-aliases.\"immutable_heads()\"";

/// The `doc` knives leaves on the alias it writes, so a later `start` can tell
/// its own rule from a human's and refresh it when the registry entry changes.
pub const KNIVES_IMMUTABLE_HEADS_DOC: &str =
    "written by `knives start` for this fork; delete this doc to state your own rule";

/// An `immutable_heads()` the repository's own jj config states.
#[derive(Debug)]
pub struct RepoImmutableHeads {
    pub rule: String,
    /// The alias carries [`KNIVES_IMMUTABLE_HEADS_DOC`]: knives wrote it, and may rewrite it.
    pub written_by_knives: bool,
}

/// The `immutable_heads()` the repository's own jj config states, if any.
///
/// The repo layer alone: jj resolves it above user config, so it is what jj
/// enforces in this checkout. jj is asked rather than its config files
/// re-discovered: it knows which file it reads for this repository (config-id
/// or legacy) and prints the layer as TOML. `config list` mints no config id
/// for a fresh repository; a legacy `.jj/repo/config.toml` is migrated by jj on
/// first contact, a `status` read included. No `--config` is passed: jj omits
/// repo keys a higher layer shadows, and the repo layer is what this answers about.
pub fn repo_immutable_heads(repo: &Path) -> Result<Option<RepoImmutableHeads>, JjError> {
    let Some(stated) = listed_immutable_heads(repo, "--repo")? else {
        return Ok(None);
    };
    let written_by_knives = stated
        .get("doc")
        .and_then(toml::Value::as_str)
        .is_some_and(|doc| doc == KNIVES_IMMUTABLE_HEADS_DOC);
    Ok(Some(RepoImmutableHeads {
        rule: alias_definition(&stated),
        written_by_knives,
    }))
}

/// The `immutable_heads()` jj's user layer states, if any — the rule a
/// repo-level write shadows in this checkout.
pub fn user_immutable_heads(repo: &Path) -> Result<Option<String>, JjError> {
    Ok(listed_immutable_heads(repo, "--user")?
        .as_ref()
        .map(alias_definition))
}

/// The file jj reads this repository's own config from.
pub fn repo_config_path(repo: &Path) -> Result<PathBuf, JjError> {
    let repo = path(repo);
    let file = command(
        "jj",
        [
            "--repository",
            &repo,
            "--ignore-working-copy",
            "config",
            "path",
            "--repo",
        ],
    )?;
    Ok(PathBuf::from(file.trim()))
}

/// `jj config list <layer> revset-aliases."immutable_heads()"`, read as TOML:
/// the alias value when the layer states one — a string, or jj's
/// `{ definition, doc }` table.
fn listed_immutable_heads(repo: &Path, layer: &str) -> Result<Option<toml::Value>, JjError> {
    let repo = path(repo);
    let listed = command(
        "jj",
        [
            "--repository",
            &repo,
            "--ignore-working-copy",
            "config",
            "list",
            layer,
            IMMUTABLE_HEADS_KEY,
        ],
    )?;
    let mut table: toml::Table =
        listed
            .parse()
            .map_err(|error: toml::de::Error| JjError::Parse {
                detail: format!("jj config list {layer}: {error}"),
            })?;
    let Some(toml::Value::Table(mut aliases)) = table.remove("revset-aliases") else {
        return Ok(None);
    };
    Ok(aliases.remove("immutable_heads()"))
}

/// The revset an alias value defines: the string itself, or a table's
/// `definition`; anything else is shown as jj printed it.
fn alias_definition(alias: &toml::Value) -> String {
    alias
        .as_str()
        .or_else(|| alias.get("definition").and_then(toml::Value::as_str))
        .map_or_else(|| alias.to_string(), str::to_owned)
}

/// State `rule` as this fork's `immutable_heads()` in the repository's own jj
/// config, in jj's table form with [`KNIVES_IMMUTABLE_HEADS_DOC`] as its `doc`.
///
/// Porcelain, because where jj keeps repo config — `$XDG_CONFIG_HOME/jj/repos/
/// <config-id>/config.toml`, minting the id on first write — is the CLI's
/// knowledge rather than the library's. Configuration, not the graph, so no
/// operation is recorded and the working copy is left alone.
pub fn set_repo_immutable_heads(repo: &Path, rule: &str) -> Result<(), JjError> {
    let repo = path(repo);
    let alias = format!(
        "{{ definition = {}, doc = {} }}",
        toml_string(rule),
        toml_string(KNIVES_IMMUTABLE_HEADS_DOC)
    );
    command(
        "jj",
        [
            "--repository",
            &repo,
            "--ignore-working-copy",
            "config",
            "set",
            "--repo",
            IMMUTABLE_HEADS_KEY,
            &alias,
        ],
    )?;
    Ok(())
}

/// A string as a quoted, escaped TOML literal.
fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_owned()).to_string()
}

/// The revset alias [`revset_file`] defines and callers pass to `-r`.
const QUERY_ALIAS: &str = "knives_internal_query()";

/// A temporary jj config file defining [`QUERY_ALIAS`] as `revset`, for
/// `--config-file`: it keeps the revset out of argv, where Linux refuses any
/// one argument over 131,072 bytes and callers such as `orphaned_commits`
/// list thousands of commit ids, and leaves the repository's config
/// untouched.
fn revset_file(revset: &str) -> Result<tempfile::NamedTempFile, JjError> {
    use std::io::Write as _;
    let write_error = |error: std::io::Error| JjError::Process {
        program: "write the revset file".to_owned(),
        detail: error.to_string(),
    };
    let mut file = tempfile::NamedTempFile::new().map_err(write_error)?;
    writeln!(
        file,
        "[revset-aliases]\n{} = {}",
        toml_string(QUERY_ALIAS),
        toml_string(revset)
    )
    .map_err(write_error)?;
    Ok(file)
}

/// `jj log`'s output of the id of each commit `revset` holds, one per line,
/// read in `repo` with `options` among jj's global options. The revset
/// reaches jj in a [`revset_file`], which lives until jj exits.
fn log_commit_ids(repo: &Path, options: &[&str], revset: &str) -> Result<String, JjError> {
    let repo_path = path(repo);
    let query_file = revset_file(revset)?;
    let query_path = path(query_file.path());
    let mut args = vec![
        "--repository",
        repo_path.as_str(),
        "--ignore-working-copy",
        "--config-file",
        query_path.as_str(),
    ];
    args.extend_from_slice(options);
    args.extend([
        "log",
        "--no-graph",
        "-r",
        QUERY_ALIAS,
        "-T",
        "commit_id ++ \"\\n\"",
    ]);
    command_args("jj", &args)
}

impl Repo {
    /// The first of `roots` that `::(immutable_heads() | root())` holds, as
    /// jj reads that rule read-only at the operation this reading is at, a
    /// staged one among them (`--at-operation`), or `None`: the check jj's
    /// `rebase -b` makes of the roots it moves, before the move
    /// ([`Stage::rebase_branch_onto`]) and again at the head when it lands
    /// ([`Staged::land`]).
    ///
    /// `rule`, when given, is the `immutable_heads()` the read runs under in
    /// place of the checkout's: the rule `knives start` writes pins every
    /// tagged and published release with its members, which a release
    /// rebase must move. The rebase passes `RepoEntry::rebase_immutable_heads`,
    /// which still pins the trunks, the series bases and upstream's tags, and
    /// only where the checkout states knives' own rule; with `None` the read
    /// runs under whatever rule the checkout states. The table form is the
    /// one `knives start` writes: a table at the command layer replaces the
    /// repository's `definition` key for key. The rebase checks the release
    /// it moves first (`refuse_edit_in_hand`), puts back every pushed or
    /// published name the move moved, and tags never move.
    fn immutable_root(
        &self,
        roots: &[JjCommitId],
        rule: Option<&str>,
    ) -> Result<Option<CommitId>, JjError> {
        let operation = self.repo.op_id().hex();
        let rule = rule.map(|rule| {
            format!(
                "{IMMUTABLE_HEADS_KEY}={{ definition = {}, doc = {} }}",
                toml_string(rule),
                toml_string("knives release rebase's rule for its own move")
            )
        });
        let roots = roots
            .iter()
            .map(jj_lib::object_id::ObjectId::hex)
            .collect::<Vec<_>>()
            .join(" | ");
        let revset = format!("({roots}) & ::(immutable_heads() | root())");
        let mut options = vec!["--at-operation", operation.as_str()];
        if let Some(rule) = &rule {
            options.extend(["--config", rule.as_str()]);
        }
        Ok(log_commit_ids(&self.path, &options, &revset)?
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(CommitId::new))
    }
}

/// Rewrites a release's message as ONE described operation, writing in the
/// same rewrite the union of every release log it leaves conflicted.
///
/// Returns the replacement commit id and the logs it unioned
/// ([`union_release_logs`]). `before` is the release as it was before
/// whatever moved it — a rebase — and its content of a log goes under the
/// blocks the move brought in. Descendants and bookmarks follow the rewrite,
/// as they do under `jj describe`; immutable commits refuse. The release
/// rebase stages it ([`Writing::Staged`]) and pushes the rewrite only once
/// the stage is stored and the fork's lock let go.
pub fn describe_release(
    writing: Writing<'_>,
    (commit, before): (&CommitId, &CommitId),
    (message, operation): (&str, &str),
) -> Result<(CommitId, Vec<UnionedFile>), JjError> {
    let repo = writing.open()?;
    let target = repo.commit(commit.as_str())?;
    let before = repo.commit(before.as_str())?;
    assert_mutable(repo.repo.as_ref(), std::slice::from_ref(&target))?;
    let parent_trees = trees_of(repo.repo.store(), target.parent_ids())?;
    let (tree, unions) = union_release_logs(target.tree(), &parent_trees, Some(&before.tree()))?;
    let rewritten = rewrite_description(writing, &repo, &target, (message, Some(tree)), operation)?;
    Ok((rewritten, unions))
}

/// Rewrite `commit`'s message as ONE described operation, and nothing else.
///
/// The new commit holds `commit`'s tree byte for byte, conflicts included:
/// unlike [`describe_release`], it unions no release log. It keeps
/// `commit`'s parents and change id. Descendants and bookmarks follow the
/// rewrite, and `commit` is hidden, as under `jj describe`. It refuses,
/// writing nothing, an immutable commit ([`assert_mutable`]), and a commit a
/// workspace's working copy rests on a descendant of
/// ([`JjError::WorkingCopyAbove`]): the rewrite would move that working copy.
/// The guard reads the same view the rewrite starts from. Returns the new
/// commit's id. `adopt` stages this rewrite ([`Writing::Staged`]) and pushes
/// its commit only once the stage is stored and the fork's lock let go.
/// It calls this guard only in its first pass. Its second pass makes no
/// rewrite; [`Staged::land`] refuses working-copy moves or new descendants
/// that could change the guard's answer during the push.
///
/// `tests/jj_repo.rs`'s
/// `describing_a_commit_rewrites_its_message_and_nothing_else` runs each of
/// these on a merge whose `CHANGELOG.md` is conflicted in a shape a union
/// resolves: the new commit's tree ids and conflicted files, parents and
/// change id are the old one's; its local bookmark is on the new commit;
/// `all()` no longer holds the old commit; a child's parent is the new
/// commit; a working copy on a child refuses; and a commit a tag pins
/// refuses.
pub fn describe_commit(
    writing: Writing<'_>,
    commit: &CommitId,
    (message, operation): (&str, &str),
) -> Result<CommitId, JjError> {
    let repo = writing.open()?;
    let target = repo.commit(commit.as_str())?;
    assert_mutable(repo.repo.as_ref(), std::slice::from_ref(&target))?;
    let mut workspaces = Vec::new();
    for (workspace, working) in repo.repo.view().wc_commit_ids() {
        if working != target.id() && repo.backend_is_ancestor(target.id(), working)? {
            workspaces.push(workspace.as_str().to_owned());
        }
    }
    if !workspaces.is_empty() {
        return Err(JjError::WorkingCopyAbove {
            commit: commit.as_str().to_owned(),
            workspaces,
        });
    }
    rewrite_description(writing, &repo, &target, (message, None), operation)
}

/// Rewrite `target`'s message, and its tree where `tree` names one, as ONE
/// described operation in `repo`; the caller checked that `target` is
/// mutable. Descendants and bookmarks follow, as under `jj describe`.
/// Returns the new commit's id.
#[allow(
    clippy::too_many_arguments,
    reason = "the writer and loaded view have distinct lifetimes from the commit, its content and the operation's description"
)]
fn rewrite_description(
    writing: Writing<'_>,
    repo: &Repo,
    target: &jj_lib::commit::Commit,
    (message, tree): (&str, Option<MergedTree>),
    operation: &str,
) -> Result<CommitId, JjError> {
    let mut tx = repo.repo.start_transaction();
    let mut rewrite = block_on(tx.repo_mut().rewrite_commit(target)).set_description(message);
    if let Some(tree) = tree {
        rewrite = rewrite.set_tree(tree);
    }
    let rewritten =
        block_on(rewrite.write()).map_err(|error| native_store_error(&error, repo.repo.store()))?;
    let rewritten = commit_id(rewritten.id());
    writing.end(repo, tx, operation)?;
    Ok(rewritten)
}

/// Point `name` at `revision` as ONE described operation, refusing backwards
/// or sideways movement.
///
/// Dated cuts retain this protection because each name records a new release;
/// [`set_bookmark_anywhere`] is the deliberate override.
pub fn set_bookmark(writing: Writing<'_>, name: &str, revision: &str) -> Result<(), JjError> {
    move_bookmark(writing, (name, revision), BookmarkMotion::ForwardOnly)
}

/// Move a release bookmark even when its fresh flat merge is sideways.
///
/// [`set_bookmark`] refuses sideways movement to preserve ordinary dated-release history.
/// Call this only after the caller has established that an in-place move is safe: fixed cuts
/// retain the preceding published cut through its remote-tracking ref, while `run_rebase` first
/// checks `repair_effect` so a followed consumer will receive the repair. The failed sideways
/// move that motivated this distinction means these helpers are not interchangeable.
pub fn set_bookmark_anywhere(
    writing: Writing<'_>,
    name: &str,
    revision: &str,
) -> Result<(), JjError> {
    move_bookmark(writing, (name, revision), BookmarkMotion::Anywhere)
}

/// How far a bookmark may move: [`BookmarkMotion::ForwardOnly`] refuses
/// backwards or sideways movement, [`BookmarkMotion::Anywhere`] is the
/// deliberate override for fixed release names.
#[derive(Clone, Copy, Debug)]
pub enum BookmarkMotion {
    ForwardOnly,
    Anywhere,
}

fn move_bookmark(
    writing: Writing<'_>,
    (name, revision): (&str, &str),
    motion: BookmarkMotion,
) -> Result<(), JjError> {
    let repo = writing.open()?;
    let target = repo.commit(revision)?;
    guard_bookmark_motion(repo.repo.as_ref(), (name, target.id()), motion)?;
    let mut tx = repo.repo.start_transaction();
    tx.repo_mut()
        .set_local_bookmark_target(JjRefName::new(name), RefTarget::normal(target.id().clone()));
    let operation = format!(
        "knives: point {name} at {}",
        short_id(&target.id().to_string())
    );
    writing.end(&repo, tx, &operation)
}

/// Refuse a [`BookmarkMotion::ForwardOnly`] move that is backwards or sideways.
///
/// Takes the repo abstraction rather than [`Repo`] so a publish can ask the
/// question inside its own transaction, whose index is the only one that
/// contains the just-written commit.
fn guard_bookmark_motion(
    repo: &dyn jj_lib::repo::Repo,
    (name, target): (&str, &JjCommitId),
    motion: BookmarkMotion,
) -> Result<(), JjError> {
    if matches!(motion, BookmarkMotion::ForwardOnly)
        && let Some(current) = repo
            .view()
            .get_local_bookmark(JjRefName::new(name))
            .as_normal()
        && !block_on(repo.index().is_ancestor(current, target)).map_err(|error| {
            JjError::Revision {
                revision: target.to_string(),
                detail: error.to_string(),
            }
        })?
    {
        return Err(JjError::Revision {
            revision: name.to_owned(),
            detail: "refusing to move the bookmark backwards or sideways".to_owned(),
        });
    }
    Ok(())
}

/// Commits matching a revset, resolved through jj porcelain.
///
/// Exists for queries jj-lib makes hard (glob descriptions, `empty()`,
/// ancestry set arithmetic) and for callers that need "no matches" as an
/// empty answer rather than an error: `jj log` on an EMPTY REVSET prints
/// nothing and exits zero (verified with `none()`). Note that naming a hidden
/// commit id in a revset resurrects it into the resolution (even through
/// `all() & <id>`, verified); callers asking about visibility must list a
/// visibility-scoped revset and test membership themselves.
///
/// The revset reaches jj as an alias in a temporary config file
/// (`--config-file`), never in argv.
pub fn commits_matching(repo: &Path, revset: &str) -> Result<Vec<CommitId>, JjError> {
    Ok(log_commit_ids(repo, &[], revset)?
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| CommitId::new(line.trim()))
        .collect())
}

/// Names reaped and names whose abandon was refused, from one operation.
#[derive(Debug)]
pub struct ReapWrite {
    pub abandoned: Vec<String>,
    pub refused: Vec<(String, JjError)>,
    /// The heads the reap exposed, hidden in the same operation
    /// ([`hide_exposed`]).
    pub hidden: Vec<HiddenHead>,
}

/// Forget every ref of each name and abandon its commits, as ONE operation.
///
/// Forgetting first releases the pins the names themselves hold: a superseded
/// cut's own re-materialized `@origin` ref keeps it immutable, and forgetting
/// (unlike deleting) erases local knowledge only — nothing changes on any
/// remote. A commit still immutable AFTER its refs are forgotten (an untracked
/// remote pin someone else pushed, a trunk, a tag), or still named by a local
/// bookmark of a name not being reaped, refuses its abandon and is reported
/// without stopping later names. The porcelain forget/abandon sequence this
/// replaces refused an immutable commit the same way, in two operations per
/// name; `jj abandon` does not refuse a commit a bookmark names.
///
/// `earlier` are the earlier writes of every reaped name: what abandoning a
/// cut leaves a head nothing holds is hidden in the same operation when it is
/// one of them or superseded ([`hide_exposed`]), unless `live`, the live cut,
/// carries conflicts.
pub fn forget_and_abandon(
    repo: &Path,
    entries: &[(String, Vec<CommitId>)],
    (earlier, live): (&[CommitId], Option<&CommitId>),
    operation: &str,
) -> Result<ReapWrite, JjError> {
    let repo = Repo::open_to_write(repo)?;
    let mut tx = repo.repo.start_transaction();
    let mut outcome = ReapWrite {
        abandoned: Vec::new(),
        refused: Vec::new(),
        hidden: Vec::new(),
    };
    for (name, targets) in entries {
        forget_refs(tx.repo_mut(), name);
        let commits: Vec<jj_lib::commit::Commit> = targets
            .iter()
            .map(|target| repo.commit(target.as_str()))
            .collect::<Result<_, _>>()?;
        // Gate against the transaction's view: the refs just forgotten no
        // longer pin, exactly as they no longer pinned the porcelain abandon.
        match assert_mutable(tx.repo(), &commits)
            .and_then(|()| assert_unbookmarked(tx.repo(), &commits, entries))
        {
            Ok(()) => {
                for commit in &commits {
                    tx.repo_mut().record_abandoned_commit(commit);
                }
                outcome.abandoned.push(name.clone());
            }
            Err(error) => outcome.refused.push((name.clone(), error)),
        }
    }
    let conflicted = match live {
        Some(live) => repo.commit(live.as_str())?.has_conflict(),
        None => false,
    };
    outcome.hidden = hide_exposed(
        &mut tx,
        &Exposure {
            earlier,
            moved: MovedName {
                name: "",
                publish_remote: None,
            },
            conflicted,
        },
    )?;
    commit_mutation(&repo, tx, operation)?;
    Ok(outcome)
}

/// Refuse to abandon a commit that a local bookmark still names, other than a
/// bookmark of a name in `reaped`.
///
/// jj moves a local bookmark off an abandoned commit onto its parents, so a
/// bookmark kept on a release merge (a `keep/…` retention name) would come out
/// conflicted, one side per member. jj's default rule does not pin a local
/// bookmark, so [`assert_mutable`] lets it through.
fn assert_unbookmarked(
    repo: &dyn jj_lib::repo::Repo,
    targets: &[jj_lib::commit::Commit],
    reaped: &[(String, Vec<CommitId>)],
) -> Result<(), JjError> {
    for target in targets {
        if let Some((bookmark, _)) = repo
            .view()
            .local_bookmarks_for_commit(target.id())
            .find(|(bookmark, _)| !reaped.iter().any(|(name, _)| name == bookmark.as_str()))
        {
            return Err(JjError::Bookmarked {
                commit: short_id(&target.id().to_string()).to_owned(),
                bookmark: bookmark.as_str().to_owned(),
            });
        }
    }
    Ok(())
}

/// Forget a bookmark and its remote-tracking refs in the transaction's view:
/// the same view edits `jj bookmark forget --include-remotes` makes. Erases
/// local knowledge only; nothing is deleted on any remote, and a later fetch
/// re-materializes whatever still exists there.
fn forget_refs(mut_repo: &mut MutableRepo, name: &str) {
    let ref_name = JjRefName::new(name);
    let remotes: Vec<String> = mut_repo
        .view()
        .bookmarks()
        .filter(|(bookmark, _)| *bookmark == ref_name)
        .flat_map(|(_, targets)| {
            targets
                .remote_refs
                .into_iter()
                .map(|(remote, _)| remote.as_str().to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    mut_repo.set_local_bookmark_target(ref_name, RefTarget::absent());
    for remote in &remotes {
        mut_repo.set_remote_bookmark(
            ref_name.to_remote_symbol(JjRemoteName::new(remote)),
            RemoteRef::absent(),
        );
    }
}

/// Abandon commits by explicit id, as ONE described operation.
///
/// Immutable commits refuse, as they do under `jj abandon`. Descendants are
/// rebased onto the abandoned commits' parents in the same operation, so ids
/// of later targets never go stale (the old one-at-a-time porcelain lesson).
/// An empty slice is a no-op.
pub fn abandon_commits(repo: &Path, commits: &[CommitId], operation: &str) -> Result<(), JjError> {
    if commits.is_empty() {
        return Ok(());
    }
    let repo = Repo::open_to_write(repo)?;
    let targets: Vec<jj_lib::commit::Commit> = commits
        .iter()
        .map(|commit| repo.commit(commit.as_str()))
        .collect::<Result<_, _>>()?;
    assert_mutable(repo.repo.as_ref(), &targets)?;
    let mut tx = repo.repo.start_transaction();
    for target in &targets {
        tx.repo_mut().record_abandoned_commit(target);
    }
    commit_mutation(&repo, tx, operation)
}

impl Repo {
    /// The tagged commits a move of `release`'s branch onto `onto` will copy
    /// rather than move ([`Stage::rebase_branch_onto`]).
    ///
    /// Those are the visible tagged commits in `roots(onto..release)::` that
    /// are not ancestors of `release`, as this reading holds them: in a fork,
    /// earlier published releases resting on member commits. They come in
    /// the order jj's `log` lists them, newest first.
    ///
    /// A rewrite moves bookmarks, never tags, so each tagged original stays
    /// where it is under its tag and the move leaves an untagged copy with
    /// the same change id beside it: what [`abandon_tagged_copies`] cleans
    /// up. Ask before the move; afterwards the originals are no longer on the
    /// moved branch.
    pub fn tagged_commits_a_rebase_copies(
        &self,
        release: &CommitId,
        onto: &CommitId,
    ) -> Result<Vec<CommitId>, JjError> {
        let release = self.commit(release.as_str())?.id().clone();
        let onto = self.commit(onto.as_str())?.id().clone();
        let tagged: Vec<JjCommitId> = self
            .repo
            .view()
            .local_tags()
            .flat_map(|(_, target)| target.adds().flatten().cloned())
            .collect();
        let shown = release.hex();
        let revision_error = revset_error(&shown);
        let copied = ResolvedRevsetExpression::commit(onto)
            .range(&ResolvedRevsetExpression::commit(release.clone()))
            .roots()
            .descendants()
            .intersection(&ResolvedRevsetExpression::commits(tagged))
            .minus(&ResolvedRevsetExpression::commit(release).ancestors())
            .evaluate(self.repo.as_ref())
            .map_err(revision_error)?;
        collect_stream(copied.stream())
            .into_iter()
            .map(|id| id.map(|id| commit_id(&id)).map_err(revision_error))
            .collect()
    }
}

/// A rebase's copy of a tagged commit, and what became of it.
#[derive(Debug)]
pub struct TaggedCopy {
    /// The tagged original, which keeps its commit id.
    pub original: CommitId,
    /// The tags on the original.
    pub tags: Vec<String>,
    /// The untagged copy the rebase made: same change id, descended from the target.
    pub copy: CommitId,
    /// Why the copy was left in place; `None` when it was abandoned.
    pub kept: Option<String>,
}

/// Put each local bookmark of `targets` back on its commit where something
/// moved it, as ONE described operation; returns those put back.
///
/// A branch move ([`Stage::rebase_branch_onto`]), as `jj rebase -b`, rewrites
/// every descendant of the commits it moves, and the bookmarks on them
/// follow: an earlier release resting on a member would end up on a
/// rewritten copy, and pushing that name would move what was published. A
/// bookmark no longer present is left absent.
pub fn restore_local_bookmarks(
    writing: Writing<'_>,
    targets: &[(String, CommitId)],
    operation: &str,
) -> Result<Vec<(String, CommitId)>, JjError> {
    let repo = writing.open()?;
    let mut moved = Vec::new();
    for (name, commit) in targets {
        let current = repo.repo.view().get_local_bookmark(JjRefName::new(name));
        if current.is_absent() {
            continue;
        }
        let wanted = repo.commit(commit.as_str())?;
        if current.as_normal() != Some(wanted.id()) {
            moved.push((name.clone(), wanted));
        }
    }
    if moved.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = repo.repo.start_transaction();
    for (name, commit) in &moved {
        tx.repo_mut().set_local_bookmark_target(
            JjRefName::new(name),
            RefTarget::normal(commit.id().clone()),
        );
    }
    writing.end(&repo, tx, operation)?;
    Ok(moved
        .into_iter()
        .map(|(name, commit)| (name, commit_id(commit.id())))
        .collect())
}

/// How a walk of this clone's operation log ended ([`walk_operations`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OperationWalk<B> {
    /// A visit ended it, with what that visit found.
    Ended(B),
    /// It read every operation: each path back from the head ended at the
    /// root operation.
    Complete,
    /// It read [`MAX_HISTORY_OPS`] operations first.
    Bounded,
}

/// Walk this clone's operation log back from `head` and visit each
/// operation once, `head` first and each operation after every operation
/// that has it for a parent: jj's own walk of an operation's ancestors
/// ([`jj_lib::op_walk::walk_ancestors`]), which follows every parent of an
/// operation that merges others and keeps the set of the operations it
/// has read, so no operation is read twice. It is the one walk of this
/// clone's own history, for [`Repo::local_abandonment`].
///
/// `visit` ends the walk with what it found ([`ControlFlow::Break`]). The
/// walk reads at most [`MAX_HISTORY_OPS`] operations.
fn walk_operations<B>(
    head: &Operation,
    mut visit: impl FnMut(&Operation) -> Result<ControlFlow<B>, JjError>,
) -> Result<OperationWalk<B>, JjError> {
    let unread = |error: jj_lib::op_store::OpStoreError| JjError::Parse {
        detail: error.to_string(),
    };
    let mut read = 0;
    let mut stream = std::pin::pin!(jj_lib::op_walk::walk_ancestors(std::slice::from_ref(head)));
    while let Some(operation) = block_on(std::future::poll_fn(|context| {
        stream.as_mut().poll_next(context)
    }))
    .transpose()
    .map_err(unread)?
    {
        if read == MAX_HISTORY_OPS {
            return Ok(OperationWalk::Bounded);
        }
        read += 1;
        if let ControlFlow::Break(found) = visit(&operation)? {
            return Ok(OperationWalk::Ended(found));
        }
    }
    Ok(OperationWalk::Complete)
}

/// The release a rebase moved, as the cleanup of the copies it made reads
/// it: what the cleanup may hide of what it exposes ([`hide_exposed`]).
#[derive(Debug, Clone, Copy)]
pub struct RebasedName<'a> {
    pub name: &'a str,
    pub publish_remote: &'a str,
    /// The rebased release, whose conflicts stop the hiding.
    pub commit: &'a CommitId,
    /// Every earlier write of the name ([`crate::release_model::EarlierWrites`]).
    pub earlier: &'a [CommitId],
}

/// What [`abandon_tagged_copies`] found and did.
#[derive(Debug, Default)]
pub struct TaggedCopies {
    pub copies: Vec<TaggedCopy>,
    /// The heads abandoning the copies exposed, hidden in the same operation
    /// ([`hide_exposed`]).
    pub hidden: Vec<HiddenHead>,
}

/// Abandon the copies a rebase onto `dest` made of `originals`, as ONE
/// described operation.
///
/// A copy is a visible commit sharing an original's change id that descends
/// from `dest`. It is abandoned only when nothing rests on it: no local
/// bookmark, no workspace's working copy, nothing jj's default rule pins
/// ([`assert_mutable`]), and no descendant that stays — a descendant that is
/// itself a copy being abandoned does not count, so tagged commits stacked on
/// each other go together, children first. Otherwise the copy stays, and
/// [`TaggedCopy::kept`] says why: a commit someone built on, or checked out, is
/// theirs to decide about. The originals, their tags and every remote ref are
/// untouched. What the abandons leave a head nothing holds is hidden in the
/// same operation when it is an earlier write of `release` or superseded,
/// unless the rebased release carries conflicts.
pub fn abandon_tagged_copies(
    writing: Writing<'_>,
    originals: &[CommitId],
    (dest, release): (&CommitId, RebasedName<'_>),
    operation: &str,
) -> Result<TaggedCopies, JjError> {
    struct Found {
        original: CommitId,
        tags: Vec<String>,
        commit: jj_lib::commit::Commit,
        /// Why it stays whatever happens to its descendants.
        held: Option<String>,
        descendants: Vec<JjCommitId>,
    }
    if originals.is_empty() {
        return Ok(TaggedCopies::default());
    }
    let repo = writing.open()?;
    let dest = repo.commit(dest.as_str())?.id().clone();
    let mut found = Vec::new();
    for original in originals {
        let original_id = repo.commit(original.as_str())?.id().clone();
        let tags: Vec<String> = repo
            .repo
            .view()
            .local_tags()
            .filter(|(_, target)| target.adds().flatten().any(|id| id == &original_id))
            .map(|(name, _)| name.as_str().to_owned())
            .collect();
        for copy in repo.rewrites_of(original.as_str())? {
            let commit = repo.commit(copy.as_str())?;
            if !repo.backend_is_ancestor(&dest, commit.id())? {
                continue;
            }
            let held = match what_holds(&repo, commit.id()) {
                Some(reason) => Some(reason),
                None => assert_mutable(repo.repo.as_ref(), std::slice::from_ref(&commit))
                    .err()
                    .map(|error| error.to_string()),
            };
            let descendants = repo.descendants_of(commit.id())?;
            found.push(Found {
                original: original.clone(),
                tags: tags.clone(),
                commit,
                held,
                descendants,
            });
        }
    }
    // Children first: a copy goes once everything resting on it goes too.
    let mut abandoned: BTreeSet<JjCommitId> = BTreeSet::new();
    loop {
        let before = abandoned.len();
        for copy in &found {
            if copy.held.is_none()
                && copy
                    .descendants
                    .iter()
                    .all(|descendant| abandoned.contains(descendant))
            {
                abandoned.insert(copy.commit.id().clone());
            }
        }
        if abandoned.len() == before {
            break;
        }
    }
    let mut copies = Vec::with_capacity(found.len());
    for copy in &found {
        let kept = if abandoned.contains(copy.commit.id()) {
            None
        } else {
            let staying: Vec<&JjCommitId> = copy
                .descendants
                .iter()
                .filter(|descendant| !abandoned.contains(*descendant))
                .collect();
            let mut reasons: Vec<String> = copy.held.iter().cloned().collect();
            if !staying.is_empty() {
                reasons.push(descendants_that_stay(&repo, &staying)?);
            }
            Some(reasons.join("; "))
        };
        copies.push(TaggedCopy {
            original: copy.original.clone(),
            tags: copy.tags.clone(),
            copy: commit_id(copy.commit.id()),
            kept,
        });
    }
    let abandoning: Vec<&jj_lib::commit::Commit> = found
        .iter()
        .filter(|copy| abandoned.contains(copy.commit.id()))
        .map(|copy| &copy.commit)
        .collect();
    let hidden = abandon_copies(writing, &repo, &abandoning, release, operation)?;
    Ok(TaggedCopies { copies, hidden })
}

/// Abandon `copies` as ONE described operation, hiding what that leaves a
/// head nothing holds when it is an earlier write of `release` or superseded
/// ([`hide_exposed`]); what was hidden. No copies, no operation.
#[allow(
    clippy::too_many_arguments,
    reason = "the writer and loaded view are independent from the copied commits, release retention context and operation name"
)]
fn abandon_copies(
    writing: Writing<'_>,
    repo: &Repo,
    copies: &[&jj_lib::commit::Commit],
    release: RebasedName<'_>,
    operation: &str,
) -> Result<Vec<HiddenHead>, JjError> {
    if copies.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = repo.repo.start_transaction();
    for copy in copies {
        tx.repo_mut().record_abandoned_commit(copy);
    }
    let hidden = hide_exposed(
        &mut tx,
        &Exposure {
            earlier: release.earlier,
            moved: MovedName {
                name: release.name,
                publish_remote: Some(release.publish_remote),
            },
            conflicted: repo.commit(release.commit.as_str())?.has_conflict(),
        },
    )?;
    writing.end(repo, tx, operation)?;
    Ok(hidden)
}

/// The workspaces with `id` checked out.
fn checked_out_by(repo: &Repo, id: &JjCommitId) -> Vec<String> {
    repo.repo
        .view()
        .wc_commit_ids()
        .iter()
        .filter(|(_, wc)| *wc == id)
        .map(|(name, _)| name.as_str().to_owned())
        .collect()
}

/// Workspaces with `id` checked out and local bookmarks on it, as one
/// sentence, or `None` when there are neither.
fn what_holds(repo: &Repo, id: &JjCommitId) -> Option<String> {
    let mut reasons = Vec::new();
    let workspaces = checked_out_by(repo, id);
    if !workspaces.is_empty() {
        reasons.push(format!(
            "it is the working copy of {}",
            workspaces.join(", ")
        ));
    }
    let bookmarks: Vec<&str> = repo
        .repo
        .view()
        .local_bookmarks_for_commit(id)
        .map(|(name, _)| name.as_str())
        .collect();
    if !bookmarks.is_empty() {
        reasons.push(format!("bookmark {} points at it", bookmarks.join(", ")));
    }
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

/// "it has descendants, whose heads are …": the newest of `staying`, each
/// with the workspaces that have it checked out.
fn descendants_that_stay(repo: &Repo, staying: &[&JjCommitId]) -> Result<String, JjError> {
    let mut heads = Vec::new();
    for candidate in staying {
        let mut is_head = true;
        for other in staying {
            if other != candidate && repo.backend_is_ancestor(candidate, other)? {
                is_head = false;
                break;
            }
        }
        if is_head {
            let short = short_id(&candidate.to_string()).to_owned();
            let workspaces = checked_out_by(repo, candidate);
            heads.push(if workspaces.is_empty() {
                short
            } else {
                format!("{short}, the working copy of {}", workspaces.join(", "))
            });
        }
    }
    heads.sort();
    Ok(format!(
        "it has descendants, whose heads are {}",
        heads.join("; ")
    ))
}

/// The git repository jj keeps its objects in.
fn backing_git_dir(repo: &Path) -> Result<PathBuf, JjError> {
    let store = Repo::repository_store_path(repo)?.join("store");
    let target =
        std::fs::read_to_string(store.join("git_target")).map_err(|error| JjError::Process {
            program: "read git_target".to_owned(),
            detail: error.to_string(),
        })?;
    let target = target.trim();
    Ok(if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        store.join(target)
    })
}

/// Fetch one pull request's head and make it a local bookmark `pull/<n>`.
///
/// Needed to carry someone else's pull request as a release parent: without the
/// objects locally the commit cannot be a merge parent at all. Measured, because
/// none of the obvious routes work. `jj git fetch` brings branches only, so the
/// commit stays invisible. Fetching into `refs/pull/N/head` inside jj's backing
/// store does not help either: jj imports branches and tags, not pull refs, so
/// the commit remains unresolvable. Fetching into a branch-shaped ref and then
/// importing does work, and the result is usable as a parent.
///
/// This writes a local bookmark. It never writes to a remote. The git fetch
/// uses [`fetch_command`], so a concurrent sync of the same pull request can
/// lose a ref-update race without failing the carried-parent fetch.
pub fn fetch_pull_ref(repo: &Path, remote_url: &str, number: u64) -> Result<CommitId, JjError> {
    let git_dir = backing_git_dir(repo)?;
    let refspec = format!("refs/pull/{number}/head:refs/heads/pull/{number}");
    let git_dir_arg = git_dir.display().to_string();
    let _ = fetch_command(
        "git",
        &["--git-dir", &git_dir_arg, "fetch", remote_url, &refspec],
    )?;
    let _ = command(
        "jj",
        [
            "--repository",
            &path(repo),
            "--ignore-working-copy",
            "git",
            "import",
        ],
    )?;
    let found = command(
        "jj",
        [
            "--repository",
            &path(repo),
            "--ignore-working-copy",
            "log",
            "--no-graph",
            "-r",
            &format!("pull/{number}"),
            "-T",
            "commit_id",
        ],
    )?;
    Ok(CommitId::new(found.trim()))
}

pub fn forget_workspace(repo: &Path, name: &str) -> Result<(), JjError> {
    let _ = command(
        "jj",
        [
            "--repository",
            &path(repo),
            "--ignore-working-copy",
            "workspace",
            "forget",
            name,
        ],
    )?;
    Ok(())
}

#[derive(Debug)]
pub(crate) struct WorkspaceForgetPreimage {
    repo: PathBuf,
    name: WorkspaceName,
    destination: PathBuf,
    commit: Option<JjCommitId>,
    git_head: RefTarget,
    recorded_path: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorkspaceForget {
    Changed,
    Absent,
    Forgotten,
}

impl Repo {
    /// Capture before publishing the claim: a later reading must not authorize
    /// deletion of a replacement registered while that publication ran.
    pub(crate) fn prepare_workspace_forget(
        &self,
        name: &WorkspaceName,
        destination: &Path,
    ) -> Result<WorkspaceForgetPreimage, JjError> {
        let native_name = jj_lib::ref_name::WorkspaceName::new(name.as_str());
        let commit = self.repo.view().get_wc_commit_id(native_name).cloned();
        let recorded_path =
            recorded_workspace_path(&self.path, name.as_str())?.map(|path| comparable_path(&path));
        if commit.is_some() && recorded_path.as_ref() != Some(&comparable_path(destination)) {
            return Err(JjError::Open {
                path: destination.display().to_string(),
                detail: format!("workspace {name} has no matching recorded path"),
            });
        }
        Ok(WorkspaceForgetPreimage {
            repo: self.path.clone(),
            name: name.clone(),
            destination: destination.to_owned(),
            commit,
            git_head: self.repo.view().git_head(native_name).clone(),
            recorded_path,
        })
    }
}

impl WorkspaceForgetPreimage {
    /// Native publication and path-store locks bind removal to this preimage.
    /// Keep the path record: deleting it by name after unlocking could erase a
    /// replacement. Native add overwrites it after successful view removal.
    pub(crate) fn forget(&self) -> Result<WorkspaceForget, JjError> {
        let failure = |error: &dyn std::fmt::Display| JjError::Open {
            path: self.repo.display().to_string(),
            detail: format!("conditional workspace removal failed: {error}"),
        };
        let loader = Repo::loader(&self.repo, Signing::AsUser)?;
        let heads = loader.op_heads_store();
        if heads
            .as_ref()
            .downcast_ref::<jj_lib::simple_op_heads_store::SimpleOpHeadsStore>()
            .is_none()
        {
            return Err(JjError::Open {
                path: self.repo.display().to_string(),
                detail: "conditional workspace removal requires the native simple head store"
                    .to_owned(),
            });
        }
        let head_ids = block_on(heads.get_op_heads()).map_err(|error| failure(&error))?;
        let [head_id] = head_ids.as_slice() else {
            return Ok(WorkspaceForget::Changed);
        };
        let operation =
            block_on(loader.load_operation(head_id)).map_err(|error| failure(&error))?;
        let current = block_on(loader.load_at(&operation)).map_err(|error| failure(&error))?;
        let name = jj_lib::ref_name::WorkspaceName::new(self.name.as_str());
        if current.view().get_wc_commit_id(name) != self.commit.as_ref()
            || current.view().git_head(name) != &self.git_head
        {
            return Ok(WorkspaceForget::Changed);
        }
        // Writing remains unpublished and exports no Git refs. A changed head
        // below must leave the current view and every exported ref untouched.
        let written = if self.commit.is_some() {
            let mut transaction = current.start_transaction();
            block_on(transaction.repo_mut().remove_workspace(name))
                .map_err(|error| failure(&error))?;
            block_on(transaction.repo_mut().rebase_descendants())
                .map_err(|error| failure(&error))?;
            Some(
                block_on(transaction.write(format!("forget vanished workspace {}", self.name)))
                    .map_err(|error| failure(&error))?
                    .leave_unpublished(),
            )
        } else {
            None
        };
        let repo_dir = self.repo.join(".jj/repo");
        let store_dir = repo_dir.join("workspace_store");
        let store = if store_dir.join("index").is_file() {
            Some(SimpleWorkspaceStore::load(&store_dir).map_err(|error| failure(&error))?)
        } else {
            None
        };
        let _head_lock = block_on(heads.lock()).map_err(|error| failure(&error))?;
        if block_on(heads.get_op_heads()).map_err(|error| failure(&error))? != head_ids {
            return Ok(WorkspaceForget::Changed);
        }
        let _path_lock = store
            .as_ref()
            .map(|_| jj_lib::lock::FileLock::lock(repo_dir.join("workspace_store/index.lock")))
            .transpose()
            .map_err(|error| failure(&error))?;
        let recorded = store
            .as_ref()
            .map(|store| store.get_workspace_path(name))
            .transpose()
            .map_err(|error| failure(&error))?
            .flatten()
            // jj-lib roots the recorded path at the repository directory.
            .map(|path| comparable_path(&lexically_normal(&path)));
        if recorded != self.recorded_path {
            return Ok(WorkspaceForget::Changed);
        }
        match std::fs::symlink_metadata(&self.destination) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => return Ok(WorkspaceForget::Changed),
            Err(error) => {
                return Err(JjError::Open {
                    path: self.destination.display().to_string(),
                    detail: error.to_string(),
                });
            }
        }
        if let Some(written) = written {
            block_on(heads.update_op_heads(&head_ids, written.op_id()))
                .map_err(|error| failure(&error))?;
            Ok(WorkspaceForget::Forgotten)
        } else {
            Ok(WorkspaceForget::Absent)
        }
    }
}

/// The working-copy commit a workspace's snapshot left, by change and commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingCopySnapshot {
    pub change: String,
    pub commit: String,
    /// Whether that commit is empty and has no description: jj abandons such
    /// a working copy when it forgets its workspace, unless something else
    /// holds it, and keeps every other one.
    pub discardable: bool,
}

impl std::fmt::Display for WorkingCopySnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "change {} (commit {})", self.change, self.commit)
    }
}

/// Snapshot the working copy of the checkout at `repo`: `jj util snapshot`.
///
/// jj's own `rebase` snapshots before it moves anything. A release rebase
/// does so before it stages its move, and again, afresh, in its second pass
/// before it lands the move, so the move rewrites what the working copy holds
/// and the landing's compare-and-swap reads an edit made during the push
/// ([`Staged::land`]). What jj warns of while it snapshots is jj's own to
/// say, and is not read here.
pub fn snapshot_checkout(repo: &Path) -> Result<(), JjError> {
    let _ = command_output("jj", &["--repository", &path(repo), "util", "snapshot"])?;
    Ok(())
}

/// Check out, in the checkout at `repo`, the working-copy commit a landing
/// moved it to: `jj workspace update-stale`.
///
/// It also resets a colocated git `HEAD`, as jj does for a working copy its
/// own command moved. A landing commits in process and leaves the files on
/// disk as they were ([`Landed::own_working_copy_moved`]).
pub fn update_stale_checkout(repo: &Path) -> Result<(), JjError> {
    let _ = command_output(
        "jj",
        &["--repository", &path(repo), "workspace", "update-stale"],
    )?;
    Ok(())
}

/// Snapshots the working copy at `directory` into its working-copy commit and
/// names that commit, so a workspace about to be forgotten or removed keeps
/// every edit made there.
///
/// It also reads whether jj may abandon that commit when the workspace is
/// forgotten ([`WorkingCopySnapshot::discardable`]).
///
/// Errs when jj cannot snapshot (a stale working copy, a lock it cannot take),
/// and when it says anything is wrong while succeeding: jj reports a snapshot
/// that left something out (a new file over `snapshot.max-new-file-size`, a
/// name that is not UTF-8) as a warning and still exits 0, and removing the
/// directory would then lose what it left out. Any warning counts, not one
/// spelling: a warning this code does not know is no proof the snapshot is
/// whole. What jj did snapshot stays in its commit either way.
pub fn snapshot_workspace(directory: &Path) -> Result<WorkingCopySnapshot, JjError> {
    let shown = path(directory);
    let (_, warnings) = command_output("jj", &["--repository", &shown, "util", "snapshot"])?;
    if warnings
        .lines()
        .any(|line| line.trim_start().starts_with("Warning:"))
    {
        return Err(JjError::Process {
            program: format!("jj --repository {shown} util snapshot"),
            detail: warnings.trim().to_owned(),
        });
    }
    let ids = command(
        "jj",
        [
            "--repository",
            &shown,
            "--ignore-working-copy",
            "log",
            "--no-graph",
            "-r",
            "@",
            "-T",
            r#"change_id.short(12) ++ " " ++ commit_id.short(12) ++ " "
                ++ if(empty, if(description, "described", "discardable"), "changed")"#,
        ],
    )?;
    let mut words = ids.split_whitespace();
    let (Some(change), Some(commit), Some(kind), None) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return Err(JjError::Parse {
            detail: format!("working-copy ids of {shown}: {ids:?}"),
        });
    };
    Ok(WorkingCopySnapshot {
        change: change.to_owned(),
        commit: commit.to_owned(),
        discardable: kind == "discardable",
    })
}

/// Where jj recorded workspace `name` of `repo`, or `None` when it recorded
/// no path for the name (a workspace made before jj recorded them).
///
/// The record is the repository's answer to where a workspace lives: the
/// registry's `workspaces` root only says where new ones go, and a workspace
/// made under an earlier root stays where it was made. Read from the
/// repository's workspace store in process: jj stores the path relative to
/// `.jj/repo` and the store answers it rooted there, and the `jj workspace
/// root` of the pinned jj refuses to answer once that directory is gone.
fn recorded_workspace_path(repo: &Path, name: &str) -> Result<Option<PathBuf>, JjError> {
    let repo_dir = repo.join(".jj/repo");
    // Loading a store that does not exist creates an empty one; this only reads.
    if !repo_dir.join("workspace_store").join("index").is_file() {
        return Ok(None);
    }
    let store_error = |detail: String| JjError::Open {
        path: repo_dir.display().to_string(),
        detail,
    };
    let recorded = SimpleWorkspaceStore::load(&repo_dir.join("workspace_store"))
        .map_err(|error| store_error(error.to_string()))?
        .get_workspace_path(jj_lib::ref_name::WorkspaceName::new(name))
        .map_err(|error| store_error(error.to_string()))?;
    Ok(recorded.map(|recorded| lexically_normal(&recorded)))
}

/// Where workspace `name` of `repo` lives: the path jj recorded for it, while
/// the repository still has a workspace of that name. `None` when it has none,
/// or recorded no path for it.
///
/// The store is not enough alone: `jj workspace forget` leaves the forgotten
/// name's path in it, so a finished branch would otherwise be "found" at its
/// old directory and restarted there.
pub fn registered_workspace_path(repo: &Path, name: &str) -> Result<Option<PathBuf>, JjError> {
    let registered = Repo::open(repo)?
        .workspaces()?
        .iter()
        .any(|(workspace, _)| workspace.as_str() == name);
    if !registered {
        return Ok(None);
    }
    recorded_workspace_path(repo, name)
}

/// Every directory jj's record of workspace `name` of `repo` names, while
/// the repository still has a workspace of that name.
///
/// The record is read against each path the mount table shows the checkout
/// at ([`crate::spelling::every`]), and against `repo` as given where it is
/// not among them. Empty when it has none, or recorded no path for it.
///
/// jj stores the path relative to `.jj/repo` as spelled by the process that
/// added the workspace, and a bind mount gives the checkout two spellings
/// whose `..` are different directories: a record written through
/// `~/src/x`, a bind mount of `/data/src/x`, names `~/worktrees/a` read from
/// the first and `/data/worktrees/a` read from the second. Only the
/// directory that is there says which spelling wrote it.
pub fn registered_workspace_paths(repo: &Path, name: &str) -> Result<Vec<PathBuf>, JjError> {
    let registered = Repo::open(repo)?
        .workspaces()?
        .iter()
        .any(|(workspace, _)| workspace.as_str() == name);
    if !registered {
        return Ok(Vec::new());
    }
    recorded_workspace_paths(repo, name)
}

/// [`recorded_workspace_path`] read against each spelling of `repo`
/// ([`registered_workspace_paths`]), each directory once.
fn recorded_workspace_paths(repo: &Path, name: &str) -> Result<Vec<PathBuf>, JjError> {
    let mut spellings = crate::spelling::every(repo);
    if !spellings.iter().any(|spelling| spelling == repo) {
        spellings.push(repo.to_owned());
    }
    let mut recorded = Vec::new();
    for spelling in spellings {
        if let Some(path) = recorded_workspace_path(&spelling, name)?
            && !recorded.contains(&path)
        {
            recorded.push(path);
        }
    }
    Ok(recorded)
}

/// Where jj recorded workspace `name` of `repo`, or `None` when that is
/// `destination` itself, read against any spelling of `repo`
/// ([`registered_workspace_paths`]).
///
/// Paths compare through symbolic links above them. Errs when jj recorded no
/// path for the name (a workspace made before jj recorded them).
///
/// A workspace name is the repository's, not a path's: a same-named workspace
/// can live elsewhere (one added by hand), and forgetting the name for a
/// vanished directory at `destination` would take that live one over.
pub fn workspace_recorded_elsewhere(
    repo: &Path,
    name: &str,
    destination: &Path,
) -> Result<Option<PathBuf>, JjError> {
    let recorded = recorded_workspace_paths(repo, name)?;
    let Some(first) = recorded.first() else {
        return Err(JjError::Open {
            path: repo.join(".jj/repo").display().to_string(),
            detail: format!("Workspace has no recorded path: {name}"),
        });
    };
    let destination = comparable_path(destination);
    Ok((!recorded
        .iter()
        .any(|path| comparable_path(path) == destination))
    .then(|| first.clone()))
}

/// `path` with `.` and `..` components resolved as written, without touching
/// the file system: the directory a recorded path names may be gone.
fn lexically_normal(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

/// Run a command with a revision checked out, and return its output.
///
/// A temporary workspace rather than moving `@`: these repositories are worked
/// concurrently, and checking something out under another agent is the accident
/// this tool exists to prevent. Workspaces are cheap, well under a second,
/// because tracked content is small even in a large checkout. It opens under
/// `workspace_root`, where the repository's branch workspaces live, so a
/// checkout at `~/<name>` does not scatter measurement directories across `~`.
pub fn output_at_revision(
    repo: &Path,
    workspace_root: &Path,
    revision: &str,
    shell_command: &str,
) -> Result<String, JjError> {
    let name = format!("knives-measure-{}", std::process::id());
    let destination = workspace_root.join(format!(".{name}"));
    add_workspace(repo, &name, &destination, revision)?;

    let result = Command::new("sh")
        .args(["-c", shell_command])
        .current_dir(&destination)
        .output();

    // Always clean up, on every path.
    let _ = forget_workspace(repo, &name);
    let _ = std::fs::remove_dir_all(&destination);

    let output = result.map_err(|error| JjError::Process {
        program: shell_command.to_owned(),
        detail: error.to_string(),
    })?;
    Ok(format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

/// Files `revision` leaves conflicted, in the repository at `repo` as it
/// stands now ([`Repo::conflicted_files`]).
pub fn conflicted_files(repo: &Path, revision: &str) -> Result<Vec<String>, JjError> {
    Repo::open(repo)?.conflicted_files(revision)
}

/// Each path `tree` leaves conflicted, repository-internal and whole, in the
/// order the tree lists them. A conflict the store cannot read is an error,
/// never a clean path.
fn conflicted_paths(tree: &MergedTree) -> Result<Vec<String>, JjError> {
    let mut files = Vec::new();
    let mut conflicts = tree.conflicts();
    while let Some((file, value)) = next_stream_item(conflicts.as_mut()) {
        value.map_err(|error| store_error(&error))?;
        files.push(file.as_internal_file_string().to_owned());
    }
    Ok(files)
}

#[cfg(test)]
#[path = "jj_placement_oracle_v2_tests.rs"]
mod placement_oracle_v2_tests;

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        reason = "a failed fixture setup or assertion is the test failure"
    )]

    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use super::{CommitId, JjError, fetch_all, fetch_pull_ref, fetch_retry_pause, ls_remote_args};
    use crate::config::test_support::{EnvironmentGuard, environment_lock};
    use crate::detect::landed::RebaseOutcome;
    use crate::ids::BranchName;

    const FAKE_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    /// A directory, the path of an empty checkout `repo` in it, and a guard
    /// that points `JJ_CONFIG` at a user configuration file in the directory
    /// until it drops.
    fn isolated_jj_checkout() -> (tempfile::TempDir, std::path::PathBuf, EnvironmentGuard) {
        let directory = tempfile::tempdir().expect("create jj fixture");
        let config = directory.path().join("jj.toml");
        fs::write(
            &config,
            "[user]\nname = 'Native fixture'\nemail = 'native@example.test'\n",
        )
        .expect("write isolated jj configuration");
        let environment = EnvironmentGuard::capture(&["JJ_CONFIG"]);
        environment.set("JJ_CONFIG", config.to_str().expect("config path"));
        let checkout = directory.path().join("repo");
        fs::create_dir(&checkout).expect("create checkout");
        (directory, checkout, environment)
    }

    fn workspace_forget_fixture() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        EnvironmentGuard,
    ) {
        let (directory, checkout, environment) = isolated_jj_checkout();
        let commands: &[&[&str]] = &[
            &["init", "-q", "--initial-branch=main"],
            &["config", "user.name", "Native fixture"],
            &["config", "user.email", "native@example.test"],
            &["config", "commit.gpgsign", "false"],
        ];
        for args in commands {
            graph_fixture_git(&checkout, args);
        }
        fs::write(checkout.join("seed.txt"), "kept source\n").expect("write source");
        graph_fixture_git(&checkout, &["add", "seed.txt"]);
        graph_fixture_git(&checkout, &["commit", "-qm", "seed"]);
        let initialized = std::process::Command::new("jj")
            .args(["git", "init", "--colocate"])
            .current_dir(&checkout)
            .output()
            .expect("initialize native jj");
        assert!(initialized.status.success(), "{initialized:?}");
        let destination = directory.path().join("old");
        super::add_workspace(&checkout, "guarded", &destination, "@-")
            .expect("create the registered workspace");
        (directory, checkout, destination, environment)
    }

    fn forget_heads(checkout: &Path) -> Vec<super::OperationId> {
        let loader = super::Repo::loader(checkout, super::Signing::Off).expect("native loader");
        super::block_on(loader.op_heads_store().get_op_heads()).expect("native heads")
    }

    #[test]
    fn guarded_forget_keeps_a_replaced_workspace() {
        let _lock = environment_lock();
        let (directory, checkout, destination, _environment) = workspace_forget_fixture();
        fs::remove_dir_all(&destination).expect("vanish A");
        let repo = super::Repo::open(&checkout).expect("read A");
        let expected = repo
            .prepare_workspace_forget(&crate::ids::WorkspaceName::new("guarded"), &destination)
            .expect("capture A");
        super::forget_workspace(&checkout, "guarded").expect("replace A's registration");
        let replacement = directory.path().join("live");
        super::add_workspace(&checkout, "guarded", &replacement, "@-").expect("create B");
        fs::write(replacement.join("keep.txt"), "live B work\n").expect("write B's work");
        let before = forget_heads(&checkout);
        let paths = fs::read(checkout.join(".jj/repo/workspace_store/index")).expect("path bytes");
        let refs = graph_fixture_git(&checkout, &["show-ref"]);
        assert_eq!(
            expected.forget().expect("conditional refusal"),
            super::WorkspaceForget::Changed
        );
        assert_eq!(forget_heads(&checkout), before);
        assert_eq!(
            fs::read(checkout.join(".jj/repo/workspace_store/index")).expect("retained path bytes"),
            paths
        );
        assert_eq!(graph_fixture_git(&checkout, &["show-ref"]), refs);
        assert_eq!(
            super::registered_workspace_path(&checkout, "guarded").expect("B registration"),
            Some(replacement.clone())
        );
        assert_eq!(
            fs::read_to_string(replacement.join("keep.txt")).expect("B work"),
            "live B work\n"
        );
        assert!(!destination.exists());
    }

    #[test]
    fn guarded_forget_checks_the_recorded_path_even_when_the_commit_is_unchanged() {
        use jj_lib::workspace_store::WorkspaceStore as _;

        let _lock = environment_lock();
        let (directory, checkout, destination, _environment) = workspace_forget_fixture();
        fs::write(destination.join("keep.txt"), "relocated work\n").expect("live files");
        let replacement = directory.path().join("moved");
        fs::rename(&destination, &replacement).expect("relocate the native workspace");
        let repo = super::Repo::open(&checkout).expect("read unchanged commit");
        let expected = repo
            .prepare_workspace_forget(&crate::ids::WorkspaceName::new("guarded"), &destination)
            .expect("capture the old recorded path");
        let store = super::SimpleWorkspaceStore::load(&checkout.join(".jj/repo/workspace_store"))
            .expect("path store");
        store
            .add(
                jj_lib::ref_name::WorkspaceName::new("guarded"),
                &replacement,
            )
            .expect("record the native relocation");
        let heads = forget_heads(&checkout);
        let paths = fs::read(checkout.join(".jj/repo/workspace_store/index")).expect("path bytes");
        assert_eq!(
            expected.forget().expect("path refusal"),
            super::WorkspaceForget::Changed
        );
        assert_eq!(forget_heads(&checkout), heads);
        assert_eq!(
            fs::read(checkout.join(".jj/repo/workspace_store/index")).expect("retained paths"),
            paths
        );
        assert_eq!(
            fs::read_to_string(replacement.join("keep.txt")).expect("kept work"),
            "relocated work\n"
        );
    }

    #[test]
    fn guarded_forget_keeps_a_destination_that_appeared_after_capture() {
        let _lock = environment_lock();
        let (_directory, checkout, destination, _environment) = workspace_forget_fixture();
        fs::remove_dir_all(&destination).expect("vanish A");
        let repo = super::Repo::open(&checkout).expect("read A");
        let expected = repo
            .prepare_workspace_forget(&crate::ids::WorkspaceName::new("guarded"), &destination)
            .expect("capture A");
        fs::create_dir(&destination).expect("race a live occupant");
        fs::write(destination.join("keep.txt"), "raced work\n").expect("raced files");
        let heads = forget_heads(&checkout);
        let paths = fs::read(checkout.join(".jj/repo/workspace_store/index")).expect("path bytes");
        assert_eq!(
            expected.forget().expect("occupant refusal"),
            super::WorkspaceForget::Changed
        );
        assert_eq!(forget_heads(&checkout), heads);
        assert_eq!(
            fs::read(checkout.join(".jj/repo/workspace_store/index")).expect("retained paths"),
            paths
        );
        assert_eq!(
            fs::read_to_string(destination.join("keep.txt")).expect("kept work"),
            "raced work\n"
        );
    }

    #[test]
    fn guarded_forget_checks_the_workspace_git_head() {
        let _lock = environment_lock();
        let (_directory, checkout, destination, _environment) = workspace_forget_fixture();
        fs::remove_dir_all(&destination).expect("vanish A");
        let repo = super::Repo::open(&checkout).expect("read A");
        let expected = repo
            .prepare_workspace_forget(&crate::ids::WorkspaceName::new("guarded"), &destination)
            .expect("capture A");
        let name = jj_lib::ref_name::WorkspaceName::new("guarded");
        let changed = repo
            .repo
            .view()
            .get_wc_commit_id(name)
            .expect("working copy")
            .clone();
        assert_ne!(
            repo.repo.view().git_head(name),
            &super::RefTarget::normal(changed.clone())
        );
        let mut transaction = repo.repo.start_transaction();
        transaction
            .repo_mut()
            .set_git_head_target(name, super::RefTarget::normal(changed));
        super::block_on(transaction.commit("native Git-head change"))
            .expect("change native Git head");
        let heads = forget_heads(&checkout);
        assert_eq!(
            expected.forget().expect("Git-head refusal"),
            super::WorkspaceForget::Changed
        );
        assert_eq!(forget_heads(&checkout), heads);
        assert_eq!(
            super::registered_workspace_path(&checkout, "guarded").expect("retained registration"),
            Some(destination)
        );
    }

    #[test]
    fn a_workspace_path_read_through_a_relative_checkout_is_where_jj_made_it() {
        // jj-lib roots the path it recorded at the repository directory; a
        // second join doubled a relative checkout's prefix. The child runs in
        // the fixture's directory and names the checkout `repo`, so no test
        // changes the current directory of this process.
        // KNIVES_TEST_*: the only names tests/common/isolation.rs keeps.
        const CHILD: &str = "KNIVES_TEST_RELATIVE_CHECKOUT_CHILD";
        if let Some(directory) = std::env::var_os(CHILD) {
            let directory = std::path::PathBuf::from(directory);
            let found = super::registered_workspace_path(Path::new("repo"), "guarded")
                .expect("read the registration")
                .expect("registered");
            assert_eq!(
                super::lexically_normal(&directory.join(found)),
                directory.join("old")
            );
            fs::write(directory.join("checked"), "").expect("mark the check");
            return;
        }
        let _lock = environment_lock();
        let (directory, _checkout, _destination, _environment) = workspace_forget_fixture();
        let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "jj::tests::a_workspace_path_read_through_a_relative_checkout_is_where_jj_made_it",
                "--nocapture",
            ])
            .env(CHILD, directory.path())
            .current_dir(directory.path())
            .status()
            .expect("run the child");
        assert!(status.success());
        // A child that matched no test also exits 0.
        assert!(directory.path().join("checked").is_file());
    }

    #[test]
    fn guarded_forget_removes_only_the_unchanged_missing_workspace() {
        let _lock = environment_lock();
        let (_directory, checkout, destination, _environment) = workspace_forget_fixture();
        fs::remove_dir_all(&destination).expect("vanish A");
        let repo = super::Repo::open(&checkout).expect("read A");
        let expected = repo
            .prepare_workspace_forget(&crate::ids::WorkspaceName::new("guarded"), &destination)
            .expect("capture A");
        let paths = fs::read(checkout.join(".jj/repo/workspace_store/index")).expect("path bytes");
        let refs = graph_fixture_git(&checkout, &["show-ref"]);
        assert_eq!(
            expected.forget().expect("guarded forget"),
            super::WorkspaceForget::Forgotten
        );
        assert_eq!(
            super::registered_workspace_path(&checkout, "guarded")
                .expect("read removed registration"),
            None
        );
        assert_eq!(
            fs::read(checkout.join(".jj/repo/workspace_store/index"))
                .expect("retained path record"),
            paths
        );
        assert_eq!(graph_fixture_git(&checkout, &["show-ref"]), refs);
        assert!(!destination.exists());
    }

    #[test]
    fn guarded_forget_refuses_multiple_operation_heads_without_resolving_them() {
        let _lock = environment_lock();
        let (_directory, checkout, destination, _environment) = workspace_forget_fixture();
        fs::remove_dir_all(&destination).expect("vanish A");
        let repo = super::Repo::open(&checkout).expect("read A");
        let expected = repo
            .prepare_workspace_forget(&crate::ids::WorkspaceName::new("guarded"), &destination)
            .expect("capture A");
        let first = super::block_on(repo.repo.start_transaction().write("first native head"))
            .expect("first unpublished operation")
            .leave_unpublished();
        let second = super::block_on(repo.repo.start_transaction().write("second native head"))
            .expect("second unpublished operation")
            .leave_unpublished();
        let loader = repo.repo.loader();
        let heads = loader.op_heads_store();
        super::block_on(heads.update_op_heads(&[repo.repo.op_id().clone()], first.op_id()))
            .expect("publish first head");
        super::block_on(heads.update_op_heads(&[repo.repo.op_id().clone()], second.op_id()))
            .expect("publish divergent second head");
        let mut before = forget_heads(&checkout);
        before.sort();
        assert_eq!(before.len(), 2);
        let paths = fs::read(checkout.join(".jj/repo/workspace_store/index")).expect("path bytes");
        assert_eq!(
            expected.forget().expect("multiple-head refusal"),
            super::WorkspaceForget::Changed
        );
        let mut after = forget_heads(&checkout);
        after.sort();
        assert_eq!(after, before);
        assert_eq!(
            fs::read(checkout.join(".jj/repo/workspace_store/index")).expect("retained paths"),
            paths
        );
    }

    fn graph_fixture_git(directory: &Path, args: &[&str]) -> String {
        fixture_command("git", directory, args)
    }

    /// What `program args` prints in `directory`, trimmed, where it succeeds.
    fn fixture_command(program: &str, directory: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new(program)
            .args(args)
            .current_dir(directory)
            .output()
            .unwrap_or_else(|error| panic!("run {program} {args:?}: {error}"));
        assert!(output.status.success(), "{program} {args:?}: {output:?}");
        String::from_utf8(output.stdout)
            .expect("UTF-8 output")
            .trim()
            .to_owned()
    }

    /// Whether the cut-only proof carries `held` ([`super::placement::prove`]).
    fn proves(
        files: (&[u8], &[u8], &[u8], &[u8]),
        inputs: super::placement::StepInputs<'_>,
        origins_certified: bool,
    ) -> bool {
        super::placement::prove(files, inputs, origins_certified).is_ok()
    }

    #[test]
    fn the_cut_proof_names_two_placements_whose_files_differ() {
        // Two members insert `x` and `y` between the same lines. Once `x` is
        // in, `y` fits on either side of it, so one member order already
        // gives two files, and the cut holds one of them.
        let baseline = b"a\nb\n";
        let adopted = b"a\nb\nfix\n";
        let steps = [
            (baseline.to_vec(), b"a\nx\nb\n".to_vec()),
            (baseline.to_vec(), b"a\ny\nb\n".to_vec()),
        ];
        let refusal = super::placement::prove(
            (baseline, adopted, adopted, b"a\nx\ny\nb\nfix\n"),
            (&steps, &[0, 0]),
            true,
        );
        let Err(super::placement::Refusal::Differ(difference)) = refusal else {
            panic!("{refusal:?}");
        };
        assert_eq!(difference.line, 2, "{difference:?}");
        assert_eq!(difference.held.as_deref(), Some("x\n"), "{difference:?}");
        assert_eq!(difference.placed.as_deref(), Some("y\n"), "{difference:?}");
        assert_eq!(difference.order, [0, 1], "{difference:?}");
        assert_eq!(difference.matched, Some(vec![0, 1]), "{difference:?}");
        // Both placements are found, so the proof stops there.
        assert!(!difference.exhaustive, "{difference:?}");
    }

    #[test]
    fn the_cut_proof_names_two_positions_of_one_member_deletion() {
        // The member deletes one of two equal lines, and the fix sits between
        // them, so the deletion's two positions give different files.
        let baseline = b"a\nx\nx\nb\n";
        let adopted = b"a\nx\nfix\nx\nb\n";
        let members = [(baseline.to_vec(), b"a\nx\nb\n".to_vec())];
        let refusal = super::placement::prove(
            (baseline, adopted, adopted, b"a\nfix\nx\nb\n"),
            (&members, &[0]),
            true,
        );
        let Err(super::placement::Refusal::Differ(difference)) = refusal else {
            panic!("{refusal:?}");
        };
        assert_eq!(difference.order, [0], "{difference:?}");
        assert_eq!(difference.matched, Some(vec![0]), "{difference:?}");
        assert_ne!(difference.placed, difference.held, "{difference:?}");
    }

    #[test]
    fn the_cut_proof_names_no_placement_that_gives_the_cut() {
        // One member, one placement, and the cut adds a line neither side has.
        let baseline = b"a\nb\nc\nd\n";
        let adopted = b"a\nfix\nb\nc\nd\n";
        let members = [(baseline.to_vec(), b"a\nc\nd\n".to_vec())];
        let refusal = super::placement::prove(
            (baseline, adopted, adopted, b"a\nfix\nc\nforeign\nd\n"),
            (&members, &[0]),
            true,
        );
        let Err(super::placement::Refusal::Differ(difference)) = refusal else {
            panic!("{refusal:?}");
        };
        assert_eq!(difference.line, 4, "{difference:?}");
        assert_eq!(difference.placed.as_deref(), Some("d\n"), "{difference:?}");
        assert_eq!(
            difference.held.as_deref(),
            Some("foreign\n"),
            "{difference:?}"
        );
        assert_eq!(difference.matched, None, "{difference:?}");
        assert!(difference.exhaustive, "{difference:?}");
    }

    #[test]
    fn the_cut_proof_does_not_claim_no_placement_after_a_conflict_ends_it() {
        // The member adds `m0` after the second of three `x` lines. One
        // placement of it differs from the cut, and another branch of the
        // proof conflicts and ends it before it reaches one that gives the cut.
        let baseline = b"x\nx\nx\n";
        let adopted = b"x\nx\nfix\n";
        let members = [(baseline.to_vec(), b"x\nx\nm0\n".to_vec())];
        let refusal = super::placement::prove(
            (baseline, adopted, adopted, b"x\nfix\nm0\n"),
            (&members, &[0]),
            true,
        );
        let Err(super::placement::Refusal::Differ(difference)) = refusal else {
            panic!("{refusal:?}");
        };
        assert_eq!(difference.matched, None, "{difference:?}");
        assert!(!difference.exhaustive, "{difference:?}");
    }

    #[test]
    fn the_cut_proof_reports_a_conflict_where_no_placement_completes() {
        // Each member deletes the other's context line.
        let baseline = b"a\nb\nc\nd\n";
        let adopted = b"a\nfix\nb\nc\nd\n";
        let members = [
            (baseline.to_vec(), b"a\nc\nd\n".to_vec()),
            (baseline.to_vec(), b"a\nb\nd\n".to_vec()),
        ];
        assert_eq!(
            super::placement::prove(
                (baseline, adopted, adopted, b"a\nfix\nd\n"),
                (&members, &[0, 0]),
                true,
            ),
            Err(super::placement::Refusal::Conflict)
        );
    }

    #[test]
    fn the_cut_proof_reports_its_line_bound() {
        let mut baseline = Vec::new();
        for line in 0..2049 {
            baseline.extend_from_slice(format!("line {line}\n").as_bytes());
        }
        let mut adopted = b"fix\n".to_vec();
        adopted.extend_from_slice(&baseline);
        let mut held = adopted.clone();
        held.extend_from_slice(b"member\n");
        let mut tip = baseline.clone();
        tip.extend_from_slice(b"member\n");
        let members = [(baseline.clone(), tip)];
        assert_eq!(
            super::placement::prove(
                (&baseline, &adopted, &adopted, &held),
                (&members, &[0]),
                true,
            ),
            Err(super::placement::Refusal::Bound(
                super::PlacementLimit::Lines
            ))
        );
    }

    #[test]
    fn the_cut_proof_reports_its_step_bound() {
        // The member keeps 7 of 15 equal lines: C(15, 7) = 6,435 alignments,
        // more than the proof's 4,096 steps.
        let baseline = b"x\n".repeat(15);
        let mut adopted = baseline.clone();
        adopted.extend_from_slice(b"fix\n");
        let mut held = b"x\n".repeat(7);
        held.extend_from_slice(b"fix\n");
        let members = [(baseline.clone(), b"x\n".repeat(7))];
        assert_eq!(
            super::placement::prove(
                (&baseline, &adopted, &adopted, &held),
                (&members, &[0]),
                true,
            ),
            Err(super::placement::Refusal::Bound(
                super::PlacementLimit::Steps
            ))
        );
    }

    /// A colocated repository whose `notes.txt` holds `same` at `base`, keeps
    /// it on a linear path and through a merge, then changes it and puts it
    /// back: the directory, and the commits `[base, linear, merge, changed,
    /// restored]`.
    fn origin_graph_fixture() -> (tempfile::TempDir, [String; 5]) {
        let directory = tempfile::tempdir().expect("create repository");
        let git = |args: &[&str]| graph_fixture_git(directory.path(), args);
        let write = |file: &str, text: &str| {
            fs::write(directory.path().join(file), text).expect("write fixture file");
            git(&["add", file]);
        };
        git(&["init", "-q", "--initial-branch=main"]);
        git(&["config", "user.name", "Proof"]);
        git(&["config", "user.email", "proof@example.test"]);
        git(&["config", "commit.gpgsign", "false"]);
        write("notes.txt", "same\n");
        git(&["commit", "-qm", "baseline"]);
        let base = git(&["rev-parse", "HEAD"]);
        git(&["branch", "side", &base]);
        write("main.txt", "main\n");
        git(&["commit", "-qm", "unchanged file on main"]);
        let linear = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "side"]);
        write("side.txt", "side\n");
        git(&["commit", "-qm", "unchanged file on side"]);
        git(&["checkout", "-q", "main"]);
        git(&["merge", "-q", "--no-ff", "side", "-m", "unchanged merge"]);
        let merge = git(&["rev-parse", "HEAD"]);
        write("notes.txt", "changed\n");
        git(&["commit", "-qm", "change file"]);
        let changed = git(&["rev-parse", "HEAD"]);
        write("notes.txt", "same\n");
        git(&["commit", "-qm", "restore equal bytes"]);
        let restored = git(&["rev-parse", "HEAD"]);
        let init = std::process::Command::new("jj")
            .args(["git", "init", "--colocate"])
            .current_dir(directory.path())
            .output()
            .expect("initialize jj");
        assert!(init.status.success(), "{init:?}");
        (directory, [base, linear, merge, changed, restored])
    }

    #[test]
    fn fix_starts_reads_each_side_of_an_unsimplified_conflict_with_its_own_terms_bit() {
        use jj_lib::repo::Repo as _;
        const BASE: &str = "1\n2\nc\n4\n5\n6\n7\n8\n";
        const KEPT: &str = "1\n2\nx\n4\n5\n6\n7\n8\n";
        let _lock = environment_lock();
        let directory = tempfile::tempdir().expect("create repository");
        let git = |args: &[&str]| graph_fixture_git(directory.path(), args);
        let write = |text: &str| {
            fs::write(directory.path().join("notes.txt"), text).expect("write fixture file");
            git(&["add", "notes.txt"]);
        };
        git(&["init", "-q", "--initial-branch=main"]);
        git(&["config", "user.name", "Proof"]);
        git(&["config", "user.email", "proof@example.test"]);
        git(&["config", "commit.gpgsign", "false"]);
        write(BASE);
        git(&["commit", "-qm", "C"]);
        let c = git(&["rev-parse", "HEAD"]);
        write(KEPT);
        git(&["commit", "-qm", "P"]);
        let p = git(&["rev-parse", "HEAD"]);
        let init = std::process::Command::new("jj")
            .args(["git", "init", "--colocate"])
            .current_dir(directory.path())
            .output()
            .expect("initialize jj");
        assert!(init.status.success(), "{init:?}");
        let repo = super::Repo::open(directory.path()).expect("open repository");
        let path = super::internal_path("notes.txt").expect("file path");
        let term = |commit: &str| {
            super::path_value_at(&repo.commit(commit).expect("read commit").tree(), path)
                .expect("read value")
                .as_resolved()
                .cloned()
                .expect("one value")
        };
        let (x0, xp) = (term(&c), term(&p));
        // Given: the conflict an octopus merge of R (which leaves the file),
        // Q (which deletes it) and P (which changes it) can store: adds x0,
        // no file and xP, removes x0 twice. jj drops the cancelling x0 pair
        // and materializes it as no file and xP over x0.
        let stored = super::Merge::from_vec(vec![x0.clone(), x0.clone(), None, x0, xp]);
        let tip = super::own_lines::Value::File {
            executable: false,
            content: KEPT.as_bytes().to_vec(),
        };

        let starts =
            super::fix_starts(repo.repo.store(), path, &tip, &stored).expect("read fix starts");

        // Then: P's side is the adopt's file, so no start; the side with no
        // file is read as the base, C, so the fix's change is `c` to `x`
        // alone and no other line is the fix's.
        assert_eq!(
            starts,
            [super::own_lines::Value::File {
                executable: false,
                content: BASE.as_bytes().to_vec(),
            }]
        );
    }

    /// A member change named `member` whose base is `source`, where it is
    /// one commit.
    fn origin_change(source: Option<&str>) -> super::FileChange<'static> {
        super::FileChange {
            name: "member",
            commit: super::CommitId::new("member"),
            member: 0,
            built_on: Vec::new(),
            base: None,
            base_commit: source.map(|id| super::JjCommitId::try_from_hex(id).expect("commit id")),
            at_tip: super::Merge::resolved(None),
        }
    }

    #[test]
    fn member_origin_certificate_checks_every_commit_path_not_equal_blobs() {
        let _lock = environment_lock();
        let (directory, [base, linear, merge, changed, restored]) = origin_graph_fixture();
        let repo = super::Repo::open(directory.path()).expect("open repository");
        let path = super::internal_path("notes.txt").expect("file path");
        let original_value = super::path_value_at(&repo.commit(&base).expect("base").tree(), path)
            .expect("read base value");
        let restored_value =
            super::path_value_at(&repo.commit(&restored).expect("restored").tree(), path)
                .expect("read restored value");
        assert_eq!(
            original_value, restored_value,
            "the negative control has equal file bytes"
        );
        let change = origin_change;
        let gap = |baseline: &str, source: Option<&str>| {
            repo.member_origin_gap(
                super::ResolutionBaseline::Written(&CommitId::new(baseline)),
                &[change(source)],
                path,
            )
            .expect("read origin graph")
            .map(|origin| {
                assert_eq!(origin.member, "member");
                assert_eq!(origin.base, source.map(CommitId::new));
                origin.gap
            })
        };
        let id = |commit: &str| CommitId::new(commit);
        let root = "0".repeat(40);
        assert_eq!(
            gap(&base, Some(&base)),
            None,
            "the same commit is certified"
        );
        assert_eq!(
            gap(&base, Some(&linear)),
            None,
            "an unchanged linear path is certified"
        );
        assert_eq!(
            gap(&base, Some(&merge)),
            None,
            "both unchanged merge paths are certified"
        );
        assert_eq!(
            gap(&base, Some(&restored)),
            Some(super::OriginGap::PathChanges {
                baseline: id(&base),
                at: id(&changed),
            }),
            "changed and restored bytes are not certified, at the change"
        );
        assert_eq!(
            gap(&base, Some(&changed)),
            Some(super::OriginGap::FileDiffers {
                baseline: id(&base),
            }),
            "a base holding another file is not certified"
        );
        assert_eq!(
            gap(&restored, Some(&base)),
            Some(super::OriginGap::NotFromBaseline {
                baseline: id(&restored),
                at: id(&root),
            }),
            "a non-ancestor is not certified, at the root it reaches"
        );
        assert_eq!(
            gap(&base, None),
            Some(super::OriginGap::NoBaseCommit),
            "multiple or unread base heads are not certified"
        );
    }

    #[test]
    fn member_origin_certificate_names_a_baseline_no_commit_holds() {
        let _lock = environment_lock();
        let (directory, [base, _, _, _, restored]) = origin_graph_fixture();
        let repo = super::Repo::open(directory.path()).expect("open repository");
        let path = super::internal_path("notes.txt").expect("file path");
        let synthetic = |baseline: super::ResolutionBaseline<'_>| {
            repo.member_origin_gap(baseline, &[origin_change(Some(&base))], path)
                .expect("read synthetic baseline")
        };
        let unproven = |gap| super::UnprovenOrigin {
            member: "member".to_owned(),
            base: Some(CommitId::new(&base)),
            gap,
        };
        assert_eq!(
            synthetic(super::ResolutionBaseline::Automerge(&[])),
            Some(unproven(super::OriginGap::Automerge)),
            "an automerge baseline is refused"
        );
        let write = CommitId::new(&restored);
        assert_eq!(
            synthetic(super::ResolutionBaseline::Rebuilt {
                write: &write,
                composed: &[],
                members: &[],
            }),
            Some(unproven(super::OriginGap::Rebuilt {
                write: CommitId::new(&restored)
            })),
            "a rebuilt write is refused, and named"
        );
    }

    #[test]
    fn adjacency_reader_refuses_different_results_in_two_member_orders() {
        let baseline = b"a\nb\n";
        let adopted = b"a\nb\nfix\n";
        let steps = [
            (baseline.to_vec(), b"a\nx\nb\n".to_vec()),
            (baseline.to_vec(), b"a\ny\nb\n".to_vec()),
        ];
        for held in [b"a\nx\ny\nb\nfix\n".as_slice(), b"a\ny\nx\nb\nfix\n"] {
            assert!(!proves(
                (baseline, adopted, adopted, held),
                (&steps, &[0, 0]),
                true,
            ));
        }
    }

    #[test]
    fn adjacency_reader_refuses_two_changes_to_the_same_line() {
        let baseline = b"a\nbase\n";
        let adopted = b"a\nours\n";
        let steps = [(baseline.to_vec(), b"a\ntheirs\n".to_vec())];
        assert!(!proves(
            (baseline, adopted, adopted, b"a\ntheirs\n"),
            (&steps, &[0]),
            true,
        ));
    }

    #[test]
    fn adjacency_reader_refuses_adjacent_replacements_without_an_insertion() {
        let baseline = b"a\nb\n";
        let adopted = b"A\nb\n";
        let steps = [(baseline.to_vec(), b"a\nB\n".to_vec())];
        assert!(!proves(
            (baseline, adopted, adopted, b"A\nB\n"),
            (&steps, &[0]),
            true,
        ));
    }

    #[test]
    fn adjacency_reader_refuses_an_insertion_with_an_internal_second_embedding() {
        let baseline = b"x\ny\n";
        let adopted = b"x\nx\ny\n";
        let members = [(baseline.to_vec(), b"z\n".to_vec())];
        assert!(!proves(
            (baseline, adopted, adopted, b"x\nz\n"),
            (&members, &[0]),
            true,
        ));
    }

    #[test]
    fn adjacency_reader_refuses_an_ambiguous_duplicate_block_outside_the_conflict() {
        let baseline = b"a\nx\nb\ns0\ns1\nanchor\nend\n";
        let adopted = b"a\nx\nb\na\nx\nb\ns0\ns1\nfix\nanchor\nend\n";
        let members = [(baseline.to_vec(), b"a\ny\nb\ns0\ns1\nend\n".to_vec())];
        for held in [
            b"a\ny\nb\na\nx\nb\ns0\ns1\nfix\nend\n".as_slice(),
            b"a\nx\nb\na\ny\nb\ns0\ns1\nfix\nend\n".as_slice(),
        ] {
            assert!(!proves(
                (baseline, adopted, adopted, held),
                (&members, &[0]),
                true,
            ));
        }
    }

    #[test]
    fn adjacency_reader_refuses_a_deletion_next_to_a_replacement_without_insertion() {
        let baseline = b"a\nb\n";
        let adopted = b"a\nB\n";
        let members = [(baseline.to_vec(), b"b\n".to_vec())];
        assert!(!proves(
            (baseline, adopted, adopted, b"B\n"),
            (&members, &[0]),
            true,
        ));
    }

    #[test]
    fn adjacency_reader_carries_a_moved_line_also_present_elsewhere() {
        let baseline = b"top\nanchor\ns1\ns2\n[archive]\nfix\n";
        let adopted = b"top\nfix\nanchor\ns1\ns2\n[archive]\nfix\n";
        let members = [
            (baseline.to_vec(), b"top\ns1\ns2\n[archive]\nfix\n".to_vec()),
            (
                baseline.to_vec(),
                b"top\nanchor\ns1\ns2\n[archive]\narchived-fix\n".to_vec(),
            ),
        ];
        let check = |held: &[u8]| {
            proves(
                (baseline, adopted, adopted, held),
                (&members, &[0, 0]),
                true,
            )
        };
        assert!(check(b"top\nfix\ns1\ns2\n[archive]\narchived-fix\n"));
        assert!(!check(b"top\ns1\ns2\n[archive]\narchived-fix\n"));
        assert!(!check(
            b"top\nfix\ns1\ns2\n[archive]\narchived-fix\nforeign\n"
        ));
    }

    #[test]
    fn adjacency_reader_carries_a_reference_that_refines_the_fix() {
        let baseline = b"old\ns0\ns1\nanchor\ns2\n";
        let adopted = b"new\ns0\ns1\nfix\nanchor\ns2\n";
        let reference = b"newer\ns0\ns1\nfix\nanchor\ns2\n";
        let members = [(baseline.to_vec(), b"old\ns0\ns1\ns2\n".to_vec())];
        let check =
            |held: &[u8]| proves((baseline, adopted, reference, held), (&members, &[0]), true);
        assert!(check(b"newer\ns0\ns1\nfix\ns2\n"));
        assert!(!check(b"new\ns0\ns1\nfix\ns2\n"));
        assert!(!check(b"newer\ns0\ns1\ns2\n"));
    }

    #[test]
    fn adjacency_reader_carries_a_hand_fix_that_deletes_a_line() {
        let baseline = b"a\nobsolete\nspare\nanchor\nz\n";
        let adopted = b"a\nspare\nfix\nanchor\nz\n";
        let members = [(baseline.to_vec(), b"a\nobsolete\nspare\nz\n".to_vec())];
        let check =
            |held: &[u8]| proves((baseline, adopted, adopted, held), (&members, &[0]), true);
        assert!(check(b"a\nspare\nfix\nz\n"));
        assert!(!check(b"a\nobsolete\nspare\nfix\nz\n"));
        assert!(!check(b"a\nspare\nz\n"));
        assert!(!check(b"a\nspare\nfix\nz\nforeign\n"));
    }

    #[test]
    fn adjacency_reader_refuses_a_stacked_member_without_proven_origins() {
        let baseline = b"head\nanchor\ns0\ns1\nend\n";
        let adopted = b"head\nfix\nanchor\ns0\ns1\nend\n";
        let lower = b"head\ns0\ns1\nx\nend\n";
        let upper = b"head\ns0\ns1\ny\nend\n";
        let members = [
            (baseline.to_vec(), lower.to_vec()),
            (lower.to_vec(), upper.to_vec()),
        ];
        let check = |held: &[u8]| {
            proves(
                (baseline, adopted, adopted, held),
                (&members, &[0, 1]),
                false,
            )
        };
        assert!(!check(b"head\nfix\ns0\ns1\ny\nend\n"));
        assert!(!check(b"head\ns0\ns1\ny\nend\n"));
        assert!(!check(b"head\nfix\ns0\ns1\ny\nend\nforeign\n"));
    }

    #[test]
    fn adjacency_reader_refuses_a_stacked_reversion_of_the_original_fix() {
        let baseline = b"old\ns0\ns1\nanchor\nend\n";
        let adopted = b"new\ns0\ns1\nfix\nanchor\nend\n";
        let lower = b"new\ns0\ns1\nend\n";
        let upper = b"old\ns0\ns1\nend\n";
        let members = [
            (baseline.to_vec(), lower.to_vec()),
            (lower.to_vec(), upper.to_vec()),
        ];
        assert!(!proves(
            (baseline, adopted, adopted, b"old\ns0\ns1\nfix\nend\n"),
            (&members, &[0, 1]),
            true,
        ));
    }

    #[test]
    fn adjacency_reader_refuses_an_order_without_proven_origins() {
        let baseline = b"a\n";
        let adopted = b"fix\na\n";
        let steps = [(baseline.to_vec(), b"b\n".to_vec())];
        assert!(!proves(
            (baseline, adopted, adopted, b"fix\nb\n"),
            (&steps, &[0]),
            false,
        ));
    }

    #[test]
    fn adjacency_reader_refuses_ambiguous_insertion_placement() {
        let baseline = b"x\n";
        let adopted = b"x\nx\n";
        let steps = [(baseline.to_vec(), b"y\n".to_vec())];
        for held in [b"x\ny\n".as_slice(), b"y\nx\n"] {
            assert!(!proves(
                (baseline, adopted, adopted, held),
                (&steps, &[0]),
                true,
            ));
        }
    }

    #[test]
    fn adjacency_reader_does_not_join_unterminated_lines() {
        let baseline = b"old\n";
        let adopted = b"old\nadded\n";
        let steps = [(baseline.to_vec(), b"new".to_vec())];
        assert!(!proves(
            (baseline, adopted, adopted, b"newadded\n"),
            (&steps, &[0]),
            true,
        ));
    }

    #[test]
    fn adjacent_member_deletions_that_remove_each_others_context_remain_undecided() {
        let baseline = b"a\nb\nc\nd\n";
        let adopted = b"a\nfix\nb\nc\nd\n";
        let members = [
            (baseline.to_vec(), b"a\nc\nd\n".to_vec()),
            (baseline.to_vec(), b"a\nb\nd\n".to_vec()),
        ];
        let check = |held: &[u8]| {
            proves(
                (baseline, adopted, adopted, held),
                (&members, &[0, 0]),
                true,
            )
        };
        assert!(!check(b"a\nfix\nd\n"));
        assert!(!check(b"a\nd\n"));
        assert!(!check(b"a\nfix\nforeign\nd\n"));
    }

    #[test]
    fn independent_deletions_away_from_the_insertion_remain_undecided() {
        let baseline = b"a\nb\nc\nd\n";
        let adopted = b"fix\na\nb\nc\nd\n";
        let members = [
            (baseline.to_vec(), b"a\nc\nd\n".to_vec()),
            (baseline.to_vec(), b"a\nb\nd\n".to_vec()),
        ];
        assert!(!proves(
            (baseline, adopted, adopted, b"fix\na\nd\n"),
            (&members, &[0, 0]),
            true,
        ));
    }

    #[test]
    fn repeated_lines_leave_the_deletion_position_undecided() {
        let baseline = b"a\nx\nx\nb\n";
        let adopted = b"a\nx\nfix\nx\nb\n";
        let members = [(baseline.to_vec(), b"a\nx\nb\n".to_vec())];
        for held in [b"a\nfix\nx\nb\n".as_slice(), b"a\nx\nfix\nb\n"] {
            assert!(!proves(
                (baseline, adopted, adopted, held),
                (&members, &[0]),
                true
            ));
        }
    }

    #[test]
    fn a_member_cannot_delete_a_line_added_by_the_fix() {
        let baseline = b"a\nb\nc\nd\n";
        let adopted = b"a\nfix\nb\nc\nd\n";
        let members = [(adopted.to_vec(), baseline.to_vec())];
        assert!(!proves(
            (baseline, adopted, adopted, baseline),
            (&members, &[0]),
            true
        ));
    }

    #[test]
    fn a_member_change_cannot_be_omitted_from_the_result() {
        let baseline = b"a\nb\nc\nd\n";
        let adopted = b"a\nfix\nb\nc\nd\n";
        let deletion = (baseline.to_vec(), b"a\nc\nd\n".to_vec());
        let insertion = (baseline.to_vec(), b"a\nforeign\nb\nc\nd\n".to_vec());
        let replacement = (baseline.to_vec(), b"a\nforeign\nc\nd\n".to_vec());
        assert!(!proves(
            (baseline, adopted, adopted, b"a\nfix\nc\nd\n"),
            (&[deletion, insertion], &[0, 0]),
            true
        ));
        assert!(!proves(
            (baseline, adopted, adopted, b"a\nfix\nc\nd\n"),
            (&[replacement], &[0]),
            true
        ));
    }

    #[test]
    fn the_unique_resolution_reader_refuses_binary_but_reads_text() {
        let _lock = environment_lock();
        let directory = tempfile::tempdir().expect("create repository directory");
        let init = std::process::Command::new("jj")
            .args(["git", "init", "--colocate"])
            .current_dir(directory.path())
            .output()
            .expect("initialize jj repository");
        assert!(init.status.success(), "{init:?}");
        std::fs::write(directory.path().join("text"), b"same\n").expect("write text");
        std::fs::write(directory.path().join("binary"), b"\0same\n").expect("write binary");
        let snapshot = std::process::Command::new("jj")
            .args(["log", "--no-graph", "-r", "@", "-T", "commit_id"])
            .current_dir(directory.path())
            .output()
            .expect("snapshot fixture");
        assert!(snapshot.status.success(), "{snapshot:?}");
        let id = String::from_utf8(snapshot.stdout).expect("UTF-8 commit id");
        let repo = super::Repo::open(directory.path()).expect("open fixture");
        let tree = repo.commit(id.trim()).expect("read fixture commit").tree();
        let text = super::internal_path("text").expect("text path");
        let binary = super::internal_path("binary").expect("binary path");
        let text_value = super::path_value_at(&tree, text).expect("text value");
        let binary_value = super::path_value_at(&tree, binary).expect("binary value");
        assert_eq!(
            super::resolved_text_file(&repo, text, &text_value).expect("read text"),
            Some((false, b"same\n".to_vec()))
        );
        assert_eq!(
            super::resolved_text_file(&repo, binary, &binary_value).expect("read binary"),
            None
        );
    }

    #[test]
    fn a_cached_baseline_avoids_rebuilding_it_during_the_loss_read() {
        let _lock = environment_lock();
        let directory = tempfile::tempdir().expect("create repository directory");
        let init = std::process::Command::new("jj")
            .args(["git", "init", "--colocate"])
            .current_dir(directory.path())
            .output()
            .expect("initialize jj repository");
        assert!(init.status.success(), "{init:?}");
        let repo = super::Repo::open(directory.path()).expect("open fixture");
        let path = super::internal_path("absent").expect("fixture path");
        let held = super::Merge::resolved(None);
        let steps = [super::Diff::new(held.clone(), held.clone())];
        let after = [0];
        let adopt = CommitId::new("0000000000000000000000000000000000000000");
        let absent = CommitId::new("ffffffffffffffffffffffffffffffffffffffff");
        let baseline = super::ResolutionBaseline::Written(&absent);
        let mut walk = super::OrderWalk {
            repo: &repo,
            path,
            steps: &steps,
            after: &after,
            memo: super::HashMap::new(),
        };
        assert!(walk.fix_undone(&held, (&adopt, baseline, None)).is_err());
        assert!(
            !walk
                .fix_undone(&held, (&adopt, baseline, Some(&held)))
                .expect("use cached baseline")
        );
    }

    #[test]
    fn immutable_root_past_the_argument_limit() {
        use jj_lib::object_id::ObjectId as _;
        let _lock = environment_lock();

        let directory = tempfile::tempdir().expect("create repository directory");
        let output = std::process::Command::new("jj")
            .args(["git", "init", "--colocate"])
            .current_dir(directory.path())
            .output()
            .expect("initialize jj repository");
        assert!(output.status.success(), "{output:?}");
        let repo = super::Repo::open(directory.path()).expect("open repository");
        let root = super::JjCommitId::try_from_hex("0000000000000000000000000000000000000000")
            .expect("root commit id");
        let small = repo
            .immutable_root(std::slice::from_ref(&root), None)
            .expect("small immutable root query");
        assert!(small.is_some(), "the root is immutable");
        let roots = vec![root; 3_300];
        assert!(roots.iter().map(|id| id.hex().len() + 3).sum::<usize>() > 131_072);
        assert_eq!(
            repo.immutable_root(&roots, None)
                .expect("large immutable root query"),
            small
        );
    }

    #[test]
    fn immutable_root_checks_distinct_roots_beyond_the_argument_limit() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        use jj_lib::object_id::ObjectId as _;

        let _lock = environment_lock();
        let directory = tempfile::tempdir().expect("create repository directory");
        let init = Command::new("jj")
            .args(["git", "init", "--colocate"])
            .current_dir(directory.path())
            .output()
            .expect("initialize jj repository");
        assert!(init.status.success(), "{init:?}");
        let mut import = Command::new("git")
            .arg("--git-dir")
            .arg(directory.path().join(".git"))
            .args(["fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start git fast-import");
        {
            let mut input = std::io::BufWriter::new(import.stdin.take().expect("import stdin"));
            for index in 0..3_300 {
                let message = format!("root {index}");
                writeln!(
                    input,
                    "commit refs/heads/fixture-{index}\ncommitter Lab <lab@example.test> 1 +0000\ndata {}\n{message}\n",
                    message.len()
                )
                .expect("write fixture commit");
            }
        }
        let imported = import.wait_with_output().expect("finish git fast-import");
        assert!(imported.status.success(), "{imported:?}");
        let import = Command::new("jj")
            .args(["git", "import"])
            .current_dir(directory.path())
            .output()
            .expect("import bookmarks");
        assert!(import.status.success(), "{import:?}");
        let listing = Command::new("jj")
            .args([
                "--color=never",
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "--limit",
                "4000",
                "-r",
                "bookmarks()",
                "-T",
                "commit_id ++ \"\\n\"",
            ])
            .current_dir(directory.path())
            .output()
            .expect("list fixture commits");
        assert!(listing.status.success(), "{listing:?}");
        let mut roots: Vec<_> = String::from_utf8(listing.stdout)
            .expect("UTF-8 commit ids")
            .lines()
            .map(|line| super::JjCommitId::try_from_hex(line).expect("commit id"))
            .collect();
        assert_eq!(roots.len(), 3_300);
        assert!(roots.iter().map(|id| id.hex().len() + 3).sum::<usize>() > 131_072);
        let repo = super::Repo::open(directory.path()).expect("open repository");
        assert_eq!(
            repo.immutable_root(&roots, Some("none()"))
                .expect("mutable roots"),
            None
        );
        roots.push(
            super::JjCommitId::try_from_hex("0000000000000000000000000000000000000000")
                .expect("root commit id"),
        );
        assert_eq!(
            repo.immutable_root(&roots, Some("none()"))
                .expect("immutable final root"),
            Some(CommitId::new("0000000000000000000000000000000000000000"))
        );
    }

    /// [`isolated_jj_checkout`] with a jj repository in the checkout.
    fn resolution_fixture() -> (tempfile::TempDir, std::path::PathBuf, EnvironmentGuard) {
        let (directory, checkout, environment) = isolated_jj_checkout();
        fixture_command("jj", &checkout, &["git", "init"]);
        (directory, checkout, environment)
    }

    /// [`resolution_fixture`] with a commit `base`, a `trunk` on it that adds
    /// `shared.txt`, and a branch `feat` on `base` of one commit for each of
    /// `commits`, which writes that file with that content.
    fn replay_fixture(
        commits: &[(&str, &str)],
    ) -> (tempfile::TempDir, std::path::PathBuf, EnvironmentGuard) {
        let (directory, checkout, environment) = resolution_fixture();
        let jj = |args: &[&str]| fixture_command("jj", &checkout, args);
        fs::write(checkout.join("base.txt"), "base\n").expect("write the base");
        jj(&["describe", "-m", "base"]);
        jj(&["bookmark", "create", "base", "-r", "@"]);
        jj(&["new", "base", "-m", "trunk"]);
        fs::write(checkout.join("shared.txt"), "upstream\n").expect("write the trunk");
        jj(&["bookmark", "create", "trunk", "-r", "@"]);
        for (index, (file, content)) in commits.iter().enumerate() {
            if index == 0 {
                jj(&["new", "base", "-m", file]);
            } else {
                jj(&["new", "-m", file]);
            }
            fs::write(checkout.join(file), content).expect("write a branch commit");
        }
        jj(&["bookmark", "create", "feat", "-r", "@"]);
        jj(&["new"]);
        (directory, checkout, environment)
    }

    /// The replay of `feat` onto `trunk` in the checkout `replay_fixture` made.
    fn replay_of_feat(checkout: &Path) -> super::Replay {
        let repo = super::Repo::open(checkout).expect("open the fixture");
        let scratch = repo
            .scratch()
            .expect("read the fixture with a scratch store");
        super::probe_revision(&scratch, "trunk", "feat", "trunk").expect("replay the branch")
    }

    #[test]
    fn a_replay_stops_at_the_first_commit_that_conflicts() {
        // Replaying a commit onto a conflicted parent carries the parent's
        // conflict forward with this commit's change added to it, so down a
        // long branch whose first replay conflicts the unresolved conflict can
        // grow, and the later replays then cost far more than the first: on a
        // 1,328-commit branch forked 31,332 commits behind the trunk, a
        // `knives status` that replayed the whole range was still running
        // when it was killed at 900 s. The first conflict already decides the
        // verdict. Given: a twelve-commit branch that writes its own version
        // of the trunk's file in every commit
        let contents: Vec<String> = (0..12).map(|index| format!("ours {index}\n")).collect();
        let commits: Vec<(&str, &str)> = contents
            .iter()
            .map(|content| ("shared.txt", content.as_str()))
            .collect();
        let (_directory, checkout, _environment) = replay_fixture(&commits);

        // When: it is replayed onto the trunk
        let replay = replay_of_feat(&checkout);

        // Then: it conflicts, and only the commit that conflicted was replayed
        assert_eq!(replay.outcome, RebaseOutcome::Conflicted);
        assert_eq!(
            replay.replayed, 1,
            "the replay went past the first conflict"
        );
    }

    #[test]
    fn a_replay_that_conflicts_after_clean_commits_stops_there() {
        // Given: a branch whose first two commits replay clean onto the trunk,
        // whose third conflicts with it, and which has a fourth
        let (_directory, checkout, _environment) = replay_fixture(&[
            ("first.txt", "first\n"),
            ("second.txt", "second\n"),
            ("shared.txt", "ours\n"),
            ("fourth.txt", "fourth\n"),
        ]);

        // When: it is replayed onto the trunk
        let replay = replay_of_feat(&checkout);

        // Then: the third commit decides it, and the replay stopped there
        assert_eq!(replay.outcome, RebaseOutcome::Conflicted);
        assert_eq!(replay.replayed, 3, "the replay went past the conflict");
    }

    #[test]
    fn a_probe_of_a_reading_replays_onto_the_trunk_that_reading_read() {
        // A status report reads the trunk once and keys each cached verdict
        // by that trunk commit. Given: a branch, read; then, in later
        // operations, a trunk that gains the branch's content, and two
        // operations made on one head, as two processes make them at once
        let (_directory, checkout, _environment) = replay_fixture(&[("feature.txt", "feature\n")]);
        let jj = |args: &[&str]| fixture_command("jj", &checkout, args);
        let reading = super::Repo::open(&checkout).expect("read the fixture");
        jj(&["new", "trunk", "-m", "landed"]);
        fs::write(checkout.join("feature.txt"), "feature\n").expect("land the feature");
        jj(&["bookmark", "set", "trunk", "-r", "@"]);
        jj(&["new"]);
        let feat = BranchName::new("feat");
        assert_eq!(
            super::probe_landed(&checkout, &feat, "trunk").expect("probe at the head"),
            RebaseOutcome::Empty,
            "fixture: at the head the branch has landed"
        );
        let head = jj(&[
            "--ignore-working-copy",
            "op",
            "log",
            "--no-graph",
            "-n",
            "1",
            "-T",
            "id",
        ]);
        jj(&[
            "--ignore-working-copy",
            "bookmark",
            "create",
            "one",
            "-r",
            "trunk",
        ]);
        jj(&[
            "--ignore-working-copy",
            "--at-operation",
            &head,
            "bookmark",
            "create",
            "two",
            "-r",
            "trunk",
        ]);
        let heads = checkout.join(".jj/repo/op_heads/heads");
        let count = || fs::read_dir(&heads).expect("list the op heads").count();
        assert_eq!(count(), 2, "fixture: two operation heads");

        // When: the branch is probed through the earlier reading
        let outcome = reading
            .probe_landed(&feat, "trunk")
            .expect("probe the reading");

        // Then: it replays onto the trunk that reading read, and merges none
        // of the operations made since
        assert_eq!(outcome, RebaseOutcome::CleanNonEmpty);
        assert_eq!(count(), 2, "the probe merged the operation heads");
    }

    /// The commit id of the working-copy commit in `checkout`.
    fn working_copy_id(checkout: &Path) -> String {
        fixture_command(
            "jj",
            checkout,
            &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
        )
    }

    /// What jj-lib's symbol resolver reads `symbol` as in `repo`.
    fn resolver_reading(
        repo: &super::Repo,
        symbol: &str,
    ) -> Result<super::JjCommitId, super::RevsetResolutionError> {
        let extensions: [Box<dyn super::SymbolResolverExtension>; 0] = [];
        let resolver = super::SymbolResolver::new(repo.repo.as_ref(), &extensions);
        super::block_on(resolver.resolve_symbol(repo.repo.as_ref(), symbol))
    }

    /// Sets each local bookmark of `bookmarks` in the repository at
    /// `checkout`, in one operation.
    fn set_bookmarks(
        checkout: &Path,
        bookmarks: impl IntoIterator<Item = (String, super::RefTarget)>,
    ) {
        let repo = super::Repo::open(checkout).expect("open fixture");
        let mut transaction = repo.repo.start_transaction();
        for (name, target) in bookmarks {
            transaction
                .repo_mut()
                .set_local_bookmark_target(super::JjRefName::new(&name), target);
        }
        super::block_on(transaction.commit("knives test: set bookmarks"))
            .expect("write the bookmarks");
    }

    /// A history for [`super::Repo::change_ids_between`]: `base`, then `a`
    /// and `b` on it, a side commit `c` on `base`, `merge` of `b` and `c`,
    /// and `elsewhere` on the root, the working copy, outside every range.
    struct ChangeRanges {
        checkout: std::path::PathBuf,
        base: String,
        a: String,
        b: String,
        c: String,
        merge: String,
        elsewhere: String,
        _environment: EnvironmentGuard,
        _directory: tempfile::TempDir,
    }

    fn change_ranges_fixture() -> ChangeRanges {
        let (directory, checkout, environment) = resolution_fixture();
        let jj = |args: &[&str]| fixture_command("jj", &checkout, args);
        jj(&["describe", "-m", "base"]);
        let base = working_copy_id(&checkout);
        jj(&["new", "-m", "a"]);
        let a = working_copy_id(&checkout);
        jj(&["new", "-m", "b"]);
        let b = working_copy_id(&checkout);
        jj(&["new", &base, "-m", "c"]);
        let c = working_copy_id(&checkout);
        jj(&["new", &b, &c, "-m", "merge"]);
        let merge = working_copy_id(&checkout);
        jj(&["new", "root()", "-m", "elsewhere"]);
        let elsewhere = working_copy_id(&checkout);
        ChangeRanges {
            checkout,
            base,
            a,
            b,
            c,
            merge,
            elsewhere,
            _environment: environment,
            _directory: directory,
        }
    }

    /// The change ids jj lists for the revset `revset` in `checkout`.
    fn listed_change_ids(
        checkout: &Path,
        revset: &str,
    ) -> std::collections::BTreeSet<crate::ids::ChangeId> {
        fixture_command(
            "jj",
            checkout,
            &[
                "log",
                "--no-graph",
                "-r",
                revset,
                "-T",
                r#"change_id ++ "\n""#,
            ],
        )
        .lines()
        .map(crate::ids::ChangeId::new)
        .collect()
    }

    #[test]
    fn the_change_ids_between_two_commits_are_those_jj_lists_for_the_range() {
        let _lock = environment_lock();
        let fixture = change_ranges_fixture();
        let ChangeRanges {
            checkout,
            base,
            b,
            c,
            merge,
            elsewhere,
            ..
        } = &fixture;
        let repo = super::Repo::open(checkout).expect("open fixture");
        for (from, to) in [
            (base, merge),
            (b, merge),
            (c, merge),
            (merge, merge),
            (merge, base),
            (elsewhere, merge),
            (base, elsewhere),
        ] {
            let listed = listed_change_ids(checkout, &format!("{from}..{to}"));
            let read = repo
                .change_ids_between(&CommitId::new(from.as_str()), &CommitId::new(to.as_str()))
                .expect("change ids between");
            assert_eq!(read, listed, "{from}..{to}");
        }
        assert_eq!(
            listed_change_ids(checkout, &format!("{base}..{merge}")).len(),
            4,
            "a, b, c and the merge"
        );
    }

    #[test]
    fn the_change_ids_between_two_commits_are_read_without_their_commits() {
        // The index holds every commit's change id. With the git object of
        // `a`, inside `base..merge`, gone, reading `a` fails, and the range's
        // change ids still read: they came from the index.
        let _lock = environment_lock();
        let fixture = change_ranges_fixture();
        let ChangeRanges {
            checkout,
            base,
            a,
            merge,
            ..
        } = &fixture;
        let listed = listed_change_ids(checkout, &format!("{base}..{merge}"));
        let store = checkout.join(".jj/repo/store");
        let git_target = fs::read_to_string(store.join("git_target")).expect("read git_target");
        let objects = store.join(git_target.trim()).join("objects");
        fs::remove_file(objects.join(&a[..2]).join(&a[2..])).expect("remove a's git object");
        let repo = super::Repo::open(checkout).expect("open fixture");
        assert!(
            repo.commit_ids_between(
                &[CommitId::new(base.as_str())],
                &CommitId::new(merge.as_str())
            )
            .is_err(),
            "the walk over base..merge still read {a}"
        );
        assert_eq!(
            repo.change_ids_between(
                &CommitId::new(base.as_str()),
                &CommitId::new(merge.as_str())
            )
            .expect("change ids between"),
            listed
        );
    }

    #[test]
    fn a_range_across_a_shallow_boundary_holds_what_the_commit_walk_reaches() {
        // jj indexed `base`, `a` and `b` while the history was whole. A
        // `git fetch --depth=2` of `b` then makes `a` a shallow root: jj-lib
        // reads `a` with the root commit as its only parent, while the index
        // keeps `base` as `a`'s parent and `base`'s object stays. The walk
        // over the commits stops at `a`; the range must stop there too.
        use jj_lib::repo::Repo as _;

        let _lock = environment_lock();
        let fixture = change_ranges_fixture();
        let ChangeRanges {
            checkout,
            base,
            a,
            b,
            elsewhere,
            ..
        } = &fixture;
        let (from, to) = (CommitId::new(elsewhere.as_str()), CommitId::new(b.as_str()));
        let whole = super::Repo::open(checkout).expect("open whole history");
        let below = whole.change_id_of(base).expect("change id of base");
        let complete = whole.change_ids_between(&from, &to).expect("whole range");
        assert!(
            complete.len() == 3 && complete.contains(&below),
            "base, a and b: {complete:?}"
        );
        drop(whole);

        fetch_two_deep(checkout, b);
        fixture_command(
            "git",
            checkout,
            &["cat-file", "-e", &format!("{base}^{{commit}}")],
        );

        let shallow = super::Repo::open(checkout).expect("open shallow history");
        let boundary = shallow.commit(a).expect("read a");
        assert_eq!(
            boundary.parent_ids(),
            [shallow.repo.store().root_commit_id().clone()],
            "jj-lib must read a as a shallow root, or this test proves nothing"
        );
        let start = shallow
            .commit(elsewhere)
            .expect("read elsewhere")
            .id()
            .clone();
        let walked: std::collections::BTreeSet<_> = shallow
            .commits_between(&[start], &to)
            .expect("walk the commits")
            .iter()
            .map(|commit| crate::ids::ChangeId::new(commit.change_id().to_string()))
            .collect();
        assert!(
            walked.len() == 2 && !walked.contains(&below),
            "a and b: {walked:?}"
        );
        assert_eq!(
            shallow
                .change_ids_between(&from, &to)
                .expect("shallow range"),
            walked
        );
    }

    #[test]
    fn a_range_with_a_concealed_endpoint_fails_and_a_concealed_interior_commit_counts() {
        let _lock = environment_lock();
        let fixture = change_ranges_fixture();
        let ChangeRanges {
            checkout,
            base,
            a,
            merge,
            ..
        } = &fixture;
        let (from, to) = (CommitId::new(base.as_str()), CommitId::new(merge.as_str()));
        let listed = listed_change_ids(checkout, &format!("{base}..{merge}"));
        assert_eq!(listed.len(), 4, "a, b, c and the merge");
        for concealed in [&from, &to] {
            let reading = super::Repo::open(checkout)
                .expect("open fixture")
                .concealing(concealed)
                .expect("conceal an endpoint");
            match reading.change_ids_between(&from, &to) {
                Err(JjError::Revision { revision, detail }) => {
                    assert_eq!(revision, concealed.as_str());
                    assert_eq!(
                        detail,
                        "this reading takes it for a commit the repository does not hold"
                    );
                }
                other => panic!("concealed endpoint {concealed} gave {other:?}"),
            }
        }
        let reading = super::Repo::open(checkout)
            .expect("open fixture")
            .concealing(&CommitId::new(a.as_str()))
            .expect("conceal an interior commit");
        assert_eq!(
            reading
                .change_ids_between(&from, &to)
                .expect("range around a concealed interior commit"),
            listed
        );
    }

    /// The change ids of `from..to` as the walk over the commits reads them:
    /// through the parents jj-lib's git backend gives each commit.
    fn walked_change_ids(
        repo: &super::Repo,
        from: &CommitId,
        to: &CommitId,
    ) -> std::collections::BTreeSet<crate::ids::ChangeId> {
        let start = repo
            .commit(from.as_str())
            .expect("read the range's base")
            .id()
            .clone();
        repo.commits_between(&[start], to)
            .expect("walk the commits")
            .iter()
            .map(|commit| crate::ids::ChangeId::new(commit.change_id().to_string()))
            .collect()
    }

    /// Fetches `tip` two commits deep from a new bare repository beside
    /// `checkout`, so that git lists `tip`'s parent as a shallow root.
    /// Returns the bare repository's path, to fetch from again.
    fn fetch_two_deep(checkout: &Path, tip: &str) -> String {
        let remote = checkout.with_file_name("shallow-source.git");
        let remote = remote.to_str().expect("UTF-8 remote path").to_owned();
        fixture_command("git", checkout, &["init", "--bare", &remote]);
        fixture_command(
            "git",
            checkout,
            &["push", &remote, &format!("{tip}:refs/heads/tip")],
        );
        fixture_command(
            "git",
            checkout,
            &["fetch", "--depth=2", "--no-tags", &remote, "refs/heads/tip"],
        );
        assert_eq!(
            fixture_command("git", checkout, &["rev-parse", "--is-shallow-repository"]),
            "true"
        );
        remote
    }

    #[test]
    fn a_range_through_a_replace_ref_holds_what_the_commit_walk_reaches() {
        // jj indexed `base`, `a` and `b`. `git replace a elsewhere` then makes
        // jj-lib read `a` with `elsewhere`'s parents, the root commit alone,
        // while the index keeps `base` as `a`'s parent. The walk over the
        // commits reaches `b` and `a` only; the range must hold the same.
        let _lock = environment_lock();
        let fixture = change_ranges_fixture();
        let ChangeRanges {
            checkout,
            base,
            a,
            b,
            elsewhere,
            ..
        } = &fixture;
        let (from, to) = (CommitId::new(elsewhere.as_str()), CommitId::new(b.as_str()));
        let whole = super::Repo::open(checkout).expect("open before the replace ref");
        let below = whole.change_id_of(base).expect("change id of base");
        let complete = whole.change_ids_between(&from, &to).expect("whole range");
        assert!(
            complete.len() == 3 && complete.contains(&below),
            "base, a and b: {complete:?}"
        );
        drop(whole);

        fixture_command("git", checkout, &["replace", a, elsewhere]);
        assert_eq!(
            fixture_command("git", checkout, &["rev-parse", "--is-shallow-repository"]),
            "false"
        );
        let replaced = super::Repo::open(checkout).expect("open with the replace ref");
        assert_eq!(
            replaced.commit(a).expect("read a").parent_ids(),
            replaced
                .commit(elsewhere)
                .expect("read elsewhere")
                .parent_ids(),
            "jj-lib must read a with the replacement's parents, or this test proves nothing"
        );
        let walked = walked_change_ids(&replaced, &from, &to);
        assert!(
            walked.len() == 2 && !walked.contains(&below),
            "a and b: {walked:?}"
        );
        assert_eq!(
            replaced
                .change_ids_between(&from, &to)
                .expect("range through the replace ref"),
            walked
        );
    }

    #[test]
    fn a_range_read_after_git_deepens_the_history_holds_what_the_open_reading_walks() {
        // jj-lib's git backend reads git's shallow roots once and keeps them.
        // With `a` a shallow root when this reading opened, a later
        // `git fetch --unshallow` changes git's list and not the reading's:
        // the reading's walk still stops at `a`, and so must its range. A
        // reading opened after the fetch reads the whole history in both.
        use jj_lib::repo::Repo as _;

        let _lock = environment_lock();
        let fixture = change_ranges_fixture();
        let ChangeRanges {
            checkout,
            base,
            a,
            b,
            elsewhere,
            ..
        } = &fixture;
        let (from, to) = (CommitId::new(elsewhere.as_str()), CommitId::new(b.as_str()));
        let remote = fetch_two_deep(checkout, b);
        let held = super::Repo::open(checkout).expect("open the shallow history");
        let below = held.change_id_of(base).expect("change id of base");
        assert_eq!(
            held.commit(a).expect("read a").parent_ids(),
            [held.repo.store().root_commit_id().clone()],
            "jj-lib must read a as a shallow root, or this test proves nothing"
        );

        fixture_command(
            "git",
            checkout,
            &[
                "fetch",
                "--unshallow",
                "--no-tags",
                &remote,
                "refs/heads/tip",
            ],
        );
        assert_eq!(
            fixture_command("git", checkout, &["rev-parse", "--is-shallow-repository"]),
            "false"
        );
        let walked = walked_change_ids(&held, &from, &to);
        assert!(
            walked.len() == 2 && !walked.contains(&below),
            "a and b: {walked:?}"
        );
        assert_eq!(
            held.change_ids_between(&from, &to)
                .expect("range in the held reading"),
            walked
        );
        let reopened = super::Repo::open(checkout).expect("open the whole history");
        let whole = walked_change_ids(&reopened, &from, &to);
        assert!(
            whole.len() == 3 && whole.contains(&below),
            "base, a and b: {whole:?}"
        );
        assert_eq!(
            reopened
                .change_ids_between(&from, &to)
                .expect("range in the new reading"),
            whole
        );
    }

    #[test]
    fn a_range_read_after_git_shortens_the_history_holds_what_the_open_reading_walks() {
        // The other way round: this reading opened on the whole history, and
        // then, before it read a commit, a `git fetch --depth=2` made `a` a
        // shallow root. Whichever list of shallow roots the reading's backend
        // took, the reading's range must hold what its walk reaches.
        let _lock = environment_lock();
        let fixture = change_ranges_fixture();
        let ChangeRanges {
            checkout,
            b,
            elsewhere,
            ..
        } = &fixture;
        let (from, to) = (CommitId::new(elsewhere.as_str()), CommitId::new(b.as_str()));
        let held = super::Repo::open(checkout).expect("open the whole history");

        fetch_two_deep(checkout, b);
        let walked = walked_change_ids(&held, &from, &to);
        assert_eq!(
            held.change_ids_between(&from, &to)
                .expect("range in the held reading"),
            walked
        );
    }

    /// Whether `repo`'s index holds `ancestor` as an ancestor of `descendant`.
    fn index_is_ancestor(repo: &super::Repo, ancestor: &str, descendant: &str) -> bool {
        use jj_lib::repo::Repo as _;

        let id = |hex: &str| super::JjCommitId::try_from_hex(hex).expect("hex commit id");
        super::block_on(
            repo.repo
                .index()
                .is_ancestor(&id(ancestor), &id(descendant)),
        )
        .expect("read the index's ancestry")
    }

    #[test]
    fn a_range_with_replace_refs_turned_off_holds_what_the_commit_walk_reaches() {
        // jj indexes `x`, a git commit on `b`, and `y` on `x` while `git
        // replace --graft x c` is in effect, so the index records `x` on `c`.
        // With replace refs then turned off for this process, by git's config
        // or by its environment, jj-lib reads `x` on `b` again, while the
        // graft's ref stays and the index keeps `x` on `c`. The walk over the
        // commits reaches `y` and `x` only; the range must hold the same.
        let _lock = environment_lock();
        let mut differ = Vec::new();
        for off in ["core.useReplaceRefs=false", "GIT_NO_REPLACE_OBJECTS=1"] {
            let fixture = change_ranges_fixture();
            let ChangeRanges {
                checkout,
                base,
                b,
                c,
                elsewhere,
                ..
            } = &fixture;
            let git = |args: &[&str]| {
                let identity = ["-c", "user.name=knives tests"];
                let email = ["-c", "user.email=tests@example.invalid"];
                fixture_command("git", checkout, &[&identity[..], &email, args].concat())
            };
            let tree = git(&["show", "-s", "--format=%T", b]);
            let x = git(&["commit-tree", &tree, "-p", b, "-m", "x"]);
            let y = git(&["commit-tree", &tree, "-p", &x, "-m", "y"]);
            git(&["replace", "--graft", &x, c]);
            git(&["update-ref", "refs/heads/grafted", &y]);
            fixture_command("jj", checkout, &["git", "import"]);

            let environment = EnvironmentGuard::capture(&["GIT_NO_REPLACE_OBJECTS"]);
            if off == "GIT_NO_REPLACE_OBJECTS=1" {
                environment.set("GIT_NO_REPLACE_OBJECTS", "1");
            } else {
                git(&["config", "core.useReplaceRefs", "false"]);
            }
            assert_eq!(git(&["replace", "-l"]), x, "{off}: the graft's ref stays");
            let reading = super::Repo::open(checkout).expect("open with replace refs off");
            assert_eq!(
                reading.commit(&x).expect("read x").parent_ids(),
                [reading.commit(b).expect("read b").id().clone()],
                "{off}: jj-lib must read x on b, or this test proves nothing"
            );
            assert!(
                index_is_ancestor(&reading, c, &x) && !index_is_ancestor(&reading, b, &x),
                "{off}: the index must still hold x on c, or this test proves nothing"
            );
            for from in [base, elsewhere] {
                let (from, to) = (CommitId::new(from.as_str()), CommitId::new(y.as_str()));
                let walked = walked_change_ids(&reading, &from, &to);
                assert_eq!(
                    walked.len(),
                    2,
                    "{off}: {from}..{to} walks y and x: {walked:?}"
                );
                let range = reading
                    .change_ids_between(&from, &to)
                    .expect("range with replace refs off");
                if range != walked {
                    differ.push(format!(
                        "{off}: {from}..{to}: range {range:?}, walk {walked:?}"
                    ));
                }
            }
        }
        assert!(
            differ.is_empty(),
            "the range differs from the walk: {differ:#?}"
        );
    }

    #[test]
    fn a_hex_id_the_index_does_not_hold_fails_without_the_similar_name_search() {
        // Before it fails a symbol that names nothing, jj-lib's resolver
        // compares it with the view's tag and bookmark names for a "did you
        // mean" list. A fork's view holds some 620,000 ref names, and knives
        // keeps only the failure. The bookmark here is a name that list takes.
        let _lock = environment_lock();
        let (_directory, checkout, _environment) = resolution_fixture();
        let absent = "fedcba9876543210fedcba9876543210fedcba98";
        let near = format!("{absent}-near");
        fixture_command("jj", &checkout, &["bookmark", "create", &near, "-r", "@"]);
        let repo = super::Repo::open(&checkout).expect("open fixture");
        for symbol in [absent, &absent[..12]] {
            match resolver_reading(&repo, symbol) {
                Err(super::RevsetResolutionError::NoSuchRevision { candidates, .. }) => {
                    assert!(!candidates.is_empty(), "{symbol}: the search finds no name");
                }
                other => panic!("{symbol}: jj-lib reads {other:?}"),
            }
            match repo.symbol_id(symbol) {
                Err(super::RevsetResolutionError::NoSuchRevision { name, candidates }) => {
                    assert_eq!(name, symbol);
                    assert!(
                        candidates.is_empty(),
                        "{symbol} was compared with every ref name: {candidates:?}"
                    );
                }
                other => panic!("{symbol}: {other:?}"),
            }
            match repo.resolve_commit(symbol) {
                Err(JjError::Revision { revision, detail }) => {
                    assert_eq!(revision, symbol);
                    assert_eq!(detail, format!("Revision `{symbol}` doesn't exist"));
                }
                other => panic!("{symbol}: {other:?}"),
            }
        }
    }

    #[test]
    fn an_absent_hex_id_fails_in_a_time_the_ref_names_do_not_lengthen() {
        // The similar-name search takes time for each ref name and the index
        // lookup does not. Under 20,000 bookmarks an absent name that is not
        // hex still goes through the search, which shows the clock sees it;
        // an absent hex id must not, through the path every caller takes.
        let _lock = environment_lock();
        let (_directory, checkout, _environment) = resolution_fixture();
        let tip = super::JjCommitId::try_from_hex(working_copy_id(&checkout)).expect("hex id");
        set_bookmarks(
            &checkout,
            (0..20_000).map(|n| {
                (
                    format!("feature/bookmark-{n:05}"),
                    super::RefTarget::normal(tip.clone()),
                )
            }),
        );
        let repo = super::Repo::open(&checkout).expect("open fixture");
        let fastest = |symbol: &str| {
            (0..3)
                .map(|_| {
                    let started = std::time::Instant::now();
                    let failed = repo.resolve_commit(symbol);
                    let took = started.elapsed();
                    assert!(
                        matches!(failed, Err(JjError::Revision { .. })),
                        "{symbol}: {failed:?}"
                    );
                    took
                })
                .min()
                .expect("three lookups")
        };
        let searched = fastest("feature/bookmark-absent");
        for symbol in ["fedcba9876543210fedcba9876543210fedcba98", "fedcba987654"] {
            let indexed = fastest(symbol);
            assert!(
                indexed * 20 < searched,
                "{symbol} took {indexed:?}, an absent name {searched:?}"
            );
        }
    }

    /// The repository [`hex_names_fixture`] makes, and what it made there.
    struct HexNames {
        repo: super::Repo,
        /// Every visible commit id, the root's among them.
        ids: Vec<String>,
        /// Every visible change id.
        changes: Vec<String>,
        /// A commit the index holds that is not visible.
        hidden: String,
        /// A letter two commit ids start with.
        repeated: String,
        _environment: EnvironmentGuard,
        _directory: tempfile::TempDir,
    }

    /// Commits until two start with one letter, so that letter is an
    /// ambiguous prefix in lower and in upper case; a hidden commit; and
    /// refs each named by a prefix of one commit and pointing elsewhere, so
    /// the index alone reads each name as another commit: a bookmark on
    /// `ids[1]` named `ids[0][..7]`, a tag on `ids[0]` named `ids[1][..8]`,
    /// and a conflicted bookmark named `ids[2][..9]`.
    fn hex_names_fixture() -> HexNames {
        let (directory, checkout, environment) = resolution_fixture();
        // The first working-copy commit is abandoned, and so hidden, once
        // the working copy moves off it: the index still holds it.
        let hidden = working_copy_id(&checkout);
        let mut letters = std::collections::HashSet::new();
        let mut repeated = None;
        for n in 0..64 {
            fixture_command("jj", &checkout, &["new", "root()", "-m", &format!("c{n}")]);
            let first = working_copy_id(&checkout)[..1].to_owned();
            if first.chars().all(|digit| digit.is_ascii_alphabetic())
                && !letters.insert(first.clone())
            {
                repeated = Some(first);
                break;
            }
        }
        let repeated = repeated.expect("two of 64 commits start with one letter");
        let listed = fixture_command(
            "jj",
            &checkout,
            &[
                "log",
                "--no-graph",
                "-r",
                "all()",
                "-T",
                r#"commit_id ++ " " ++ change_id ++ "\n""#,
            ],
        );
        let (ids, changes): (Vec<String>, Vec<String>) = listed
            .lines()
            .map(|line| {
                let (id, change) = line.split_once(' ').expect("commit and change id");
                (id.to_owned(), change.to_owned())
            })
            .unzip();
        assert!(!ids.contains(&hidden), "{hidden} is visible");
        let (a, b, c) = (&ids[0], &ids[1], &ids[2]);
        fixture_command("jj", &checkout, &["bookmark", "create", &a[..7], "-r", b]);
        fixture_command("jj", &checkout, &["tag", "set", &b[..8], "-r", a]);
        fixture_command("jj", &checkout, &["bookmark", "create", "main", "-r", a]);
        let id = |hex: &str| super::JjCommitId::try_from_hex(hex).expect("hex commit id");
        set_bookmarks(
            &checkout,
            [(
                c[..9].to_owned(),
                super::RefTarget::from_legacy_form([], [id(a), id(b)]),
            )],
        );
        HexNames {
            repo: super::Repo::open(&checkout).expect("open fixture"),
            ids,
            changes,
            hidden,
            repeated,
            _environment: environment,
            _directory: directory,
        }
    }

    #[test]
    fn a_hex_revision_resolves_as_jj_lib_resolves_it() {
        let _lock = environment_lock();
        let fixture = hex_names_fixture();
        let HexNames {
            repo,
            ids,
            changes,
            hidden,
            repeated,
            ..
        } = fixture;
        let (a, b, c) = (&ids[0], &ids[1], &ids[2]);
        assert_eq!(
            repo.resolve_commit(&a[..7]).expect("bookmark"),
            CommitId::new(b.as_str())
        );
        assert_eq!(
            repo.resolve_commit(&b[..8]).expect("tag"),
            CommitId::new(a.as_str())
        );
        match repo.resolve_commit(&c[..9]) {
            Err(JjError::Revision { detail, .. }) => {
                assert_eq!(detail, format!("Name `{}` is conflicted", &c[..9]));
            }
            other => panic!("{}: {other:?}", &c[..9]),
        }

        let absent = "fedcba9876543210fedcba9876543210fedcba98";
        let mut symbols = vec![
            String::new(),
            "main".to_owned(),
            a[..7].to_owned(),
            b[..8].to_owned(),
            c[..9].to_owned(),
            absent.to_owned(),
            absent[..12].to_owned(),
            absent.to_uppercase(),
            absent[..12].to_uppercase(),
            format!("{a}0"),
        ];
        for commit in ids.iter().chain([&hidden]) {
            symbols.extend([
                commit.clone(),
                commit[..7].to_owned(),
                commit.to_uppercase(),
            ]);
        }
        symbols.extend(changes);
        let digits = "0123456789abcdef";
        for first in digits.chars() {
            let one = first.to_string();
            symbols.extend([one.to_uppercase(), one]);
            for second in digits.chars() {
                let two = format!("{first}{second}");
                symbols.extend([two.to_uppercase(), two]);
            }
        }
        assert!(symbols.contains(&repeated.to_uppercase()));
        let (mut ambiguous_upper_case, mut absent_symbols) = (0, 0);
        for symbol in &symbols {
            let expected = resolver_reading(&repo, symbol);
            match &expected {
                Err(super::RevsetResolutionError::AmbiguousCommitIdPrefix(_))
                    if symbol.chars().any(|digit| digit.is_ascii_uppercase()) =>
                {
                    ambiguous_upper_case += 1;
                }
                Err(super::RevsetResolutionError::NoSuchRevision { .. }) => absent_symbols += 1,
                _ => {}
            }
            assert_eq!(
                repo.symbol_id(symbol).map_err(|error| error.to_string()),
                expected.map_err(|error| error.to_string()),
                "{symbol:?}"
            );
        }
        assert!(
            ambiguous_upper_case > 0,
            "no upper-case symbol is ambiguous"
        );
        assert!(absent_symbols > 0, "every symbol names a commit");

        // A hidden commit the index holds resolves, and the commit a reading
        // conceals does not, by its full id or a prefix.
        let held = CommitId::new(hidden.as_str());
        assert_eq!(repo.resolve_commit(&hidden).expect("hidden commit"), held);
        let concealing = repo.concealing(&held).expect("conceal the hidden commit");
        for symbol in [hidden.as_str(), &hidden[..12]] {
            match concealing.resolve_commit(symbol) {
                Err(JjError::Revision { detail, .. }) => assert_eq!(
                    detail,
                    "this reading takes it for a commit the repository does not hold"
                ),
                other => panic!("{symbol}: {other:?}"),
            }
        }
    }

    /// Run one fetch through its normal command layer with fake `git` and `jj`
    /// binaries. Each fetch invocation fails with `stderr`, suffixed with
    /// ` (attempt N)` so the last error is told from earlier ones, until
    /// `successful_attempt`; other commands answer just enough for the caller's
    /// post-fetch work. The environment lock makes PATH replacement safe while
    /// spawns resolve them.
    fn fetch_against_fake_programs<T>(
        stderr: &str,
        successful_attempt: u8,
        fetch: impl FnOnce(&Path) -> T,
    ) -> (T, u8) {
        let _lock = environment_lock();
        let directory = tempfile::tempdir().expect("create fake command directory");
        let bin = directory.path().join("bin");
        fs::create_dir(&bin).expect("create fake command bin");
        let counter = directory.path().join("fetch-attempts");
        let complaint = directory.path().join("fetch-stderr");
        fs::write(&complaint, stderr).expect("write fake fetch stderr");
        let script = format!(
            r#"#!/bin/sh
case " $* " in
    *" fetch "*)
        attempts="$(cat "$KNIVES_FETCH_RETRY_COUNTER" 2>/dev/null || printf 0)"
        attempts=$((attempts + 1))
        printf '%s\n' "$attempts" > "$KNIVES_FETCH_RETRY_COUNTER"
        if [ "$attempts" -lt {successful_attempt} ]; then
            printf '%s (attempt %s)\n' "$(cat "$KNIVES_FETCH_RETRY_COMPLAINT")" "$attempts" >&2
            exit 1
        fi
        ;;
    *" log "*)
        printf '%s\n' '{FAKE_COMMIT}'
        ;;
esac
"#,
        );
        for program in ["git", "jj"] {
            let path = bin.join(program);
            fs::write(&path, &script).expect("write fake command");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                .expect("make fake command executable");
        }

        let environment = EnvironmentGuard::capture(&[
            "PATH",
            "KNIVES_FETCH_RETRY_COUNTER",
            "KNIVES_FETCH_RETRY_COMPLAINT",
        ]);
        environment.set(
            "PATH",
            &format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").expect("read PATH")
            ),
        );
        environment.set(
            "KNIVES_FETCH_RETRY_COUNTER",
            counter.to_str().expect("counter path is UTF-8"),
        );
        environment.set(
            "KNIVES_FETCH_RETRY_COMPLAINT",
            complaint.to_str().expect("complaint path is UTF-8"),
        );

        let result = fetch(directory.path());
        let attempts = fs::read_to_string(counter)
            .expect("read fake fetch invocation count")
            .trim()
            .parse()
            .expect("fetch invocation count is an integer");
        (result, attempts)
    }

    /// [`fetch_all`] of a checkout that declares no publish remote, so only
    /// its fetch of every remote runs ([`super::fetch_remotes`]).
    fn fetch_all_against_fake_jj(
        stderr: &str,
        successful_attempt: u8,
    ) -> (Result<Vec<String>, JjError>, u8) {
        fetch_against_fake_programs(stderr, successful_attempt, |_| {
            fetch_all(Path::new("/not/a/repository"), None)
        })
    }

    fn fetch_pull_ref_against_fake_git(
        stderr: &str,
        successful_attempt: u8,
    ) -> (Result<CommitId, JjError>, u8) {
        fetch_against_fake_programs(stderr, successful_attempt, |repo| {
            let store = repo.join(".jj/repo/store");
            fs::create_dir_all(&store).expect("create fake jj store");
            fs::write(store.join("git_target"), "../../../.git").expect("write fake git target");
            fetch_pull_ref(repo, "https://example.invalid/acme/tool.git", 42)
        })
    }

    /// The three race spellings, and git's real message for a ref directory it
    /// may not write: no race, but `cannot lock ref`, so it is retried too.
    const RACES: [&str; 4] = [
        "Error: Failed to update refs: refs/remotes/upstream/main",
        "fatal: cannot lock ref 'refs/remotes/upstream/main': is at abc but expected def",
        "fatal: Unable to create '/repo/refs/remotes/upstream/main.lock': File exists",
        "error: cannot lock ref 'refs/remotes/origin/main': Unable to create \
         '/repo/refs/remotes/origin/main.lock': Permission denied",
    ];

    /// An unrelated failure, and an `Unable to create` lock message without
    /// `File exists` or `cannot lock ref`, which the matcher must not count.
    const NON_RACES: [&str; 2] = [
        "fatal: authentication failed",
        "fatal: Unable to create '/repo/refs/remotes/upstream/main.lock': Permission denied",
    ];

    fn command_stderr(error: JjError, program: &str) -> String {
        match error {
            JjError::Command {
                program: failed,
                status,
                stderr,
            } => {
                assert_eq!(failed, program);
                assert_eq!(status, "exit status: 1");
                stderr
            }
            other => panic!("expected a command error, got {other:?}"),
        }
    }

    #[test]
    fn fetch_all_retries_each_ref_update_race_spelling() {
        for stderr in RACES {
            let (result, attempts) = fetch_all_against_fake_jj(stderr, 5);

            result.expect("retryable ref-update race succeeds on the last attempt");
            assert_eq!(attempts, 5, "diagnostic was: {stderr}");
        }
    }

    #[test]
    fn fetch_all_returns_nonrace_errors_unchanged_without_retrying() {
        for stderr in NON_RACES {
            let (result, attempts) = fetch_all_against_fake_jj(stderr, u8::MAX);

            let error = result.expect_err("non-race fetch failure is returned");
            assert_eq!(attempts, 1, "diagnostic was: {stderr}");
            assert_eq!(command_stderr(error, "jj"), format!("{stderr} (attempt 1)"));
        }
    }

    #[test]
    fn fetch_all_returns_the_last_race_error_and_its_retry_count() {
        let (result, attempts) = fetch_all_against_fake_jj(RACES[0], u8::MAX);

        let error = result.expect_err("persistent ref-update race fails");
        assert_eq!(attempts, 5);
        assert_eq!(
            command_stderr(error, "jj"),
            format!(
                "{} (attempt 5); fetch was retried 4 times after ref-update failures",
                RACES[0]
            )
        );
    }

    #[test]
    fn fetch_pull_ref_retries_each_ref_update_race_spelling() {
        for stderr in RACES {
            let (result, attempts) = fetch_pull_ref_against_fake_git(stderr, 5);

            assert_eq!(
                result.expect("pull-ref fetch succeeds on the last attempt"),
                CommitId::new(FAKE_COMMIT)
            );
            assert_eq!(attempts, 5, "diagnostic was: {stderr}");
        }
    }

    #[test]
    fn fetch_pull_ref_returns_nonrace_errors_unchanged_without_retrying() {
        for stderr in NON_RACES {
            let (result, attempts) = fetch_pull_ref_against_fake_git(stderr, u8::MAX);

            let error = result.expect_err("non-race fetch failure is returned");
            assert_eq!(attempts, 1, "diagnostic was: {stderr}");
            assert_eq!(
                command_stderr(error, "git"),
                format!("{stderr} (attempt 1)")
            );
        }
    }

    #[test]
    fn fetch_pull_ref_returns_the_last_race_error_and_its_retry_count() {
        let (result, attempts) = fetch_pull_ref_against_fake_git(RACES[1], u8::MAX);

        let error = result.expect_err("persistent ref-update race fails");
        assert_eq!(attempts, 5);
        assert_eq!(
            command_stderr(error, "git"),
            format!(
                "{} (attempt 5); fetch was retried 4 times after ref-update failures",
                RACES[1]
            )
        );
    }

    #[test]
    fn fetch_retry_pauses_grow_by_one_step_with_up_to_one_step_of_jitter() {
        for _ in 0..64 {
            for retry in 1..=4 {
                let pause = fetch_retry_pause(retry).as_millis();
                let floor = 100 * u128::from(retry);
                assert!(
                    (floor..floor + 100).contains(&pause),
                    "pause before attempt {} was {pause} ms",
                    retry + 1
                );
            }
        }
    }

    #[test]
    fn ls_remote_always_terminates_option_parsing_before_the_remote_url() {
        assert_eq!(
            ls_remote_args("-looks-like-an-option", &["refs/heads/release/*"]),
            vec![
                "ls-remote",
                "--",
                "-looks-like-an-option",
                "refs/heads/release/*"
            ]
        );
    }

    fn with_fixture_file(
        tree: super::MergedTree,
        path: &str,
        mut bytes: &[u8],
    ) -> super::MergedTree {
        let path = super::RepoPath::from_internal_string(path).expect("valid fixture path");
        let id = super::block_on(tree.store().write_file(path, &mut bytes))
            .expect("write the fixture file");
        let mut builder = super::MergedTreeBuilder::new(tree);
        builder.set_or_remove(
            path.to_owned(),
            Some(super::TreeValue::File {
                id,
                executable: false,
                copy_id: super::CopyId::placeholder(),
            }),
        );
        super::block_on(builder.write_tree()).expect("write the fixture tree")
    }

    fn assemble_fixture_trees(trees: &[super::MergedTree]) -> super::MergedTree {
        let terms: Vec<_> = trees
            .iter()
            .map(|tree| {
                tree.tree_ids()
                    .as_resolved()
                    .expect("one fixture term")
                    .clone()
            })
            .collect();
        super::MergedTree::new(
            trees[0].store().clone(),
            super::Merge::from_vec(terms),
            super::ConflictLabels::unlabeled(),
        )
    }

    fn directory_fixture_repo() -> (
        tempfile::TempDir,
        std::sync::Arc<jj_lib::repo::ReadonlyRepo>,
    ) {
        let directory = tempfile::tempdir().expect("make an isolated repository directory");
        let settings = jj_lib::settings::UserSettings::from_config_and_home_dir(
            jj_lib::config::StackedConfig::with_defaults(),
            None,
        )
        .expect("load fixture settings");
        let (_, repo) = super::block_on(jj_lib::workspace::Workspace::init_simple(
            &settings,
            directory.path(),
            jj_lib::ref_name::WorkspaceName::DEFAULT,
        ))
        .expect("initialize the fixture repository");
        (directory, repo)
    }

    fn carried_directory_fixture(
        repo: &jj_lib::repo::ReadonlyRepo,
    ) -> (super::MergedTree, super::MergedTree) {
        use jj_lib::repo::Repo as _;

        let store = repo.store();
        let empty = super::MergedTree::resolved(store.clone(), store.empty_tree_id().clone());
        let one = with_fixture_file(empty.clone(), "d", b"first file\n");
        let two = with_fixture_file(empty.clone(), "d", b"second file\n");
        let base = assemble_fixture_trees(&[one, empty.clone(), two]);
        (base, empty)
    }

    fn fixture_commit(
        tx: &mut super::Transaction,
        tree: super::MergedTree,
    ) -> jj_lib::commit::Commit {
        use jj_lib::repo::Repo as _;

        let root = tx.repo().store().root_commit_id().clone();
        super::block_on(tx.repo_mut().new_commit(vec![root], tree).write())
            .expect("write the fixture commit")
    }

    #[test]
    fn a_carried_directory_resolution_allows_target_only_files() {
        let (_directory, repo) = directory_fixture_repo();
        let (base, empty) = carried_directory_fixture(&repo);
        let revision = with_fixture_file(empty.clone(), "d/child", b"the resolution\n");
        assert!(
            super::collect_stream(base.diff(&revision, &super::EverythingMatcher))
                .iter()
                .any(|entry| {
                    entry.path.as_internal_file_string() == "d"
                        && entry
                            .values
                            .as_ref()
                            .expect("read the path diff")
                            .after
                            .is_absent()
                })
        );
        let target = with_fixture_file(revision.clone(), "d/extra", b"unrelated\n");
        let mut tx = repo.start_transaction();
        let resolution = fixture_commit(&mut tx, revision);
        let target = fixture_commit(&mut tx, target);
        assert_eq!(
            super::uncarried_change(&mut tx, (base.clone(), &resolution), &target)
                .expect("read the carried resolution"),
            Vec::<String>::new(),
        );
        let wrong_child = with_fixture_file(empty, "d/child", b"not the resolution\n");
        let wrong_child = fixture_commit(&mut tx, wrong_child);
        assert!(
            super::uncarried_change(&mut tx, (base.clone(), &resolution), &wrong_child)
                .expect("compare the changed child")
                .contains(&"d/child".to_owned())
        );
        let absent = fixture_commit(&mut tx, base.clone());
        assert!(
            super::uncarried_change(&mut tx, (base, &resolution), &absent)
                .expect("compare the missing directory")
                .contains(&"d".to_owned())
        );
    }

    #[test]
    fn canceled_directory_terms_do_not_hide_an_uncarried_child() {
        let (_directory, repo) = directory_fixture_repo();
        let (base, empty) = carried_directory_fixture(&repo);
        let terms = [
            b"x\ny\nx\n".as_slice(),
            b"x\ny\n",
            b"y\ns\n",
            b"y\nx\n",
            b"p\ny\n",
        ]
        .map(|text| with_fixture_file(empty.clone(), "d/child", text));
        let canceled = with_fixture_file(terms[1].clone(), "d/sibling", b"extra\n");
        let extra = with_fixture_file(canceled.clone(), "outside", b"extra\n");
        let revision = assemble_fixture_trees(&terms);
        let mut target_terms = terms.to_vec();
        target_terms.extend([canceled, extra]);
        let target = assemble_fixture_trees(&target_terms);
        let value = |tree: &super::MergedTree, path: &str| {
            let path = super::RepoPath::from_internal_string(path).expect("valid fixture path");
            super::block_on(tree.path_value(path))
                .expect("read the fixture path")
                .simplify()
        };
        assert_eq!(value(&revision, "d"), value(&target, "d"));
        assert_ne!(value(&revision, "d/child"), value(&target, "d/child"));
        let mut tx = repo.start_transaction();
        let resolution = fixture_commit(&mut tx, revision);
        let target = fixture_commit(&mut tx, target);
        assert!(
            super::uncarried_change(&mut tx, (base, &resolution), &target)
                .expect("compare the nested resolution with the target")
                .contains(&"d/child".to_owned())
        );
    }

    /// The trees and values the `sides_in_parent_order` tests read: a store of
    /// its own, in a directory the fixture keeps, and the path every tree
    /// holds its file at.
    struct SidesFixture {
        _directory: tempfile::TempDir,
        store: std::sync::Arc<jj_lib::store::Store>,
    }

    impl SidesFixture {
        const PATH: &str = "CHANGELOG.md";

        fn new() -> Self {
            use jj_lib::repo::Repo as _;

            let directory = tempfile::tempdir().expect("create the store's directory");
            let settings = jj_lib::settings::UserSettings::from_config_and_home_dir(
                jj_lib::config::StackedConfig::with_defaults(),
                None,
            )
            .expect("default jj settings");
            let (_, repo) = super::block_on(jj_lib::workspace::Workspace::init_simple(
                &settings,
                directory.path(),
                jj_lib::ref_name::WorkspaceName::DEFAULT,
            ))
            .expect("initialize a repository");
            Self {
                store: repo.store().clone(),
                _directory: directory,
            }
        }

        fn path() -> &'static jj_lib::repo_path::RepoPath {
            jj_lib::repo_path::RepoPath::from_internal_string(Self::PATH)
                .expect("a repository path")
        }

        /// Regular files holding `texts`, each as a conflict's term.
        fn files<const N: usize>(&self, texts: [&str; N]) -> [Option<super::TreeValue>; N] {
            texts.map(|text| {
                let id = super::block_on(self.store.write_file(Self::path(), &mut text.as_bytes()))
                    .expect("write the file");
                Some(super::TreeValue::File {
                    id,
                    executable: false,
                    copy_id: super::CopyId::placeholder(),
                })
            })
        }

        /// A tree that holds `term` at the path and nothing else.
        fn tree(&self, term: Option<&super::TreeValue>) -> super::MergedTree {
            let empty =
                super::MergedTree::resolved(self.store.clone(), self.store.empty_tree_id().clone());
            let mut builder = super::MergedTreeBuilder::new(empty);
            builder.set_or_remove(Self::path().to_owned(), term.cloned());
            super::block_on(builder.write_tree()).expect("write the tree")
        }

        /// `value` with its sides in the order of `parents`.
        fn ordered(
            parents: &[super::MergedTree],
            value: super::MergedTreeValue,
        ) -> super::MergedTreeValue {
            super::sides_in_parent_order(value, Self::path(), parents).expect("order the sides")
        }
    }

    #[test]
    fn sides_are_put_in_parent_order_and_the_removes_stay_where_they_were() {
        // Given: three parents, each holding one side, and a conflict with two
        // distinct removes whose sides came in another order.
        let fixture = SidesFixture::new();
        let [r1, r2] = fixture.files(["r1\n", "r2\n"]);
        let [s1, s2, s3] = fixture.files(["s1\n", "s2\n", "s3\n"]);
        let parents = [&s1, &s2, &s3].map(|side| fixture.tree(side.as_ref()));
        let value = super::Merge::from_removes_adds(
            [r1.clone(), r2.clone()],
            [s3.clone(), s1.clone(), s2.clone()],
        );

        // When/Then: the sides are in the parents' order, and each remove is
        // where it was.
        assert_eq!(
            SidesFixture::ordered(&parents, value),
            super::Merge::from_removes_adds([r1, r2], [s1, s2, s3])
        );
    }

    #[test]
    fn a_side_two_parents_hold_is_placed_by_the_first_of_them() {
        // Given: x held by the first and the third parent, y by the second,
        // and a conflict holding y before x.
        let fixture = SidesFixture::new();
        let [base, x, y] = fixture.files(["base\n", "x\n", "y\n"]);
        let parents = [&x, &y, &x].map(|side| fixture.tree(side.as_ref()));
        let value = super::Merge::from_removes_adds([base.clone()], [y.clone(), x.clone()]);

        // When/Then: x goes first, as the first parent holds it; placed by
        // the third, it would stay after y.
        assert_eq!(
            SidesFixture::ordered(&parents, value),
            super::Merge::from_removes_adds([base], [x, y])
        );
    }

    #[test]
    fn a_side_no_parent_holds_stays_in_its_place() {
        // Given: a held by the first parent, c by the second, and a conflict
        // of c, n and a, where no parent holds n.
        let fixture = SidesFixture::new();
        let [b1, b2] = fixture.files(["b1\n", "b2\n"]);
        let [a, c, n] = fixture.files(["a\n", "c\n", "n\n"]);
        let parents = [&a, &c].map(|side| fixture.tree(side.as_ref()));
        let value = super::Merge::from_removes_adds(
            [b1.clone(), b2.clone()],
            [c.clone(), n.clone(), a.clone()],
        );

        // When/Then: a and c change places, and n stays in the middle.
        assert_eq!(
            SidesFixture::ordered(&parents, value),
            super::Merge::from_removes_adds([b1, b2], [a, n, c])
        );
    }

    #[test]
    fn a_parent_whose_file_is_conflicted_places_no_side() {
        // Given: a first parent whose file is itself a conflict with x among
        // its sides, y held by the second parent, z by the third, and a
        // conflict of z, x and y.
        let fixture = SidesFixture::new();
        let [b1, b2, base] = fixture.files(["b1\n", "b2\n", "base\n"]);
        let [w, x, y, z] = fixture.files(["w\n", "x\n", "y\n", "z\n"]);
        let conflicted = super::MergedTree::merge_no_resolve(super::Merge::from_vec(vec![
            (fixture.tree(x.as_ref()), "x".to_owned()),
            (fixture.tree(base.as_ref()), "base".to_owned()),
            (fixture.tree(w.as_ref()), "w".to_owned()),
        ]));
        assert!(
            !super::block_on(conflicted.path_value(SidesFixture::path()))
                .expect("read the conflicted parent")
                .is_resolved(),
            "the first parent's file is a conflict"
        );
        let parents = [
            conflicted,
            fixture.tree(y.as_ref()),
            fixture.tree(z.as_ref()),
        ];
        let value = super::Merge::from_removes_adds(
            [b1.clone(), b2.clone()],
            [z.clone(), x.clone(), y.clone()],
        );

        // When/Then: x stays in the middle, as no parent holds it whole; y
        // and z take the other places in the parents' order. Placed by the
        // conflicted parent, x would go first.
        assert_eq!(
            SidesFixture::ordered(&parents, value),
            super::Merge::from_removes_adds([b1, b2], [y, x, z])
        );
    }
}
