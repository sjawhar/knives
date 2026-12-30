//! One spelling for a directory that the mount table shows at more than one
//! path.
//!
//! A bind mount shows part of a filesystem at a second path, and resolving
//! symbolic links does not join the two spellings: neither holds a link. They
//! differ above the mount point. Where `/data/src` is bind-mounted at `~/src`,
//! a clone at `/data/src/x` is also `~/src/x`, and `..` of the second is `~`,
//! not `/data`. jj records a workspace's path relative to the repository as the
//! process that added the workspace spelled it, so one record names
//! `/data/worktrees/x/a` read through one spelling of the clone and
//! `~/worktrees/x/a` read through the other, and a path that knives compares
//! with another names the same directory only if both are spelled alike.
//! [`canonical`] picks that one spelling: resolved through symbolic links, then
//! read through the mount that shows the most of the filesystem.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// `path` resolved through symbolic links, then read through the mount that
/// shows the most of its filesystem.
///
/// Of the mounts the directory is visible through, that is the one whose root
/// is nearest the filesystem's own ([`Path::canonicalize`] alone resolves only
/// links). Where the mount table cannot be read, or shows the directory at no
/// other path, it is the resolved path itself.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    let physical = path.canonicalize()?;
    Ok(spellings_of(&physical)
        .into_iter()
        .next()
        .unwrap_or(physical))
}

/// Every path the mount table shows `path` at, [`canonical`] first; empty
/// where `path` cannot be resolved.
///
/// A path the kernel reports for another process (its working directory, a
/// file it holds open) is spelled the way that process reached it, so a
/// question of whether it is inside a directory has to be asked of every
/// spelling of the directory.
pub fn every(path: &Path) -> Vec<PathBuf> {
    path.canonicalize()
        .map(|physical| spellings_of(&physical))
        .unwrap_or_default()
}

/// A directory's identity on this machine: its device and inode, which every
/// spelling of it shares and a copy of it does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    pub device: u64,
    pub inode: u64,
}

impl FileId {
    /// What `path` names, through symbolic links; `None` where it cannot be
    /// read.
    pub fn of(path: &Path) -> Option<Self> {
        std::fs::metadata(path).ok().map(|found| Self {
            device: found.dev(),
            inode: found.ino(),
        })
    }

    /// Whether `one` and `other` name one directory: equal as written, or
    /// the same device and inode. A spelling can miss where the mount table
    /// cannot be read; the inode does not.
    pub fn same(one: &Path, other: &Path) -> bool {
        one == other || Self::of(one).is_some_and(|id| Self::of(other) == Some(id))
    }
}

/// The spellings of `physical`, a path with no symbolic link in it, from this
/// process's mount table; `physical` alone where the table cannot be read.
fn spellings_of(physical: &Path) -> Vec<PathBuf> {
    let (Ok(table), Ok(target)) = (
        std::fs::read_to_string("/proc/self/mountinfo"),
        std::fs::metadata(physical),
    ) else {
        return vec![physical.to_owned()];
    };
    spelled(physical, &table, &|candidate| {
        std::fs::metadata(candidate)
            .is_ok_and(|found| found.dev() == target.dev() && found.ino() == target.ino())
    })
}

/// The mount points at or below `path`, other than that of the mount `path`
/// is reached through.
///
/// These are what a recursive removal of `path` would descend into, and so
/// delete the files of another filesystem or of another directory bound
/// there. A mount that a later mount hides is listed too: the table alone
/// does not say which files lie under it.
///
/// Empty where the system keeps no mount table (`/proc` absent); `Err`
/// where `path` cannot be resolved or the table cannot be read.
pub fn mounts_within(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    let physical = path.canonicalize()?;
    match std::fs::read_to_string("/proc/self/mountinfo") {
        Ok(table) => Ok(within(&physical, &table)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// The mount points at, above or below `path` that a later mount covers.
///
/// No path reaches such a mount any more: a mount made later at the same
/// point or above it covers it. A directory recorded under such a mount can
/// be missing from `path` and still be on disk, out of this process's sight.
///
/// `path` need not exist: the part of it that does is resolved through
/// symbolic links. Empty where the table does not say which mount covers
/// which; `Err` where it cannot be read ([`mount_table`]), as then nothing
/// says whether a mount covers the path.
pub fn covered_mounts(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    Ok(covered(&resolved_as_far_as_exists(path), &mount_table()?))
}

/// This process's mount table, `/proc/self/mountinfo`; `Err` where it
/// cannot be read, `/proc` absent or covered included.
fn mount_table() -> std::io::Result<String> {
    std::fs::read_to_string("/proc/self/mountinfo")
}

/// Where a path lies on the filesystem that holds it, as this process's
/// mount table maps it: the filesystem, and the path from its root.
///
/// Every spelling of a directory shares it, in another mount namespace too.
/// A mount made since at or above the path changes it: the path then leads
/// into what that mount shows, and what lay there before is covered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    /// The filesystem, as `major:minor`.
    pub device: String,
    /// The path from the filesystem's root.
    pub path: PathBuf,
}

/// Where `path` lies on its filesystem ([`Placement`]), with the point of
/// the mount it is reached through ([`holder_of`]).
///
/// `path` need not exist: the symbolic links in as much of it as exists are
/// resolved ([`resolved_as_far_as_exists`]), so a link that now stands where
/// a mount stood, to the same place, leaves the placement as it was. `None`
/// where the table holds no mount above `path`; `Err` where it cannot be
/// read ([`mount_table`]).
pub fn placement(path: &Path) -> std::io::Result<Option<(Placement, PathBuf)>> {
    Ok(placed(&resolved_as_far_as_exists(path), &mount_table()?))
}

/// [`placement`], read from `table`.
fn placed(path: &Path, table: &str) -> Option<(Placement, PathBuf)> {
    let mounts: Vec<Mount> = table.lines().filter_map(parse).collect();
    let holder = holder_of(&mounts, path)?;
    let below = path.strip_prefix(&holder.point).ok()?;
    let within = if below.as_os_str().is_empty() {
        holder.root.clone()
    } else {
        holder.root.join(below)
    };
    Some((
        Placement {
            device: holder.device.clone(),
            path: within,
        },
        holder.point.clone(),
    ))
}

/// `path` with its longest existing ancestor resolved through symbolic
/// links and the rest of it appended as written.
fn resolved_as_far_as_exists(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(resolved) = existing.canonicalize() {
            return rest
                .iter()
                .rev()
                .fold(resolved, |resolved, name| resolved.join(name));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// One line of a mount table (`/proc/<pid>/mountinfo`, proc(5)), as far as a
/// spelling needs it.
#[derive(Debug)]
struct Mount {
    /// The mount's own ID, unique within the table.
    id: u64,
    /// The ID of the mount it was mounted on: the one it covers at
    /// [`Self::point`], which a later mount at the same point covers in turn.
    parent: u64,
    /// The filesystem, as `major:minor`.
    device: String,
    /// The directory of the filesystem the mount shows.
    root: PathBuf,
    /// Where the mount shows it.
    point: PathBuf,
    /// The btrfs subvolume the mount shows (its `subvol=` option), where it
    /// names one. Subvolumes share a device without being bind mounts of one
    /// another: `/home` mounting `/@home` is not to be read as a part of a
    /// mount of the whole filesystem.
    subvolume: Option<String>,
}

/// A mount table line: `id parent major:minor root point options [optional
/// fields] - type source super-options`; `None` for a line of another shape.
fn parse(line: &str) -> Option<Mount> {
    let mut fields = line.split(' ');
    let id = fields.next()?.parse().ok()?;
    let parent = fields.next()?.parse().ok()?;
    let device = fields.next()?;
    let root = unescape(fields.next()?);
    let point = unescape(fields.next()?);
    let mut after = fields.skip_while(|field| *field != "-").skip(3);
    let subvolume = after
        .next()
        .unwrap_or_default()
        .split(',')
        .find_map(|option| option.strip_prefix("subvol="))
        .map(str::to_owned);
    Some(Mount {
        id,
        parent,
        device: device.to_owned(),
        root,
        point,
        subvolume,
    })
}

/// The mount `path` is reached through, read from the tree of mounts the
/// table records: from the namespace's root mount, into each mount made on
/// it at a point on the way to `path`. Of two such mounts on one mount, the
/// one with the shorter point covers the other's; a mount made on a mount
/// at its very point covers that mount whole. `None` where the table holds
/// no root mount (a table cut short, or one written by hand).
///
/// The longest point above `path` is not the answer: a mount made later at
/// a point above it hides it, and the table still lists the hidden one.
fn serving<'m>(mounts: &'m [Mount], path: &Path) -> Option<&'m Mount> {
    let root = Path::new("/");
    let mut current = mounts.iter().find(|mount| {
        mount.point == root
            && (mount.parent == mount.id || !mounts.iter().any(|other| other.id == mount.parent))
    })?;
    // A tree has no cycle, but a table written by hand can: each step goes
    // one mount deeper, so no walk is longer than the table.
    for _ in 0..mounts.len() {
        let under = current.id;
        let next = mounts
            .iter()
            .rev()
            .filter(|mount| {
                mount.parent == under && mount.id != under && path.starts_with(&mount.point)
            })
            .min_by_key(|mount| mount.point.components().count());
        match next {
            Some(next) => current = next,
            None => break,
        }
    }
    Some(current)
}

/// [`serving`], else, for a table that records no tree, the mount with the
/// deepest point above `path`, the latest where mounts are stacked.
fn holder_of<'m>(mounts: &'m [Mount], path: &Path) -> Option<&'m Mount> {
    serving(mounts, path).or_else(|| {
        mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.point))
            .max_by_key(|mount| mount.point.components().count())
    })
}

/// The points of the mounts in `table` at or below `physical`, other than
/// the one that serves `physical` itself ([`holder_of`]).
fn within(physical: &Path, table: &str) -> Vec<PathBuf> {
    let mounts: Vec<Mount> = table.lines().filter_map(parse).collect();
    let reached_through = holder_of(&mounts, physical).map(|mount| mount.id);
    mounts
        .iter()
        .filter(|mount| mount.point.starts_with(physical) && Some(mount.id) != reached_through)
        .map(|mount| mount.point.clone())
        .collect()
}

/// The points of the mounts in `table` at, above or below `path` that do
/// not serve their own point ([`serving`]): each is covered whole by a later
/// mount. Empty for a table that records no tree.
fn covered(path: &Path, table: &str) -> Vec<PathBuf> {
    let mounts: Vec<Mount> = table.lines().filter_map(parse).collect();
    mounts
        .iter()
        .filter(|mount| path.starts_with(&mount.point) || mount.point.starts_with(path))
        .filter(|mount| {
            serving(&mounts, &mount.point).is_some_and(|serving| serving.id != mount.id)
        })
        .map(|mount| mount.point.clone())
        .collect()
}

/// A mount table field with its octal escapes decoded: the kernel writes a
/// space as `\040`, and a tab, a newline and a backslash the same way.
fn unescape(field: &str) -> PathBuf {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let escaped = (byte == b'\\')
            .then(|| bytes.get(at + 1..at + 4))
            .flatten()
            .filter(|digits| digits.iter().all(|digit| (b'0'..=b'7').contains(digit)))
            .and_then(|digits| {
                digits.iter().try_fold(0_u8, |value, digit| {
                    value.checked_mul(8)?.checked_add(digit - b'0')
                })
            });
        if let Some(value) = escaped {
            decoded.push(value);
            at += 4;
        } else {
            decoded.push(byte);
            at += 1;
        }
    }
    PathBuf::from(OsString::from_vec(decoded))
}

/// The spellings of `physical` that the mount table `table` shows and `same`
/// confirms name the directory `physical` names, the canonical one first,
/// `physical` among them.
///
/// The mount `physical` is on is the one it is reached through ([`holder_of`]).
/// Every mount of the same filesystem (and subvolume) whose root holds the
/// directory shows it too, at its own point. The canonical spelling is read
/// through the mount whose root is nearest the filesystem's, then the one
/// with the shortest point, then the first in byte order. `same` guards each
/// spelling against a mount hidden by a later one, which the table still
/// lists.
fn spelled(physical: &Path, table: &str, same: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mounts: Vec<Mount> = table.lines().filter_map(parse).collect();
    let Some((holder, below)) = holder_of(&mounts, physical)
        .and_then(|mount| Some((mount, physical.strip_prefix(&mount.point).ok()?)))
    else {
        return vec![physical.to_owned()];
    };
    let inside = holder.root.join(below);
    let mut found: Vec<(usize, PathBuf)> = mounts
        .iter()
        .filter(|mount| mount.device == holder.device && mount.subvolume == holder.subvolume)
        .filter_map(|mount| {
            let rest = inside.strip_prefix(&mount.root).ok()?;
            let spelling = if rest.as_os_str().is_empty() {
                mount.point.clone()
            } else {
                mount.point.join(rest)
            };
            (spelling == physical || same(&spelling))
                .then(|| (mount.root.components().count(), spelling))
        })
        .collect();
    found.push((usize::MAX, physical.to_owned()));
    found.sort_by(|(depth, spelling), (other_depth, other)| {
        depth
            .cmp(other_depth)
            .then_with(|| {
                spelling
                    .components()
                    .count()
                    .cmp(&other.components().count())
            })
            .then_with(|| spelling.cmp(other))
    });
    let mut spellings: Vec<PathBuf> = Vec::with_capacity(found.len());
    for (_, spelling) in found {
        if !spellings.contains(&spelling) {
            spellings.push(spelling);
        }
    }
    spellings
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A container's table: a data disk mounted whole at `/data`, and its
    /// `/src` bind-mounted at `/home/u/src`.
    const CONTAINER: &str = "\
1078 1077 0:263 / / rw,relatime - overlay overlay rw
1101 1078 253:16 / /data rw,relatime - ext4 /dev/sdb1 rw
1102 1078 253:16 /src /home/u/src rw,relatime - ext4 /dev/sdb1 rw
1103 1078 253:16 /.cache /data/.cache rw,relatime - ext4 /dev/sdb1 rw
";

    fn every_path_exists(_: &Path) -> bool {
        true
    }

    #[test]
    fn a_clone_on_a_bind_mount_is_spelled_through_the_whole_filesystem() {
        // Given: the clone reached through the bind mount, and through the
        // mount of the whole disk
        let through_bind = Path::new("/home/u/src/tool");
        let through_disk = Path::new("/data/src/tool");

        // When: each is spelled
        // Then: both are the whole disk's spelling first, then the bind's
        let expected = vec![through_disk.to_owned(), through_bind.to_owned()];
        assert_eq!(
            spelled(through_bind, CONTAINER, &every_path_exists),
            expected
        );
        assert_eq!(
            spelled(through_disk, CONTAINER, &every_path_exists),
            expected
        );
    }

    #[test]
    fn a_directory_outside_every_bind_mount_has_one_spelling() {
        // Given: a workspace on the work disk, outside the bind-mounted `/src`
        let workspace = Path::new("/data/worktrees/tool/feat-a");

        // When: it is spelled
        // Then: it is its only spelling, and a directory on another filesystem
        // is unchanged too
        assert_eq!(
            spelled(workspace, CONTAINER, &every_path_exists),
            vec![workspace.to_owned()]
        );
        assert_eq!(
            spelled(Path::new("/home/u/notes"), CONTAINER, &every_path_exists),
            vec![PathBuf::from("/home/u/notes")]
        );
    }

    #[test]
    fn a_spelling_the_directory_is_not_at_is_left_out() {
        // Given: a table that still lists the whole disk's mount, but at
        // `/data` something else now hides it
        let through_bind = Path::new("/home/u/src/tool");

        // When: it is spelled, the hidden spelling naming another directory
        let spellings = spelled(through_bind, CONTAINER, &|candidate| {
            candidate == through_bind
        });

        // Then: the bind's own spelling is all there is
        assert_eq!(spellings, vec![through_bind.to_owned()]);
    }

    #[test]
    fn btrfs_subvolumes_are_not_read_as_bind_mounts_of_the_whole_filesystem() {
        // Given: `/home` mounting subvolume `/@home`, and the top-level
        // subvolume mounted at `/mnt/pool`: one device, root `/` for the latter
        let table = "\
30 1 0:31 /@ / rw - btrfs /dev/nvme0n1p2 rw,subvolid=256,subvol=/@
31 30 0:31 /@home /home rw - btrfs /dev/nvme0n1p2 rw,subvolid=257,subvol=/@home
32 30 0:31 / /mnt/pool rw - btrfs /dev/nvme0n1p2 rw,subvolid=5,subvol=/
";
        let clone = Path::new("/home/u/src/tool");

        // When: a clone under `/home` is spelled
        // Then: it keeps its spelling; `/mnt/pool/@home/...` is not offered
        assert_eq!(
            spelled(clone, table, &every_path_exists),
            vec![clone.to_owned()]
        );
    }

    #[test]
    fn a_bind_mount_within_one_subvolume_is_still_joined() {
        // Given: a directory of subvolume `/@home` bind-mounted elsewhere
        let table = "\
31 30 0:31 /@home /home rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
40 30 0:31 /@home/u/src /srv/src rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
";

        // When: the bind's spelling of a clone is spelled
        // Then: the subvolume mount's spelling comes first
        assert_eq!(
            spelled(Path::new("/srv/src/tool"), table, &every_path_exists),
            vec![
                PathBuf::from("/home/u/src/tool"),
                PathBuf::from("/srv/src/tool")
            ]
        );
    }

    #[test]
    fn the_latest_of_stacked_mounts_holds_the_path() {
        // Given: a second filesystem mounted over `/home/u/src`, after
        // the bind mount of the work disk there
        let table = format!(
            "{CONTAINER}1200 1102 0:99 / /home/u/src rw - tmpfs tmpfs rw\n\
             1201 1078 0:99 / /scratch rw - tmpfs tmpfs rw\n"
        );

        // When: a path under the stack is spelled
        // Then: it is the top filesystem's, which `/scratch` also shows; the
        // work disk under it is not consulted
        assert_eq!(
            spelled(Path::new("/home/u/src/tool"), &table, &every_path_exists),
            vec![
                PathBuf::from("/scratch/tool"),
                PathBuf::from("/home/u/src/tool")
            ]
        );
    }

    #[test]
    fn a_mount_made_over_a_parent_moves_where_a_path_lies() {
        // Given: a workspace on the work disk, and the same table with an
        // empty directory of that disk then bound over the workspace's parent
        let workspace = Path::new("/data/worktrees/tool/feat-a");
        let covered =
            format!("{CONTAINER}1300 1101 253:16 /empty /data/worktrees rw - ext4 /dev/sdb1 rw\n");
        let lies = |device: &str, path: &str, point: &str| {
            Some((
                Placement {
                    device: device.to_owned(),
                    path: PathBuf::from(path),
                },
                PathBuf::from(point),
            ))
        };

        // When: where it lies is read from each table
        // Then: first at its own path on the disk, through `/data`; then in
        // the empty directory, through the mount made over its parent
        assert_eq!(
            placed(workspace, CONTAINER),
            lies("253:16", "/worktrees/tool/feat-a", "/data")
        );
        assert_eq!(
            placed(workspace, &covered),
            lies("253:16", "/empty/tool/feat-a", "/data/worktrees")
        );
        // ... and a clone lies at one place through either of its spellings
        assert_eq!(
            placed(Path::new("/home/u/src/tool"), CONTAINER).map(|(lies, _)| lies),
            placed(Path::new("/data/src/tool"), CONTAINER).map(|(lies, _)| lies)
        );
    }

    #[test]
    fn a_mount_a_later_mount_hides_does_not_hold_the_path() {
        // Given: a directory mounted at `/home/u/src/work`, then covered by
        // the bind mount of the work disk's `/src` at `/home/u/src`; the
        // table still lists the hidden mount, at the longer point
        let table = "\
1078 1077 0:263 / / rw,relatime - overlay overlay rw
1101 1078 253:16 / /data rw,relatime - ext4 /dev/sdb1 rw
1104 1078 253:16 /decoy /home/u/src/work rw,relatime - ext4 /dev/sdb1 rw
1102 1078 253:16 /src /home/u/src rw,relatime - ext4 /dev/sdb1 rw
";
        let clone = Path::new("/home/u/src/work");

        // When: the clone, which the covering bind shows, is spelled
        let spellings = spelled(clone, table, &|candidate| {
            candidate == Path::new("/data/src/work") || candidate == clone
        });

        // Then: it is read through the bind that serves it, not through the
        // hidden mount at the longer point
        assert_eq!(
            spellings,
            vec![PathBuf::from("/data/src/work"), clone.to_owned()]
        );
    }

    #[test]
    fn the_mounts_within_a_directory_are_those_at_or_below_it() {
        // Given: a workspace on the work disk, a directory of another owner
        // bound at `nested` inside it, a mount beside it, and the workspace's
        // own disk mounted above it
        let table = format!(
            "{CONTAINER}1300 1101 253:16 /other /data/ws/feat-a/nested rw - ext4 /dev/sdb1 rw\n\
             1301 1101 0:99 / /data/ws/feat-b rw - tmpfs tmpfs rw\n"
        );

        // When: the mounts within the workspace are listed
        // Then: the one bound inside it is, and neither the disk it is
        // reached through nor the mount beside it
        assert_eq!(
            within(Path::new("/data/ws/feat-a"), &table),
            vec![PathBuf::from("/data/ws/feat-a/nested")]
        );
        assert_eq!(
            within(Path::new("/data/ws/feat-c"), &table),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn a_directory_that_is_its_own_mount_point_has_no_mount_within_it() {
        // Given: a workspace bind-mounted at its own path, and a second
        // mount stacked under the first at that point
        let table = format!(
            "{CONTAINER}1300 1101 253:16 /ws/feat-a /data/ws/feat-a rw - ext4 /dev/sdb1 rw\n"
        );
        let stacked = format!("{table}1301 1300 0:99 / /data/ws/feat-a rw - tmpfs tmpfs rw\n");

        // When: the mounts within it are listed
        // Then: the mount it is reached through is not one of them, but the
        // one that mount now covers is
        assert_eq!(
            within(Path::new("/data/ws/feat-a"), &table),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            within(Path::new("/data/ws/feat-a"), &stacked),
            vec![PathBuf::from("/data/ws/feat-a")]
        );
    }

    #[test]
    fn a_mount_covered_whole_by_a_later_one_is_named_for_a_path_under_it() {
        // Given: the workspace root bound at `/data/ws`, then another
        // directory bound at the same point, over it
        let table = format!(
            "{CONTAINER}1300 1101 253:16 /ws /data/ws rw - ext4 /dev/sdb1 rw\n\
             1301 1300 253:16 /empty /data/ws rw - ext4 /dev/sdb1 rw\n"
        );

        // When: the mounts covering a workspace path under it are listed
        // Then: the covered bind is named, and nothing in the plain table
        assert_eq!(
            covered(Path::new("/data/ws/feat-a"), &table),
            vec![PathBuf::from("/data/ws")]
        );
        assert_eq!(
            covered(Path::new("/data/ws/feat-a"), CONTAINER),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            covered(Path::new("/home/u/src/tool"), CONTAINER),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn escaped_characters_in_mount_points_are_decoded() {
        // Given: a bind mount whose point holds a space, a tab and a backslash
        let table = "\
1 0 8:1 / /data rw - ext4 /dev/sda1 rw
2 0 8:1 /my\\040src /home/u/my\\011src\\134x rw - ext4 /dev/sda1 rw
";

        // When: a path under it is spelled
        // Then: the decoded spellings come out
        assert_eq!(
            spelled(
                Path::new("/home/u/my\tsrc\\x/tool"),
                table,
                &every_path_exists
            ),
            vec![
                PathBuf::from("/data/my src/tool"),
                PathBuf::from("/home/u/my\tsrc\\x/tool")
            ]
        );
    }

    #[test]
    fn a_table_that_cannot_be_parsed_leaves_the_path_as_it_is() {
        // Given: a path, and a table of no mountinfo line at all
        let path = Path::new("/home/u/src/tool");

        // When: it is spelled
        // Then: the path is its own and only spelling
        assert_eq!(
            spelled(path, "not a mount table\n", &every_path_exists),
            vec![path.to_owned()]
        );
        assert_eq!(spelled(path, "", &every_path_exists), vec![path.to_owned()]);
    }

    #[test]
    fn this_process_spells_a_real_directory_as_itself_or_through_its_filesystem() {
        // Given: a real directory
        let directory = tempfile::tempdir().unwrap();

        // When: it is spelled from this process's own mount table
        let canonical = canonical(directory.path()).unwrap();
        let every = every(directory.path());

        // Then: the canonical spelling comes first among every spelling, and
        // names the same directory
        assert_eq!(every.first(), Some(&canonical));
        assert!(every.contains(&directory.path().canonicalize().unwrap()));
        let (one, other) = (
            std::fs::metadata(directory.path()).unwrap(),
            std::fs::metadata(&canonical).unwrap(),
        );
        assert_eq!((one.dev(), one.ino()), (other.dev(), other.ino()));
    }
}
