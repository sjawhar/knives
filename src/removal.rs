//! Removing a directory tree only where it is the directory that was checked.
//!
//! A directory checked by its path and then removed by its path can be
//! replaced in between: the removal then deletes whatever was put there.
//! [`remove_checked`] opens the path once, without following a symbolic link
//! at its end, and holds the directory it opened: it removes nothing unless
//! that is the checked directory, by device and inode, and it removes what is
//! in it relative to the held descriptor, so no later change to the path
//! redirects the removal. It never enters another mount, nor a directory it
//! cannot tell the mount of, and it removes nothing where the directory
//! itself could not go after what is in it.
//!
//! The steps that remove an entry by its name, the emptied directory itself
//! and a symbolic link ([`remove_entry`]), first move the entry to a name of
//! its own beside it, and remove it there only once it is read there as the
//! entry checked: an entry put at the name in its place is put back, whole.

use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::os::fd::AsRawFd as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use rustix::fs::{
    Access, AtFlags, CWD, Dir, FileType, Mode, OFlags, RenameFlags, StatxAttributes, StatxFlags,
};

use crate::spelling::FileId;

/// Why [`remove_checked`] or [`remove_entry`] left an entry, whole or in
/// part.
#[derive(Debug)]
pub enum Unremoved {
    /// The path no longer names the checked directory: another was put in
    /// its place, and nothing in it was removed.
    Replaced,
    /// The directory is a mount point, which no removal takes: nothing in it
    /// was removed.
    MountPoint,
    /// The directory it is in, at this path, does not let it go: nothing in
    /// it was removed.
    Held(PathBuf, std::io::Error),
    /// What was in the checked directory is removed, but its path no longer
    /// names it, so the directory, now empty, is left where it is. For an
    /// entry removed by its name, nothing is at the path any more.
    MovedAway,
    /// Another entry was at the path when the checked one was to go by its
    /// name: it was put back at the path, whole, or, where something took
    /// the path meanwhile, it is at the path held here. The checked entry is
    /// wherever it was moved to.
    PutBack(Option<PathBuf>),
    /// A directory inside, at this path, is on another mount: the removal
    /// does not enter it, and what it removed before stays removed.
    Mount(PathBuf),
    /// The system does not say which mount the directory at this path is on
    /// (neither `statx` nor `/proc/self/fdinfo` gives its mount ID), so the
    /// removal does not enter it: at the checked directory itself, nothing
    /// was removed.
    UnknownMount(PathBuf),
    /// The system refused a step, at this path.
    Refused(PathBuf, std::io::Error),
    /// The path still names the directory after its removal.
    StillThere,
}

/// What kind of entry [`remove_entry`] removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    /// An empty directory.
    Directory,
    /// A symbolic link, which is removed and not followed.
    SymbolicLink,
}

impl Entry {
    fn is(self, kind: std::fs::FileType) -> bool {
        match self {
            Self::Directory => kind.is_dir(),
            Self::SymbolicLink => kind.is_symlink(),
        }
    }
}

/// Removes the directory at `path`, all that is in it first, where it is the
/// directory `checked` names.
///
/// Nothing is removed where the directory itself could not go once empty: a
/// mount point, or a directory in one this process may not write, nor where
/// the system does not say which mount it is on. The directory goes by its
/// name once it is empty, and only while that name still holds it
/// ([`remove_entry`]): a directory put there since is left alone.
pub fn remove_checked(path: &Path, checked: FileId) -> Result<(), Unremoved> {
    let root = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::DIRECTORY | OFlags::NOFOLLOW).bits().cast_signed())
        .open(path)
        .map_err(refused(path))?;
    let held = root.metadata().map_err(refused(path))?;
    let opened = FileId {
        device: held.dev(),
        inode: held.ino(),
    };
    if opened != checked {
        return Err(Unremoved::Replaced);
    }
    if is_mount_root(&root) {
        return Err(Unremoved::MountPoint);
    }
    if let Some(parent) = path.parent() {
        rustix::fs::access(parent, Access::WRITE_OK | Access::EXEC_OK)
            .map_err(|error| Unremoved::Held(parent.to_owned(), error.into()))?;
    }
    let Some(mount) = mount_of(&root) else {
        return Err(Unremoved::UnknownMount(path.to_owned()));
    };
    let within = Within {
        device: held.dev(),
        mount,
    };
    within.empty(&root, path)?;
    // The descriptor stays open until the directory is gone, so that its
    // inode cannot be reused for an entry put at the path meanwhile.
    let removed = remove_entry(path, opened, Entry::Directory);
    drop(root);
    removed
}

/// Removes the entry at `path`, of the kind `entry`, where it is still the
/// one `expected` names.
///
/// The entry is moved first, by its name, to a name of its own in the same
/// directory, and removed there only once it is read there as that entry:
/// whatever was at the path instead is put back where it was found, whole,
/// and nothing is removed. Nothing that holds the path meanwhile is replaced
/// by that ([`RenameFlags::NOREPLACE`]).
pub fn remove_entry(path: &Path, expected: FileId, entry: Entry) -> Result<(), Unremoved> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(Unremoved::Refused(
            path.to_owned(),
            std::io::ErrorKind::InvalidInput.into(),
        ));
    };
    let aside = parent.join(aside_name(name));
    match std::fs::symlink_metadata(&aside) {
        Err(absent) if absent.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => {
            return Err(Unremoved::Refused(
                aside,
                std::io::ErrorKind::AlreadyExists.into(),
            ));
        }
        Err(error) => return Err(Unremoved::Refused(aside, error)),
    }
    match std::fs::rename(path, &aside) {
        Ok(()) => {}
        Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => {
            return Err(Unremoved::MovedAway);
        }
        Err(error) => return Err(Unremoved::Refused(path.to_owned(), error)),
    }
    let moved = std::fs::symlink_metadata(&aside).is_ok_and(|found| {
        found.dev() == expected.device
            && found.ino() == expected.inode
            && entry.is(found.file_type())
    });
    if !moved {
        return Err(Unremoved::PutBack(put_back(&aside, path).err()));
    }
    let flags = match entry {
        Entry::Directory => AtFlags::REMOVEDIR,
        Entry::SymbolicLink => AtFlags::empty(),
    };
    // A window remains between the read above and this unlink: a process of
    // the same user that watches this directory can swap its own entry in at
    // the private name, and the unlink then removes that entry, so that
    // process loses its file. No order of renames and unlinks by name closes it.
    if let Err(error) = rustix::fs::unlinkat(CWD, &aside, flags) {
        let at = put_back(&aside, path).map_or_else(|left| left, |()| path.to_owned());
        return Err(Unremoved::Refused(at, error.into()));
    }
    match std::fs::symlink_metadata(&aside) {
        Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(Unremoved::StillThere),
    }
}

/// A name for an entry of `name`'s directory while it is removed: this
/// process's, and no other's.
fn aside_name(name: &OsStr) -> OsString {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let mut aside = OsString::from(format!(".knives-removing-{}-{nanos}-", std::process::id()));
    // Enough of the name to say what it was, within any file name's limit.
    let name = name.as_bytes();
    aside.push(OsStr::from_bytes(name.get(..64).unwrap_or(name)));
    aside
}

/// Moves what is at `aside` back to `path`, where nothing took `path`
/// meanwhile; `Err` holds where it is left.
fn put_back(aside: &Path, path: &Path) -> Result<(), PathBuf> {
    rustix::fs::renameat_with(CWD, aside, CWD, path, RenameFlags::NOREPLACE)
        .map_err(|_| aside.to_owned())
}

/// The filesystem and mount that a removal stays on.
struct Within {
    device: u64,
    mount: u64,
}

impl Within {
    /// Removes all that is in `directory`, which is at `path`.
    fn empty(&self, directory: &File, path: &Path) -> Result<(), Unremoved> {
        for (name, kind) in entries(directory).map_err(refused(path))? {
            let at = path.join(OsStr::from_bytes(name.as_bytes()));
            let kind = match kind {
                FileType::Unknown => {
                    rustix::fs::statat(directory, &name, AtFlags::SYMLINK_NOFOLLOW)
                        .map(|found| FileType::from_raw_mode(found.st_mode))
                        .map_err(|error| Unremoved::Refused(at.clone(), error.into()))?
                }
                known => known,
            };
            let removed = if kind == FileType::Directory {
                let inner = rustix::fs::openat(
                    directory,
                    &name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map(File::from)
                .map_err(|error| Unremoved::Refused(at.clone(), error.into()))?;
                let found = inner.metadata().map_err(refused(&at))?;
                let Some(mount) = mount_of(&inner) else {
                    return Err(Unremoved::UnknownMount(at));
                };
                if found.dev() != self.device || mount != self.mount {
                    return Err(Unremoved::Mount(at));
                }
                self.empty(&inner, &at)?;
                drop(inner);
                rustix::fs::unlinkat(directory, &name, AtFlags::REMOVEDIR)
            } else {
                rustix::fs::unlinkat(directory, &name, AtFlags::empty())
            };
            removed.map_err(|error| Unremoved::Refused(at, error.into()))?;
        }
        Ok(())
    }
}

/// The names in `directory` other than `.` and `..`, each with the type the
/// directory records for it.
fn entries(directory: &File) -> std::io::Result<Vec<(CString, FileType)>> {
    let mut found = Vec::new();
    for entry in Dir::read_from(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if name != c"." && name != c".." {
            found.push((name.to_owned(), entry.file_type()));
        }
    }
    Ok(found)
}

/// The ID of the mount `file` is on, where the kernel says: `statx` from
/// Linux 5.8, else the descriptor's `/proc/self/fdinfo` entry, from Linux
/// 3.15, which gives the same ID. Two mounts of one filesystem share a
/// device; only this tells them apart.
fn mount_of(file: &File) -> Option<u64> {
    rustix::fs::statx(file, c"", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)
        .ok()
        .filter(|found| found.stx_mask & StatxFlags::MNT_ID.bits() != 0)
        .map(|found| found.stx_mnt_id)
        .or_else(|| {
            let fdinfo = format!("/proc/self/fdinfo/{}", file.as_raw_fd());
            mount_in_fdinfo(&std::fs::read_to_string(fdinfo).ok()?)
        })
}

/// The `mnt_id:` a `/proc/<pid>/fdinfo/<fd>` entry gives.
fn mount_in_fdinfo(fdinfo: &str) -> Option<u64> {
    fdinfo
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .and_then(|id| id.trim().parse().ok())
}

/// Whether `file` is the root of a mount, where the kernel says (`statx`,
/// from Linux 5.8): a bind mount of a directory on itself shares its device
/// and inode with what it covers.
fn is_mount_root(file: &File) -> bool {
    rustix::fs::statx(file, c"", AtFlags::EMPTY_PATH, StatxFlags::BASIC_STATS).is_ok_and(|found| {
        found
            .stx_attributes_mask
            .contains(StatxAttributes::MOUNT_ROOT)
            && found.stx_attributes.contains(StatxAttributes::MOUNT_ROOT)
    })
}

/// The error of a step at `path`, as an [`Unremoved`].
fn refused(path: &Path) -> impl FnOnce(std::io::Error) -> Unremoved + '_ {
    move |error| Unremoved::Refused(path.to_owned(), error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id_of(path: &Path) -> FileId {
        FileId::of(path).expect("read the directory")
    }

    #[test]
    fn the_checked_directory_goes_with_all_that_is_in_it() {
        // Given: a directory with a file, a nested directory and a symbolic
        // link to a directory outside it
        let scratch = tempfile::tempdir().expect("scratch");
        let outside = scratch.path().join("outside");
        std::fs::create_dir(&outside).expect("outside");
        std::fs::write(outside.join("kept.txt"), "kept\n").expect("kept");
        let tree = scratch.path().join("tree");
        std::fs::create_dir_all(tree.join("a/b")).expect("tree");
        std::fs::write(tree.join("a/b/file.txt"), "x\n").expect("file");
        std::os::unix::fs::symlink(&outside, tree.join("link")).expect("link");
        let checked = id_of(&tree);

        // When: it is removed as the directory checked
        let removed = remove_checked(&tree, checked);

        // Then: it is gone, and the link went without what it leads to
        assert!(removed.is_ok(), "{removed:?}");
        assert!(std::fs::symlink_metadata(&tree).is_err());
        assert!(outside.join("kept.txt").is_file());
    }

    #[test]
    fn a_directory_put_in_place_of_the_checked_one_is_left_whole() {
        // Given: a directory checked, then moved away, and another put at its
        // path
        let scratch = tempfile::tempdir().expect("scratch");
        let tree = scratch.path().join("tree");
        std::fs::create_dir(&tree).expect("tree");
        let checked = id_of(&tree);
        std::fs::rename(&tree, scratch.path().join("moved")).expect("move");
        std::fs::create_dir(&tree).expect("replacement");
        std::fs::write(tree.join("sentinel"), "theirs\n").expect("sentinel");

        // When: the path is removed as the directory checked
        let removed = remove_checked(&tree, checked);

        // Then: nothing in the replacement was removed
        assert!(matches!(removed, Err(Unremoved::Replaced)), "{removed:?}");
        assert!(tree.join("sentinel").is_file());
        assert!(scratch.path().join("moved").is_dir());
    }

    #[test]
    fn a_symbolic_link_at_the_path_is_not_followed() {
        // Given: a link at the path to the checked directory
        let scratch = tempfile::tempdir().expect("scratch");
        let tree = scratch.path().join("tree");
        std::fs::create_dir(&tree).expect("tree");
        std::fs::write(tree.join("file.txt"), "x\n").expect("file");
        let link = scratch.path().join("link");
        std::os::unix::fs::symlink(&tree, &link).expect("link");

        // When: the link's path is removed as that directory
        let removed = remove_checked(&link, id_of(&tree));

        // Then: nothing was removed
        assert!(
            matches!(removed, Err(Unremoved::Refused(..))),
            "{removed:?}"
        );
        assert!(tree.join("file.txt").is_file());
    }

    #[test]
    fn the_mount_id_is_read_from_a_descriptors_fdinfo() {
        // Given: an fdinfo entry as Linux writes it, and one with no mount ID
        let fdinfo = "pos:\t0\nflags:\t02304000\nmnt_id:\t412\nino:\t1846\n";

        // Then: the mount ID is read from the first, and none from the second
        assert_eq!(mount_in_fdinfo(fdinfo), Some(412));
        assert_eq!(mount_in_fdinfo("pos:\t0\nflags:\t02\n"), None);
    }

    #[test]
    fn this_processes_fdinfo_names_the_mount_statx_names() {
        // Given: a directory opened here
        let scratch = tempfile::tempdir().expect("scratch");
        let opened = File::open(scratch.path()).expect("open");

        // When: its mount is read from `statx` and from its fdinfo entry
        let from_statx = rustix::fs::statx(&opened, c"", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)
            .ok()
            .filter(|found| found.stx_mask & StatxFlags::MNT_ID.bits() != 0)
            .map(|found| found.stx_mnt_id);
        let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", opened.as_raw_fd()))
            .expect("read fdinfo");

        // Then: both give one ID
        assert!(from_statx.is_some());
        assert_eq!(mount_in_fdinfo(&fdinfo), from_statx);
    }

    #[test]
    fn an_entry_put_in_place_of_the_checked_one_is_put_back_whole() {
        // Given: an empty directory checked, then moved away, and another,
        // with a file in it, put at its path
        let scratch = tempfile::tempdir().expect("scratch");
        let tree = scratch.path().join("tree");
        std::fs::create_dir(&tree).expect("tree");
        let checked = id_of(&tree);
        std::fs::rename(&tree, scratch.path().join("moved")).expect("move");
        std::fs::create_dir(&tree).expect("replacement");
        std::fs::write(tree.join("sentinel"), "theirs\n").expect("sentinel");

        // When: the path is removed by its name as the directory checked
        let removed = remove_entry(&tree, checked, Entry::Directory);

        // Then: the replacement is back at the path, whole, and nothing else
        // was left beside it
        assert!(
            matches!(removed, Err(Unremoved::PutBack(None))),
            "{removed:?}"
        );
        assert!(tree.join("sentinel").is_file());
        let names: Vec<_> = std::fs::read_dir(scratch.path())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    #[test]
    fn a_file_put_in_place_of_a_checked_link_is_put_back() {
        // Given: a symbolic link checked, then replaced by a regular file
        let scratch = tempfile::tempdir().expect("scratch");
        let link = scratch.path().join("link");
        std::os::unix::fs::symlink(scratch.path(), &link).expect("link");
        let found = std::fs::symlink_metadata(&link).expect("read the link");
        let checked = FileId {
            device: found.dev(),
            inode: found.ino(),
        };
        std::fs::remove_file(&link).expect("remove the link");
        std::fs::write(&link, "theirs\n").expect("file");

        // When: the link is removed as the one checked
        let removed = remove_entry(&link, checked, Entry::SymbolicLink);

        // Then: the file is back where it was
        assert!(
            matches!(removed, Err(Unremoved::PutBack(None))),
            "{removed:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&link).expect("read the file"),
            "theirs\n"
        );
    }

    #[test]
    fn the_checked_link_goes_and_what_it_leads_to_stays() {
        // Given: a symbolic link to a directory with a file
        let scratch = tempfile::tempdir().expect("scratch");
        let target = scratch.path().join("target");
        std::fs::create_dir(&target).expect("target");
        std::fs::write(target.join("kept.txt"), "kept\n").expect("kept");
        let link = scratch.path().join("link");
        std::os::unix::fs::symlink(&target, &link).expect("link");
        let found = std::fs::symlink_metadata(&link).expect("read the link");
        let checked = FileId {
            device: found.dev(),
            inode: found.ino(),
        };

        // When: the link is removed as the one checked
        let removed = remove_entry(&link, checked, Entry::SymbolicLink);

        // Then: the link is gone and the directory whole
        assert!(removed.is_ok(), "{removed:?}");
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(target.join("kept.txt").is_file());
    }
}
