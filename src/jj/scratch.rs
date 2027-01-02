//! A commit store whose writes stay in this process.
//!
//! The landed probe replays a branch onto the trunk, reads what the replays
//! hold, and drops them. Through jj-lib's git backend each replayed commit is
//! a real write into the shared repository: a git object, a `refs/jj/keep/`
//! ref, and a segment of jj's commit metadata table. The ref update takes
//! git's `packed-refs.lock` and the ref's own `.lock` while it runs, and
//! nothing removes them when the process is killed at that moment. A
//! `knives status` that a harness stopped at its time limit left both in a
//! clone that several agents shared, and every jj write there failed until a
//! person removed them.
//!
//! [`ScratchBackend`] reads through the git backend and keeps each object it
//! is asked to write in memory. A file, symlink or tree gets the id git would
//! give it, so two trees with the same entries still have one id and a replay
//! that changes nothing still reads as empty. A commit gets a hash of its
//! contents as its id, not git's; only this store reads it back. The objects
//! go when the store goes, so a kill at any moment leaves nothing behind.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use async_trait::async_trait;
use futures::io::{AsyncRead, AsyncReadExt as _, Cursor};
use futures::stream::BoxStream;
use gix::objs::WriteTo as _;
use jj_lib::backend::{
    Backend, BackendError, BackendResult, ChangeId, Commit, CommitId, CopyHistory, CopyId,
    CopyRecord, FileId, RelatedCopy, SigningFn, SymlinkId, Tree, TreeId,
};
use jj_lib::content_hash::blake2b_hash;
use jj_lib::git_backend::{GitBackend, codec};
use jj_lib::object_read::{ObjectIdRef, ObjectRead, ObjectReadResults, ObjectRequest};
use jj_lib::repo_path::{RepoPath, RepoPathBuf};

/// jj-lib's git backend with every write kept in memory.
#[derive(Debug)]
pub(super) struct ScratchBackend {
    git: GitBackend,
    hash: gix::hash::Kind,
    written: Mutex<Written>,
}

/// What a [`ScratchBackend`] was asked to write, by id.
#[derive(Debug, Default)]
struct Written {
    files: HashMap<FileId, Vec<u8>>,
    symlinks: HashMap<SymlinkId, String>,
    trees: HashMap<TreeId, Tree>,
    commits: HashMap<CommitId, Commit>,
}

impl ScratchBackend {
    pub(super) fn new(git: GitBackend) -> Self {
        let hash = git.git_repo().object_hash();
        Self {
            git,
            hash,
            written: Mutex::default(),
        }
    }

    /// The git backend this store reads through.
    pub(super) const fn git(&self) -> &GitBackend {
        &self.git
    }

    fn written(&self) -> MutexGuard<'_, Written> {
        // Each write inserts one whole entry, so a panic in another thread
        // leaves nothing half-written to refuse.
        self.written.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn holds(&self, id: ObjectIdRef<'_>) -> bool {
        let written = self.written();
        match id {
            ObjectIdRef::File(id) => written.files.contains_key(id),
            ObjectIdRef::Symlink(id) => written.symlinks.contains_key(id),
            ObjectIdRef::Tree(id) => written.trees.contains_key(id),
        }
    }

    /// The id git gives `bytes` as an object of `kind`.
    fn git_id(
        &self,
        kind: gix::objs::Kind,
        bytes: &[u8],
        object_type: &'static str,
    ) -> BackendResult<Vec<u8>> {
        gix::objs::compute_hash(self.hash, kind, bytes)
            .map(|id| id.as_bytes().to_vec())
            .map_err(|error| write_error(object_type, error))
    }
}

fn write_error(
    object_type: &'static str,
    error: impl std::error::Error + Send + Sync + 'static,
) -> BackendError {
    BackendError::WriteObject {
        object_type,
        source: Box::new(error),
    }
}

#[async_trait]
impl Backend for ScratchBackend {
    fn name(&self) -> &str {
        self.git.name()
    }

    fn commit_id_length(&self) -> usize {
        self.git.commit_id_length()
    }

    fn change_id_length(&self) -> usize {
        self.git.change_id_length()
    }

    fn root_commit_id(&self) -> &CommitId {
        self.git.root_commit_id()
    }

    fn root_change_id(&self) -> &ChangeId {
        self.git.root_change_id()
    }

    fn empty_tree_id(&self) -> &TreeId {
        self.git.empty_tree_id()
    }

    fn concurrency(&self) -> usize {
        self.git.concurrency()
    }

    fn supports_object_recovery(&self) -> bool {
        self.git.supports_object_recovery()
    }

    async fn prefetch_objects(&self, request: &ObjectRequest<'_>) -> ObjectReadResults {
        // Only what git holds: an object this store wrote is already here,
        // and a repository with a promisor remote would ask that remote for it.
        let in_git = |read: &ObjectRead<'_>| !self.holds(read.id);
        let request = ObjectRequest {
            required: request.required.iter().copied().filter(in_git).collect(),
            markers: request
                .markers
                .iter()
                .map(|marker| marker.iter().copied().filter(in_git).collect::<Vec<_>>())
                .filter(|marker| !marker.is_empty())
                .collect(),
        };
        self.git.prefetch_objects(&request).await
    }

    async fn read_file(
        &self,
        path: &RepoPath,
        id: &FileId,
    ) -> BackendResult<Pin<Box<dyn AsyncRead + Send>>> {
        let written = self.written().files.get(id).cloned();
        match written {
            Some(bytes) => Ok(Box::pin(Cursor::new(bytes))),
            None => self.git.read_file(path, id).await,
        }
    }

    async fn file_size(&self, path: &RepoPath, id: &FileId) -> BackendResult<Option<u64>> {
        let written = self.written().files.get(id).map(Vec::len);
        match written {
            Some(length) => Ok(u64::try_from(length).ok()),
            None => self.git.file_size(path, id).await,
        }
    }

    async fn write_file(
        &self,
        _path: &RepoPath,
        contents: &mut (dyn AsyncRead + Send + Unpin),
    ) -> BackendResult<FileId> {
        let mut bytes = Vec::new();
        contents
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| write_error("file", error))?;
        let id = FileId::new(self.git_id(gix::objs::Kind::Blob, &bytes, "file")?);
        let _ = self.written().files.insert(id.clone(), bytes);
        Ok(id)
    }

    async fn read_symlink(&self, path: &RepoPath, id: &SymlinkId) -> BackendResult<String> {
        let written = self.written().symlinks.get(id).cloned();
        match written {
            Some(target) => Ok(target),
            None => self.git.read_symlink(path, id).await,
        }
    }

    async fn write_symlink(&self, _path: &RepoPath, target: &str) -> BackendResult<SymlinkId> {
        let id =
            SymlinkId::new(self.git_id(gix::objs::Kind::Blob, target.as_bytes(), "symlink")?);
        let _ = self
            .written()
            .symlinks
            .insert(id.clone(), target.to_owned());
        Ok(id)
    }

    async fn read_copy(&self, id: &CopyId) -> BackendResult<CopyHistory> {
        self.git.read_copy(id).await
    }

    async fn write_copy(&self, copy: &CopyHistory) -> BackendResult<CopyId> {
        self.git.write_copy(copy).await
    }

    async fn get_related_copies(&self, copy_id: &CopyId) -> BackendResult<Vec<RelatedCopy>> {
        self.git.get_related_copies(copy_id).await
    }

    async fn read_tree(&self, path: &RepoPath, id: &TreeId) -> BackendResult<Tree> {
        let written = self.written().trees.get(id).cloned();
        match written {
            Some(tree) => Ok(tree),
            None => self.git.read_tree(path, id).await,
        }
    }

    async fn write_tree(&self, _path: &RepoPath, contents: &Tree) -> BackendResult<TreeId> {
        let mut bytes = Vec::new();
        codec::encode_tree(contents)
            .write_to(&mut bytes)
            .map_err(|error| write_error("tree", error))?;
        let id = TreeId::new(self.git_id(gix::objs::Kind::Tree, &bytes, "tree")?);
        // Kept as git's backend reads the tree back: in jj's order, with each
        // file's copy id the placeholder.
        let tree = codec::decode_tree(&id, &bytes)?;
        let _ = self.written().trees.insert(id.clone(), tree);
        Ok(id)
    }

    async fn read_commit(&self, id: &CommitId) -> BackendResult<Commit> {
        let written = self.written().commits.get(id).cloned();
        match written {
            Some(commit) => Ok(commit),
            None => self.git.read_commit(id).await,
        }
    }

    /// Never signed: nothing outside this process ever reads the commit.
    #[expect(
        elided_lifetimes_in_paths,
        reason = "the trait's own spelling: under `async_trait` a named lifetime is early-bound \
                  and no longer matches the trait"
    )]
    async fn write_commit(
        &self,
        mut contents: Commit,
        _sign_with: Option<&mut SigningFn>,
    ) -> BackendResult<(CommitId, Commit)> {
        // The parents git's backend reads back: the root commit is a parent
        // only of a commit that has no other.
        let root = self.git.root_commit_id().clone();
        contents.parents.retain(|parent| *parent != root);
        if contents.parents.is_empty() {
            contents.parents.push(root);
        }
        let digest = blake2b_hash(&contents);
        let id = digest
            .get(..self.commit_id_length())
            .map(|bytes| CommitId::new(bytes.to_vec()))
            .ok_or_else(|| BackendError::Other("the commit id is longer than its hash".into()))?;
        let _ = self.written().commits.insert(id.clone(), contents.clone());
        Ok((id, contents))
    }

    fn get_copy_records(
        &self,
        paths: Option<&[RepoPathBuf]>,
        root: &CommitId,
        head: &CommitId,
    ) -> BackendResult<BoxStream<'_, BackendResult<CopyRecord>>> {
        self.git.get_copy_records(paths, root, head)
    }

    async fn gc(&self, _heads: &[CommitId], _keep_newer: SystemTime) -> BackendResult<()> {
        Err(BackendError::Unsupported(
            "a scratch commit store collects no garbage".to_owned(),
        ))
    }
}
