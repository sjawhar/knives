//! What one read of a fork's ledger parsed, kept for the next read, which then
//! parses only the entry files that are new or changed since, and those first
//! read within [`SETTLED`] of their write.
//!
//! An entry file is written once, under a name no other entry takes, and is
//! never rewritten ([`super::Ledger::append`], and a pull's write of a peer's
//! entry, [`crate::ledger_git::materialise`]). So a read lists the directory,
//! opens each entry file it finds as a read without a checkpoint opens it,
//! takes from the checkpoint each that is still the file an earlier read
//! parsed, unchanged ([`Stamp`]), and reads and parses only the others. An
//! open and an `fstat` of every file of a fork of twenty thousand entries took
//! 0.2 s; a read and a parse of every file of that fork took about 40 s on a
//! slow disk, under the fork's lock that every other writer of the fork waits
//! for. What this costs: a kept entry's bytes are not read again, so a read
//! error on its unchanged file (a disk's `EIO`) fails a read without the
//! checkpoint and not one with it.
//!
//! The checkpoint is a cache. A read that cannot load it, or finds that
//! another knives or a read of another directory wrote it, parses every entry;
//! one that cannot save it leaves the next read to parse them again. Deleting
//! it is always safe.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{Entry, LedgerError, Parsed, parse_bytes};
use crate::ids::UpstreamName;

/// The layout of a checkpoint file. A change to what it holds takes the next
/// number, and a checkpoint of another is not taken.
const FORMAT: u32 = 1;

/// The most a checkpoint file may hold, in bytes: twenty thousand entries
/// take a few tens of megabytes. A larger file is neither read nor written.
const MOST: u64 = 256 << 20;

/// How long before a read an entry file must have last changed for the read
/// to keep what it parsed from it ([`Stamp::settled`]): more than the
/// coarsest tick a file system stamps a file's times with, which is a second.
/// So the next read parses again an entry first read within this time of its
/// write.
const SETTLED: Duration = Duration::from_secs(5);

/// Where the checkpoint of `repo`'s ledger is kept, beside `file`.
///
/// It is under `ledger-checkpoints/` as the fork's ledger directory is under
/// `ledger/`: outside the ledger root, the ledger repositories' work tree, so
/// no sweep or pull ever reads or sends it. There it is
/// `<n>/<repo>/checkpoint.json`, `n` the count of the parts of `repo`'s name:
/// `2/acme/widgets/checkpoint.json` for a forge's `acme/widgets`, and
/// `1/scratch/checkpoint.json` for a fork kept under its registry key
/// `scratch`. So no upstream's checkpoint stands where another's needs a
/// directory, and no part of the path is longer than a part of `repo`'s name.
pub fn beside(file: &Path, repo: &UpstreamName) -> PathBuf {
    let parts: Vec<&str> = repo.as_str().split('/').collect();
    let mut path = file
        .with_file_name("ledger-checkpoints")
        .join(parts.len().to_string());
    path.extend(parts);
    path.join("checkpoint.json")
}

/// The knives whose work a checkpoint holds: its version, and the executable
/// file it runs from, whose change time a copy over it moves even where the
/// copy keeps its size and is given its modification time. Another build, a
/// patched one of the same version included, may parse a file otherwise, so
/// it takes nothing from this one's checkpoint. None where the executable
/// cannot be looked at; then no read keeps a checkpoint.
static KNIVES: LazyLock<Option<String>> = LazyLock::new(|| {
    let executable = std::fs::metadata("/proc/self/exe")
        .or_else(|_| std::env::current_exe().and_then(std::fs::metadata))
        .ok()?;
    Some(format!(
        "{} {}",
        env!("CARGO_PKG_VERSION"),
        build(&executable)
    ))
});

/// What tells one build of a version from another: its executable file's
/// device, inode, size, modification time and change time.
fn build(executable: &std::fs::Metadata) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        executable.dev(),
        executable.ino(),
        executable.size(),
        nanoseconds(executable.mtime(), executable.mtime_nsec()),
        nanoseconds(executable.ctime(), executable.ctime_nsec()),
    )
}

/// [`KNIVES`], where this knives can tell itself from another.
fn knives() -> Option<&'static str> {
    KNIVES.as_deref()
}

/// A read's checkpoint: what the read that saved it parsed, and what this
/// read changes of that.
#[derive(Debug)]
pub(super) struct Checkpoint {
    held: Held,
    /// When this read began: it reads every file it parses after this.
    read_at: SystemTime,
    /// How long before [`Checkpoint::read_at`] a file must have last changed
    /// for this read to keep it: [`SETTLED`].
    settle: Duration,
    /// Whether this read changed what [`Checkpoint::held`] holds.
    changed: bool,
}

/// What a checkpoint file holds: every entry file one read of a ledger
/// directory kept, by file name, as it parsed it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Held {
    /// [`FORMAT`] of the knives that wrote it.
    format: u32,
    /// [`knives`] of the knives that wrote it.
    knives: String,
    /// The ledger directory the entries were read from.
    ledger: PathBuf,
    entries: BTreeMap<String, Kept>,
}

/// One entry file as a read parsed it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    /// The file the read parsed, as it was when it read it.
    stamp: Stamp,
    entry: Entry,
    /// Why the entry's statement states nothing, where it does not
    /// ([`LedgerError::Statement`]); the path is the reader's to add.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unread_statement: Option<String>,
}

/// What `stat` says of an entry file, enough to tell the file at a name from
/// the one a read parsed there: another file put in its place is another
/// inode, or the same number on another device, and a write to it in place
/// moves the time it last changed, which no one can set back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stamp {
    device: u64,
    inode: u64,
    size: u64,
    /// When its bytes were last written, in nanoseconds since the epoch.
    modified: i64,
    /// When it last changed at all, its bytes, its mode or its links, in
    /// nanoseconds since the epoch.
    changed: i64,
}

impl Stamp {
    fn of(metadata: &std::fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified: nanoseconds(metadata.mtime(), metadata.mtime_nsec()),
            changed: nanoseconds(metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    /// Whether the file last changed, and was last written, at least
    /// `settled` before `read_at`. A file system stamps a file with a clock
    /// that moves on only every few milliseconds, or every second, so a write
    /// a moment after a read began can leave the file's times as the read saw
    /// them. A file that changed longer ago than that is one a later write
    /// gives later times.
    fn settled(&self, read_at: SystemTime, settled: Duration) -> bool {
        let Ok(since_epoch) = read_at.duration_since(UNIX_EPOCH) else {
            return false;
        };
        let before =
            i64::try_from(since_epoch.saturating_sub(settled).as_nanos()).unwrap_or(i64::MAX);
        self.changed < before && self.modified < before
    }
}

/// A file time of `seconds` and `nanoseconds` since the epoch, in nanoseconds.
const fn nanoseconds(seconds: i64, nanoseconds: i64) -> i64 {
    seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(nanoseconds)
}

impl Checkpoint {
    /// The checkpoint at `path` of entries read from `ledger`, for a read
    /// that begins now: one of none where there is no regular file there to
    /// read without waiting, one larger than [`MOST`], one that cannot be
    /// read, or one another knives wrote or a read of another directory
    /// wrote. None at all where this knives cannot tell itself from another
    /// ([`knives`]); then the read keeps no checkpoint.
    pub(super) fn load(path: &Path, ledger: &Path) -> Option<Self> {
        let knives = knives()?;
        let held = read_regular(path, MOST)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Held>(&bytes).ok())
            .filter(|held| held.format == FORMAT && held.knives == knives && held.ledger == ledger)
            .unwrap_or_else(|| Held {
                format: FORMAT,
                knives: knives.to_owned(),
                ledger: ledger.to_owned(),
                entries: BTreeMap::new(),
            });
        #[cfg(not(test))]
        let (read_at, settle) = (SystemTime::now(), SETTLED);
        #[cfg(test)]
        let (read_at, settle) = super::watch::clock();
        Some(Self {
            held,
            read_at,
            settle,
            changed: false,
        })
    }

    /// What the entry file `name`, at `path`, holds: what the read that
    /// saved this parsed from it, where the file there is still that one,
    /// unchanged; else what a parse of it gives, kept for the next read.
    ///
    /// The file is opened as a read without a checkpoint opens it, so this
    /// fails where that read fails to open it: it is gone, or this process
    /// may not read it. Its bytes are read only for a parse: a kept entry
    /// whose unchanged file can be opened but not read, a disk's read error,
    /// is taken where a read without a checkpoint fails.
    pub(super) fn parsed(&mut self, name: &str, path: &Path) -> Result<Parsed, LedgerError> {
        let unreadable = |reason| LedgerError::Read {
            path: path.to_owned(),
            reason,
        };
        let mut file = std::fs::File::open(path).map_err(unreadable)?;
        let before = file.metadata().ok().map(|metadata| Stamp::of(&metadata));
        if let Some(kept) = before.and_then(|stamp| {
            self.held
                .entries
                .get(name)
                .filter(|kept| kept.stamp == stamp)
        }) {
            let problem = kept
                .unread_statement
                .clone()
                .map(|detail| LedgerError::Statement {
                    path: path.to_owned(),
                    detail,
                });
            return Ok((kept.entry.clone(), problem));
        }
        #[cfg(test)]
        super::watch::seen(&super::watch::Seen::Parsing(path));
        let mut bytes = Vec::new();
        let _ = file.read_to_end(&mut bytes).map_err(unreadable)?;
        let after = file.metadata().ok().map(|metadata| Stamp::of(&metadata));
        let parsed = parse_bytes(path, &bytes)?;
        self.keep(name, before.filter(|_| before == after), &parsed);
        Ok(parsed)
    }

    /// Mutant: whether the checkpoint holds entries but not `name`.
    pub(super) fn lacks(&self, name: &str) -> bool {
        !self.held.entries.is_empty() && !self.held.entries.contains_key(name)
    }

    /// Keep what this read parsed from the entry file `name` for the next
    /// read, under `stamp`: the file's, the same before and after the read.
    /// Or forget what this held for `name`, where the file changed during the
    /// read or too shortly before it for a later change to move its times
    /// ([`Stamp::settled`]), its times could not be read, or its parse had a
    /// problem besides its statement ([`parse_bytes`] has no other): the next
    /// read parses it again.
    fn keep(&mut self, name: &str, stamp: Option<Stamp>, parsed: &Parsed) {
        let unread_statement = match &parsed.1 {
            None => Some(None),
            Some(LedgerError::Statement { detail, .. }) => Some(Some(detail.clone())),
            Some(_) => None,
        };
        let settled = stamp.filter(|stamp| stamp.settled(self.read_at, self.settle));
        if let (Some(stamp), Some(unread_statement)) = (settled, unread_statement) {
            let _ = self.held.entries.insert(
                name.to_owned(),
                Kept {
                    stamp,
                    entry: parsed.0.clone(),
                    unread_statement,
                },
            );
            self.changed = true;
        } else if self.held.entries.remove(name).is_some() {
            self.changed = true;
        }
    }

    /// Write it to `path` whole, holding only the entry files `listed` now,
    /// where that is not what the read that saved it held; or leave what is
    /// there. A checkpoint that cannot be written, or would hold more than
    /// [`MOST`], only leaves the next read to parse what this one did.
    pub(super) fn save(mut self, path: &Path, listed: &HashSet<&str>) {
        let before = self.held.entries.len();
        self.held
            .entries
            .retain(|name, _| listed.contains(name.as_str()));
        if self.changed || self.held.entries.len() != before {
            let _ = self.held.write(path, MOST);
        }
    }
}

impl Held {
    /// Write it to `path` whole, where it takes at most `most` bytes.
    fn write(&self, path: &Path, most: u64) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        if u64::try_from(bytes.len()).map_or(true, |size| size > most) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let directory = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(directory)?;
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        temporary.write_all(&bytes)?;
        temporary.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

/// The bytes of the regular file at `path`, opened without following a
/// symlink there and without waiting for a writer of a FIFO, where it holds
/// at most `most` of them.
fn read_regular(path: &Path, most: u64) -> std::io::Result<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(
            (rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOFOLLOW)
                .bits()
                .cast_signed(),
        )
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > most {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    let _ = (&file)
        .take(most.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_or(true, |read| read > most) {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}
