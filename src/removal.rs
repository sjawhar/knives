//! Removing a directory tree only where it is the directory that was checked.
//!
//! A directory checked by its path and then removed by its path can be
//! replaced in between: the removal then deletes whatever was put there.
//! [`remove_checked`] opens the path once, without following a symbolic link
//! at its end, and holds the directory it opened: it removes nothing unless
//! that is the checked directory, by device and inode, and it removes what is
//! in it relative to the held descriptor, so no later change to the path
//! redirects the removal. It never enters another mount, and it removes
//! nothing where the directory itself could not go after what is in it.

use std::ffi::{CString, OsStr};
use std::fs::File;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use rustix::fs::{Access, AtFlags, Dir, FileType, Mode, OFlags, StatxAttributes, StatxFlags};

use crate::spelling::FileId;

/// Why [`remove_checked`] left a directory, whole or in part.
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
    /// names it, so the directory, now empty, is left where it is.
    MovedAway,
    /// A directory inside, at this path, is on another mount: the removal
    /// does not enter it, and what it removed before stays removed.
    Mount(PathBuf),
    /// The system refused a step, at this path.
    Refused(PathBuf, std::io::Error),
    /// The path still names the directory after its removal.
    StillThere,
}

/// Removes the directory at `path`, all that is in it first, where it is the
/// directory `checked` names.
///
/// Nothing is removed where the directory itself could not go once empty: a
/// mount point, or a directory in one this process may not write. The
/// directory goes by its path once it is empty, and only while that path
/// still names it: a directory put there since is left alone.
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
    let within = Within {
        device: held.dev(),
        mount: mount_of(&root),
    };
    within.empty(&root, path)?;
    drop(root);
    match std::fs::symlink_metadata(path) {
        Ok(now) if now.dev() == opened.device && now.ino() == opened.inode => {}
        Ok(_) => return Err(Unremoved::MovedAway),
        Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => {
            return Err(Unremoved::MovedAway);
        }
        Err(error) => return Err(Unremoved::Refused(path.to_owned(), error)),
    }
    std::fs::remove_dir(path).map_err(refused(path))?;
    match std::fs::symlink_metadata(path) {
        Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(Unremoved::StillThere),
    }
}

/// The filesystem, and the mount where the kernel says which, that a removal
/// stays on.
struct Within {
    device: u64,
    mount: Option<u64>,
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
                let elsewhere = matches!(
                    (self.mount, mount_of(&inner)),
                    (Some(outer), Some(inner)) if outer != inner
                );
                if found.dev() != self.device || elsewhere {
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

/// The ID of the mount `file` is on, where the kernel says (`statx`, from
/// Linux 5.8). Two mounts of one filesystem share a device; only this tells
/// them apart.
fn mount_of(file: &File) -> Option<u64> {
    let found = rustix::fs::statx(file, c"", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID).ok()?;
    (found.stx_mask & StatxFlags::MNT_ID.bits() != 0).then_some(found.stx_mnt_id)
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
}
