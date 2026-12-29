//! A commit store for replays that a read drops: it reads the repository's
//! store and writes to a scratch store of its own.
//!
//! A transaction that is never committed records no operation, but every
//! commit it writes still goes through the store. jj-lib's Git backend
//! writes each one as a Git object, a `refs/jj/keep/<id>` ref, and a new
//! file of its commit-metadata table (`.jj/repo/store/extra`). The ref write
//! takes `.git/packed-refs.lock` whenever a `packed-refs` file exists. On
//! 2026-12-29 one `knives status` replayed 701 commits into a shared fork's
//! store in 88 seconds that way, then left `packed-refs.lock` behind when it
//! died.
//!
//! [`ScratchBackend`] is the repository's own Git backend for every commit
//! the repository holds, and a second Git backend in a temporary directory
//! for everything the replay writes: commits, trees, files and symlinks.
//! That scratch repository borrows the repository's objects as a Git
//! alternate, so it reads every object it needs without a copy. Its refs,
//! objects and metadata table live and die with the temporary directory,
//! which is removed when the store is dropped. A process killed while it
//! replays leaves that directory under the system's temporary directory,
//! and nothing in the repository.
//!
//! A replay may also write an operation it never publishes, as a landing's
//! preview of a stage does. jj-lib writes that operation, its view and the
//! index link of that operation to the repository's operation and index
//! stores: an operation no operation log lists, whose view can name a
//! commit only the scratch store held, so that `jj --at-operation` on it
//! fails. [`ScratchOpStore`] and [`ScratchIndexStore`] read the
//! repository's stores and write to scratch stores of their own, as
//! [`ScratchBackend`] does.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use async_trait::async_trait;
use futures::AsyncRead;
use futures::stream::BoxStream;
use jj_lib::backend::{
    Backend, BackendError, BackendLoadError, BackendResult, ChangeId, Commit, CommitId,
    CopyHistory, CopyId, CopyRecord, FileId, RelatedCopy, SigningFn, SymlinkId, Tree, TreeId,
};
use jj_lib::default_backend_factories::git_backend_settings;
use jj_lib::default_index::{DefaultIndexStore, DefaultReadonlyIndex};
use jj_lib::git_backend::GitBackend;
use jj_lib::index::{MutableIndex, ReadonlyIndex};
use jj_lib::index_store::{IndexStore, IndexStoreError, IndexStoreResult};
use jj_lib::object_id::{HexPrefix, PrefixResolution};
use jj_lib::op_store::{
    OpStore, OpStoreError, OpStoreResult, Operation, OperationId, RootOperationData, View, ViewId,
};
use jj_lib::repo_path::{RepoPath, RepoPathBuf};
use jj_lib::settings::UserSettings;
use jj_lib::simple_op_store::SimpleOpStore;
use jj_lib::store::Store;

/// The repository's Git backend for what it holds, and a scratch Git backend
/// for what a replay writes (see the module documentation).
#[derive(Debug)]
pub(super) struct ScratchBackend {
    /// The repository's own store: every commit it holds, with its change id
    /// and predecessors from the repository's metadata table.
    shared: GitBackend,
    /// The scratch store: everything written, and every tree, file and
    /// symlink read, the repository's through its alternate.
    scratch: GitBackend,
    /// The commits written to the scratch store, which only it can read.
    written: Mutex<HashSet<CommitId>>,
    /// Declared last, so that both backends close their handles into it
    /// before it is removed.
    _directory: tempfile::TempDir,
}

impl ScratchBackend {
    /// The name of this backend. No repository is created with it: a load
    /// registers it in place of the Git backend's factory.
    pub(super) const NAME: &'static str = "knives-replay";

    /// The Git backend of the store at `store_path`, with writes diverted to
    /// a new scratch repository under the system's temporary directory.
    pub(super) fn load(
        settings: &UserSettings,
        store_path: &Path,
    ) -> Result<Self, BackendLoadError> {
        let settings = git_backend_settings(settings).map_err(BackendLoadError::new)?;
        let shared = GitBackend::load(&settings, store_path).map_err(BackendLoadError::new)?;
        let directory = scratch_directory()?;
        let store = directory.path().join("store");
        fs::create_dir(&store).map_err(BackendLoadError::new)?;
        let shared_repo = shared.git_repo();
        // Created only to lay the scratch repository out; it is opened again
        // below, once the alternate is in place.
        drop(
            GitBackend::init_internal(&settings, &store, shared_repo.object_hash())
                .map_err(BackendLoadError::new)?,
        );
        let info = store.join("git").join("objects").join("info");
        fs::create_dir_all(&info).map_err(BackendLoadError::new)?;
        let objects = shared_repo
            .common_dir()
            .join("objects")
            .into_os_string()
            .into_encoded_bytes();
        // One path per line. A path that needs it, one holding a newline
        // among them, is written in Git's C-style quoting, which Git and
        // gitoxide read back (`gix_quote::ansi_c::undo`); any other path is
        // written as it is.
        let mut alternate: Vec<u8> = gix_quote::ansi_c::quote(objects.as_slice().into())
            .into_owned()
            .into();
        alternate.push(b'\n');
        fs::write(info.join("alternates"), alternate).map_err(BackendLoadError::new)?;
        let scratch = GitBackend::load(&settings, &store).map_err(BackendLoadError::new)?;
        Ok(Self {
            shared,
            scratch,
            written: Mutex::new(HashSet::new()),
            _directory: directory,
        })
    }

    fn wrote(&self, id: &CommitId) -> bool {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(id)
    }

    /// How many commits the scratch store has written.
    #[cfg(test)]
    pub(super) fn written_commits(&self) -> usize {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// `scratch`, or, where it does not hold the object, `shared`: an object the
/// scratch store cannot read through its alternate is one the repository's
/// own backend may still recover.
async fn either<T, S, F>(scratch: S, shared: impl FnOnce() -> F) -> BackendResult<T>
where
    S: Future<Output = BackendResult<T>>,
    F: Future<Output = BackendResult<T>>,
{
    match scratch.await {
        Err(BackendError::ObjectNotFound { .. }) => shared().await,
        read => read,
    }
}

#[async_trait]
impl Backend for ScratchBackend {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn commit_id_length(&self) -> usize {
        self.shared.commit_id_length()
    }

    fn change_id_length(&self) -> usize {
        self.shared.change_id_length()
    }

    fn root_commit_id(&self) -> &CommitId {
        self.shared.root_commit_id()
    }

    fn root_change_id(&self) -> &ChangeId {
        self.shared.root_change_id()
    }

    fn empty_tree_id(&self) -> &TreeId {
        self.shared.empty_tree_id()
    }

    fn concurrency(&self) -> usize {
        self.shared.concurrency()
    }

    async fn read_file(
        &self,
        path: &RepoPath,
        id: &FileId,
    ) -> BackendResult<Pin<Box<dyn AsyncRead + Send>>> {
        either(self.scratch.read_file(path, id), || {
            self.shared.read_file(path, id)
        })
        .await
    }

    async fn write_file(
        &self,
        path: &RepoPath,
        contents: &mut (dyn AsyncRead + Send + Unpin),
    ) -> BackendResult<FileId> {
        self.scratch.write_file(path, contents).await
    }

    async fn read_symlink(&self, path: &RepoPath, id: &SymlinkId) -> BackendResult<String> {
        either(self.scratch.read_symlink(path, id), || {
            self.shared.read_symlink(path, id)
        })
        .await
    }

    async fn write_symlink(&self, path: &RepoPath, target: &str) -> BackendResult<SymlinkId> {
        self.scratch.write_symlink(path, target).await
    }

    async fn read_copy(&self, id: &CopyId) -> BackendResult<CopyHistory> {
        either(self.scratch.read_copy(id), || self.shared.read_copy(id)).await
    }

    async fn write_copy(&self, copy: &CopyHistory) -> BackendResult<CopyId> {
        self.scratch.write_copy(copy).await
    }

    async fn get_related_copies(&self, copy_id: &CopyId) -> BackendResult<Vec<RelatedCopy>> {
        self.scratch.get_related_copies(copy_id).await
    }

    async fn read_tree(&self, path: &RepoPath, id: &TreeId) -> BackendResult<Tree> {
        either(self.scratch.read_tree(path, id), || {
            self.shared.read_tree(path, id)
        })
        .await
    }

    async fn write_tree(&self, path: &RepoPath, contents: &Tree) -> BackendResult<TreeId> {
        self.scratch.write_tree(path, contents).await
    }

    /// A commit the scratch store wrote is read there; every other commit
    /// from the repository, whose metadata table holds its change id. The
    /// scratch store would import such a commit, and every ancestor its
    /// empty table lacks, under a change id of its own.
    async fn read_commit(&self, id: &CommitId) -> BackendResult<Commit> {
        if self.wrote(id) {
            self.scratch.read_commit(id).await
        } else {
            self.shared.read_commit(id).await
        }
    }

    #[allow(
        elided_lifetimes_in_paths,
        reason = "the trait elides it, and `async_trait` makes a named one early-bound"
    )]
    async fn write_commit(
        &self,
        contents: Commit,
        sign_with: Option<&mut SigningFn>,
    ) -> BackendResult<(CommitId, Commit)> {
        let (id, commit) = self.scratch.write_commit(contents, sign_with).await?;
        let _ = self
            .written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.clone());
        Ok((id, commit))
    }

    /// Read in the scratch store, which reads every commit's objects, the
    /// repository's through its alternate.
    fn get_copy_records(
        &self,
        paths: Option<&[RepoPathBuf]>,
        root: &CommitId,
        head: &CommitId,
    ) -> BackendResult<BoxStream<'_, BackendResult<CopyRecord>>> {
        self.scratch.get_copy_records(paths, root, head)
    }

    async fn gc(&self, _heads: &[CommitId], _keep_newer: SystemTime) -> BackendResult<()> {
        Err(BackendError::Unsupported(
            "a replay's scratch store is never collected: it is removed whole".to_owned(),
        ))
    }
}

/// A temporary directory for a scratch store, under the system's temporary
/// directory, removed when it is dropped.
fn scratch_directory() -> Result<tempfile::TempDir, BackendLoadError> {
    tempfile::Builder::new()
        .prefix("knives-replay-")
        .tempdir()
        .map_err(BackendLoadError::new)
}

/// The repository's operation store for every operation and view it holds,
/// and a scratch one for every operation and view a replay writes (see the
/// module documentation).
#[derive(Debug)]
pub(super) struct ScratchOpStore {
    shared: SimpleOpStore,
    scratch: SimpleOpStore,
    /// Declared last, so that it is removed after the scratch store.
    _directory: tempfile::TempDir,
}

impl ScratchOpStore {
    /// The operation store at `store_path`, with writes diverted to a new
    /// scratch store under the system's temporary directory.
    pub(super) fn load(
        store_path: &Path,
        root_data: &RootOperationData,
    ) -> Result<Self, BackendLoadError> {
        let directory = scratch_directory()?;
        let scratch = SimpleOpStore::init(directory.path(), root_data.clone())
            .map_err(BackendLoadError::new)?;
        Ok(Self {
            shared: SimpleOpStore::load(store_path, root_data.clone()),
            scratch,
            _directory: directory,
        })
    }
}

/// `scratch`, or, where it does not hold the object, `shared`.
async fn scratch_or_shared<T, S, F>(scratch: S, shared: impl FnOnce() -> F) -> OpStoreResult<T>
where
    S: Future<Output = OpStoreResult<T>>,
    F: Future<Output = OpStoreResult<T>>,
{
    match scratch.await {
        Err(OpStoreError::ObjectNotFound { .. }) => shared().await,
        read => read,
    }
}

#[async_trait]
impl OpStore for ScratchOpStore {
    fn name(&self) -> &str {
        OpStore::name(&self.shared)
    }

    fn root_operation_id(&self) -> &OperationId {
        OpStore::root_operation_id(&self.shared)
    }

    async fn read_view(&self, id: &ViewId) -> OpStoreResult<View> {
        scratch_or_shared(OpStore::read_view(&self.scratch, id), || {
            OpStore::read_view(&self.shared, id)
        })
        .await
    }

    async fn write_view(&self, contents: &View) -> OpStoreResult<ViewId> {
        OpStore::write_view(&self.scratch, contents).await
    }

    async fn read_operation(&self, id: &OperationId) -> OpStoreResult<Operation> {
        scratch_or_shared(OpStore::read_operation(&self.scratch, id), || {
            OpStore::read_operation(&self.shared, id)
        })
        .await
    }

    async fn write_operation(&self, contents: &Operation) -> OpStoreResult<OperationId> {
        OpStore::write_operation(&self.scratch, contents).await
    }

    /// The repository's operations only: nobody names a replay's operation
    /// by a prefix.
    async fn resolve_operation_id_prefix(
        &self,
        prefix: &HexPrefix,
    ) -> OpStoreResult<PrefixResolution<OperationId>> {
        OpStore::resolve_operation_id_prefix(&self.shared, prefix).await
    }

    async fn gc(&self, _head_ids: &[OperationId], _keep_newer: SystemTime) -> OpStoreResult<()> {
        Err(OpStoreError::Other(
            "a replay's scratch operation store is never collected: it is removed whole".into(),
        ))
    }
}

/// The repository's index store for the index at every operation it holds,
/// and a scratch one for the index of every operation a replay writes,
/// which it keeps in memory too (see the module documentation).
#[derive(Debug)]
pub(super) struct ScratchIndexStore {
    shared: DefaultIndexStore,
    scratch: DefaultIndexStore,
    /// The index of each operation the scratch store wrote. Its segment
    /// files build on the repository's, which the scratch store's directory
    /// does not hold, so it is read from here, never loaded again.
    written: Mutex<HashMap<OperationId, DefaultReadonlyIndex>>,
    /// Declared last, so that it is removed after the scratch store.
    _directory: tempfile::TempDir,
}

impl ScratchIndexStore {
    /// The index store at `store_path`, with writes diverted to a new scratch
    /// store under the system's temporary directory.
    pub(super) fn load(store_path: &Path) -> Result<Self, BackendLoadError> {
        let directory = scratch_directory()?;
        let scratch = DefaultIndexStore::init(directory.path()).map_err(BackendLoadError::new)?;
        Ok(Self {
            shared: DefaultIndexStore::load(store_path),
            scratch,
            written: Mutex::new(HashMap::new()),
            _directory: directory,
        })
    }
}

#[async_trait(?Send)]
impl IndexStore for ScratchIndexStore {
    fn name(&self) -> &str {
        IndexStore::name(&self.shared)
    }

    async fn get_index_at_op(
        &self,
        op: &jj_lib::operation::Operation,
        store: &Arc<Store>,
    ) -> IndexStoreResult<Box<dyn ReadonlyIndex>> {
        let written = self
            .written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(op.id())
            .cloned();
        match written {
            Some(index) => Ok(Box::new(index)),
            None => IndexStore::get_index_at_op(&self.shared, op, store).await,
        }
    }

    fn write_index(
        &self,
        index: Box<dyn MutableIndex>,
        op: &jj_lib::operation::Operation,
    ) -> IndexStoreResult<Box<dyn ReadonlyIndex>> {
        let written = IndexStore::write_index(&self.scratch, index, op)?;
        let default = (written.as_ref() as &dyn std::any::Any)
            .downcast_ref::<DefaultReadonlyIndex>()
            .ok_or_else(|| {
                IndexStoreError::Write("the scratch index store wrote another kind of index".into())
            })?
            .clone();
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(op.id().clone(), default);
        Ok(written)
    }
}
