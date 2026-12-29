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

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use async_trait::async_trait;
use futures::AsyncRead;
use futures::stream::BoxStream;
use jj_lib::backend::{
    Backend, BackendError, BackendLoadError, BackendResult, ChangeId, Commit, CommitId,
    CopyHistory, CopyId, CopyRecord, FileId, RelatedCopy, SigningFn, SymlinkId, Tree, TreeId,
};
use jj_lib::default_backend_factories::git_backend_settings;
use jj_lib::git_backend::GitBackend;
use jj_lib::repo_path::{RepoPath, RepoPathBuf};
use jj_lib::settings::UserSettings;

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
        let directory = tempfile::Builder::new()
            .prefix("knives-replay-")
            .tempdir()
            .map_err(BackendLoadError::new)?;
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
