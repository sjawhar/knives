//! What one read of a fork's ledger parsed, kept for the next read, which then
//! parses only the entry files that are new or changed since, and those first
//! read within [`SETTLED`] of their write.
//!
//! An entry file is written once, under a name no other entry takes, and is
//! never rewritten ([`super::Ledger::append`], and a pull's write of a peer's
//! entry, [`crate::ledger_git::materialise`]). So a read lists the directory,
//! opens each entry file it finds as a read without a checkpoint opens it,
//! by name in the directory it listed ([`super::open_in`]), takes from the
//! checkpoint each that is still the file an earlier read parsed, unchanged
//! ([`Stamp`]), and reads and parses only the others. An open by name and an
//! `fstat` of every file of a fork of twenty thousand entries took 0.2 s,
//! under the fork's lock that every other writer of the fork waits for. What
//! this costs: a kept entry's bytes are not read again, so a read
//! error on its unchanged file (a disk's `EIO`) fails a read without the
//! checkpoint and not one with it.
//!
//! The checkpoint is a cache. A read that cannot load it, or finds that
//! another knives or a read of another directory wrote it, parses every entry;
//! one that cannot save it leaves the next read to parse them again. Deleting
//! it is always safe.

use std::collections::{BTreeMap, HashSet};
use std::io::Read as _;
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
    let executable = executable().ok()?;
    Some(format!(
        "{} {}",
        env!("CARGO_PKG_VERSION"),
        build(&executable)
    ))
});

/// What `stat` says of the executable file this process runs from: the file
/// `/proc/self/exe` names, where there is one, else the one
/// [`std::env::current_exe`] names.
fn executable() -> std::io::Result<std::fs::Metadata> {
    std::fs::metadata("/proc/self/exe")
        .or_else(|_| std::env::current_exe().and_then(std::fs::metadata))
}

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
    /// The file is opened as a read without a checkpoint opens it, by `name`
    /// in `directory`, the directory the read listed, so this fails where
    /// that read fails to open it: it is gone, or this process may not read
    /// it. Its bytes are read only for a parse: a kept entry whose unchanged
    /// file can be opened but not read, a disk's read error, is taken where a
    /// read without a checkpoint fails.
    pub(super) fn parsed(
        &mut self,
        directory: &std::fs::File,
        name: &str,
        path: &Path,
    ) -> Result<Parsed, LedgerError> {
        let unreadable = |reason| LedgerError::Read {
            path: path.to_owned(),
            reason,
        };
        let mut file = super::open_in(directory, name).map_err(unreadable)?;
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
    /// Write it to `path` whole, where it takes at most `most` bytes. It is
    /// written as it is serialized, and the write stops at the byte past
    /// `most`, so a checkpoint too large to keep is never held whole in
    /// memory; then no file is left.
    fn write(&self, path: &Path, most: u64) -> std::io::Result<()> {
        let directory = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(directory)?;
        let mut budget = Budget {
            sink: std::io::BufWriter::new(tempfile::NamedTempFile::new_in(directory)?),
            left: most,
        };
        serde_json::to_writer(&mut budget, self).map_err(|error| {
            if error.is_io() {
                std::io::Error::from(error)
            } else {
                std::io::Error::other(error)
            }
        })?;
        let temporary = budget
            .sink
            .into_inner()
            .map_err(std::io::IntoInnerError::into_error)?;
        temporary.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

/// A writer that passes on at most `left` more bytes to `sink`, and fails the
/// write that would pass on more, passing on none of it.
struct Budget<W> {
    sink: W,
    left: u64,
}

impl<W: std::io::Write> std::io::Write for Budget<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if u64::try_from(bytes.len()).map_or(true, |size| size > self.left) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let written = self.sink.write(bytes)?;
        self.left = self
            .left
            .saturating_sub(u64::try_from(written).unwrap_or(u64::MAX));
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.sink.flush()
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
    use std::rc::Rc;

    use super::*;
    use crate::ledger::watch::{self, Seen};
    use crate::ledger::{
        DecidedFile, FixChange, FixFile, Historical, Kind, Ledger, RecordedParent,
    };
    use crate::statement::{Statement, StatementKind};

    /// An entry of `kind` stamped at second `second` of one minute, saying
    /// `text`.
    fn entry(second: u8, kind: Kind, text: &str) -> Entry {
        Entry {
            ts: format!("2026-08-15T22:14:{second:02}Z"),
            owner: "ses_fff688".to_owned(),
            email: None,
            subject: Some("feat/alpha".to_owned()),
            kind,
            historical: None,
            inherited_predecessor: None,
            disposition: None,
            statement: None,
            text: text.to_owned(),
            evidence: Vec::new(),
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
        }
    }

    /// A note at second `second` saying `text`.
    fn note(second: u8, text: &str) -> Entry {
        entry(second, Kind::Note, text)
    }

    /// The ledger at `dir/ledger/a-repo`, and its checkpoint beside it.
    fn ledgers(dir: &Path) -> (Ledger, PathBuf) {
        let root = dir.join("ledger");
        let checkpoint = beside(&root, &UpstreamName::new("a-repo"));
        let ledger = Ledger::at(root.join("a-repo"));
        (ledger, checkpoint)
    }

    /// The ledger at `path` read with its checkpoint at `checkpoint`.
    fn checkpointed(ledger: &Ledger, checkpoint: &Path) -> Ledger {
        ledger.clone().checkpointed(checkpoint.to_owned())
    }

    /// What the checkpoint file at `path` holds, as written.
    fn held(path: &Path) -> Held {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    /// What a test puts at a path.
    type Put<'a> = Box<dyn Fn(&Path) + 'a>;

    /// Each entry file the reads on this thread parse, until the guard drops.
    fn parses() -> (Rc<RefCell<Vec<PathBuf>>>, watch::Watching) {
        let parsed = Rc::new(RefCell::new(Vec::new()));
        let noted = Rc::clone(&parsed);
        let watching = watch::watch(move |seen| {
            if let Seen::Parsing(path) = seen {
                noted.borrow_mut().push(path.to_path_buf());
            }
        });
        (parsed, watching)
    }

    #[test]
    fn a_checkpointed_read_gives_what_a_whole_read_gives() {
        // Given: a ledger holding an entry with every list and field a
        // writer sets, a fix file of a change a newer knives writes, a
        // statement, an entry of a kind a newer knives writes, a statement
        // this knives cannot read, and a Markdown file no knives named.
        let dir = tempfile::tempdir().unwrap();
        let (ledger, checkpoint) = ledgers(dir.path());
        let full = Entry {
            email: Some("someone@example.com".to_owned()),
            historical: Some(Historical {
                predecessor: "0123456789abcdef0123456789abcdef01234567".to_owned(),
                tree: "89abcdef0123456789abcdef0123456789abcdef".to_owned(),
            }),
            inherited_predecessor: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
            disposition: Some("ruled-out".to_owned()),
            evidence: vec!["0123456789ab".to_owned()],
            anchor: Some("0123456789ab".to_owned()),
            anchor_ref: Some("feat/alpha@origin".to_owned()),
            pr: Some(7),
            parents: vec![RecordedParent {
                commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
                branches: vec!["feat/alpha".to_owned()],
            }],
            fix_files: vec![
                FixFile {
                    path: "src/a, b.rs".to_owned(),
                    change: FixChange::Resolved,
                },
                FixFile {
                    path: "src/c.rs".to_owned(),
                    change: FixChange::Unknown,
                },
            ],
            decided_files: vec![DecidedFile {
                path: "src/decided.rs".to_owned(),
                sha256: "a".repeat(64),
                cut: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            }],
            resolution_files: vec![DecidedFile {
                path: "src/resolved.rs".to_owned(),
                sha256: "b".repeat(64),
                cut: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            }],
            loss_references: vec!["0123456789abcdef0123456789abcdef01234567".to_owned()],
            claim_change: Some("taken".to_owned()),
            claim_change_why: Some("port it".to_owned()),
            previous_owner: Some("ses_other".to_owned()),
            previous_kind: Some("harness session".to_owned()),
            previous_started: Some("2026-08-15T20:00:00Z".to_owned()),
            previous_last_seen: Some("jj op abc".to_owned()),
            previous_why: Some("its own reason".to_owned()),
            ..entry(1, Kind::Event, "a multi-line\n+++\ntext")
        };
        ledger.append(&full).unwrap();
        ledger
            .append(&Entry {
                statement: Some(Statement {
                    kind: StatementKind::Pull,
                    value: Some("4545".to_owned()),
                }),
                ..note(2, "stated")
            })
            .unwrap();
        std::fs::write(
            ledger.path().join("20260815T221403.000000000Z-0000.md"),
            "+++\nts = \"2026-08-15T22:14:03Z\"\nowner = \"x\"\nkind = \"decision\"\n+++\nnew\n",
        )
        .unwrap();
        std::fs::write(
            ledger.path().join("20260815T221404.000000000Z-0000.md"),
            "+++\nstatement = { kind = \"pull\", valeu = \"1\" }\nts = \"2026-08-15T22:14:04Z\"\n\
             owner = \"x\"\nkind = \"note\"\n+++\nmisspelt\n",
        )
        .unwrap();
        std::fs::write(ledger.path().join("notes.md"), "a hand's notes\n").unwrap();
        let whole = ledger.read().unwrap();

        // When: it is read with a checkpoint, once to write it and once from
        // it.
        let first = checkpointed(&ledger, &checkpoint).read().unwrap();
        let (parsed, watching) = parses();
        let second = checkpointed(&ledger, &checkpoint).read().unwrap();
        drop(watching);

        // Then: each read gives exactly what the whole read gives, the second
        // from the checkpoint alone.
        assert_eq!(whole.entries.len(), 3, "{:?}", whole.entries);
        assert_eq!(whole.problems.len(), 3, "{:?}", whole.problems);
        assert_eq!(whole.entries.first(), Some(&full));
        for read in [&first, &second] {
            assert_eq!(read.entries, whole.entries);
            assert_eq!(read.problems, whole.problems);
        }
        assert_eq!(*parsed.borrow(), Vec::<PathBuf>::new());
        assert_eq!(held(&checkpoint).entries.len(), 4);
    }

    #[test]
    fn an_entry_file_no_longer_listed_is_not_read_back_from_the_checkpoint() {
        // Given: two entries, read with a checkpoint.
        let dir = tempfile::tempdir().unwrap();
        let (ledger, checkpoint) = ledgers(dir.path());
        let _ = ledger.append(&note(1, "kept")).unwrap();
        let removed = ledger.append(&note(2, "removed")).unwrap();
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();
        assert_eq!(held(&checkpoint).entries.len(), 2);

        // When: one of them is removed, as a sweep removes a repeated
        // transition, and the ledger is read again.
        std::fs::remove_file(&removed).unwrap();
        let read = checkpointed(&ledger, &checkpoint).read().unwrap();

        // Then: only the one still there is read, and the checkpoint forgets
        // the other.
        assert_eq!(read.entries, vec![note(1, "kept")]);
        assert_eq!(held(&checkpoint).entries.len(), 1);
    }

    #[test]
    fn a_file_put_in_place_of_a_read_entry_is_read_again() {
        // Given: an entry, read with a checkpoint.
        let dir = tempfile::tempdir().unwrap();
        let (ledger, checkpoint) = ledgers(dir.path());
        let path = ledger.append(&note(1, "before")).unwrap();
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();

        // When: another file is renamed over it, which gives the name another
        // inode, and the ledger is read again.
        let other = Ledger::at(dir.path().join("elsewhere"));
        let replacement = other.append(&note(1, "after")).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        let read = checkpointed(&ledger, &checkpoint).read().unwrap();

        // Then: what the file holds now is read.
        assert_eq!(read.entries, vec![note(1, "after")]);
    }

    #[test]
    fn an_entry_file_written_over_in_place_is_read_again() {
        // Given: two entries, read with a checkpoint.
        let dir = tempfile::tempdir().unwrap();
        let (ledger, checkpoint) = ledgers(dir.path());
        let first = ledger.append(&note(1, "before")).unwrap();
        let second = ledger.append(&note(2, "second")).unwrap();
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();

        // When: the first is written over in place, keeping its inode, with
        // another entry, and the ledger is read again.
        let inode = std::fs::metadata(&first).unwrap().ino();
        let other = Ledger::at(dir.path().join("elsewhere"));
        let replacement = other.append(&note(1, "after, and longer")).unwrap();
        std::fs::write(&first, std::fs::read(&replacement).unwrap()).unwrap();
        assert_eq!(std::fs::metadata(&first).unwrap().ino(), inode);
        let read = checkpointed(&ledger, &checkpoint).read().unwrap();

        // Then: what it holds now is read.
        assert_eq!(
            read.entries,
            vec![note(1, "after, and longer"), note(2, "second")]
        );

        // When: both are written over in place with what nothing parses.
        std::fs::write(&first, "not a ledger entry\n").unwrap();
        std::fs::write(&second, "nor this\n").unwrap();
        let whole = ledger.read().unwrap_err().to_string();
        let warm = checkpointed(&ledger, &checkpoint)
            .read()
            .unwrap_err()
            .to_string();

        // Then: the read fails as one without the checkpoint fails, on the
        // first of them.
        assert!(whole.contains(first.to_str().unwrap()), "{whole}");
        assert_eq!(warm, whole);
    }

    #[test]
    fn a_kept_entry_is_taken_only_while_every_part_of_its_files_stamp_holds() {
        // Given: an entry, read with a checkpoint.
        let dir = tempfile::tempdir().unwrap();
        let (ledger, checkpoint) = ledgers(dir.path());
        let _ = ledger.append(&note(1, "on disk")).unwrap();
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();
        let stamp = held(&checkpoint).entries.values().next().unwrap().stamp;
        let forged_stamps = [
            (
                "device",
                Stamp {
                    device: stamp.device + 1,
                    ..stamp
                },
            ),
            (
                "inode",
                Stamp {
                    inode: stamp.inode + 1,
                    ..stamp
                },
            ),
            (
                "size",
                Stamp {
                    size: stamp.size + 1,
                    ..stamp
                },
            ),
            (
                "modified",
                Stamp {
                    modified: stamp.modified - 1,
                    ..stamp
                },
            ),
            (
                "changed",
                Stamp {
                    changed: stamp.changed - 1,
                    ..stamp
                },
            ),
            ("no", stamp),
        ];
        for (part, forged) in forged_stamps {
            // When: the checkpoint holds another text for the file, under a
            // stamp that is the file's but for `part`, and the ledger is read
            // with it.
            let mut forging = held(&checkpoint);
            for kept in forging.entries.values_mut() {
                "forged".clone_into(&mut kept.entry.text);
                kept.stamp = forged;
            }
            forging.write(&checkpoint, MOST).unwrap();
            let read = checkpointed(&ledger, &checkpoint).read().unwrap();

            // Then: the file is parsed, unless the stamp is the file's.
            let text = if part == "no" { "forged" } else { "on disk" };
            assert_eq!(read.entries, vec![note(1, text)], "{part} part differs");
        }
    }

    #[test]
    fn a_read_keeps_only_files_that_changed_longer_before_it_than_a_clock_tick() {
        let read_at = UNIX_EPOCH + Duration::from_hours(500_000);
        let before = |seconds: i64| 1_800_000_000_000_000_000 - seconds * 1_000_000_000;
        let stamp = |modified, changed| Stamp {
            device: 1,
            inode: 2,
            size: 3,
            modified,
            changed,
        };
        assert!(stamp(before(6), before(6)).settled(read_at, SETTLED));
        assert!(!stamp(before(6), before(4)).settled(read_at, SETTLED));
        assert!(!stamp(before(4), before(6)).settled(read_at, SETTLED));
        assert!(!stamp(before(-60), before(6)).settled(read_at, SETTLED));
        assert!(!stamp(before(5), before(5)).settled(read_at, SETTLED));
        assert!(stamp(before(0) - 1, before(0) - 1).settled(read_at, Duration::ZERO));
        assert!(!stamp(before(0), before(0)).settled(read_at, Duration::ZERO));
    }

    #[test]
    fn a_file_removed_or_replaced_after_the_listing_reads_as_it_does_without_the_checkpoint() {
        // Given: two entries, read with a checkpoint.
        let dir = tempfile::tempdir().unwrap();
        let (ledger, checkpoint) = ledgers(dir.path());
        let kept = ledger.append(&note(1, "kept")).unwrap();
        let gone = ledger.append(&note(2, "gone")).unwrap();
        let bytes = std::fs::read(&gone).unwrap();
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();

        for subject in [checkpointed(&ledger, &checkpoint), ledger.clone()] {
            // When: the second is removed once the read lists the directory,
            // as a sweep removes a repeated transition.
            std::fs::write(&gone, &bytes).unwrap();
            let removing = gone.clone();
            let watching = watch::watch(move |seen| {
                if matches!(seen, Seen::Listed) {
                    std::fs::remove_file(&removing).unwrap();
                }
            });
            let error = subject.read().unwrap_err();
            drop(watching);

            // Then: the read fails on the file it listed and could not read.
            assert!(
                matches!(&error, LedgerError::Read { path, reason }
                    if *path == gone && reason.kind() == std::io::ErrorKind::NotFound),
                "{error}"
            );
        }

        // When: another file is renamed over the first once the read lists
        // the directory.
        let replacement = Ledger::at(dir.path().join("elsewhere"))
            .append(&note(1, "replaced"))
            .unwrap();
        let replacing = kept;
        let watching = watch::watch(move |seen| {
            if matches!(seen, Seen::Listed) {
                std::fs::rename(&replacement, &replacing).unwrap();
            }
        });
        let read = checkpointed(&ledger, &checkpoint).read().unwrap();
        drop(watching);

        // Then: what the file holds now is read.
        assert_eq!(read.entries, vec![note(1, "replaced")]);
    }

    #[test]
    fn a_ledger_read_through_a_link_pointed_elsewhere_is_read_again() {
        // Given: a ledger read with a checkpoint through a symlink to its
        // directory, as a config home linked to another disk is.
        let dir = tempfile::tempdir().unwrap();
        let checkpoint = dir.path().join("checkpoint.json");
        let first = Ledger::at(dir.path().join("first"));
        let path = first.append(&note(1, "in the first")).unwrap();
        let link = dir.path().join("linked");
        std::os::unix::fs::symlink(first.path(), &link).unwrap();
        let through = Ledger::at(link.clone()).checkpointed(checkpoint);
        assert_eq!(
            through.read().unwrap().entries,
            vec![note(1, "in the first")]
        );

        // When: the link is pointed at another directory holding a file of
        // the same name, and the ledger is read through it again.
        let second = dir.path().join("second");
        std::fs::create_dir_all(&second).unwrap();
        let other = Ledger::at(dir.path().join("elsewhere"))
            .append(&note(1, "in the second"))
            .unwrap();
        std::fs::rename(&other, second.join(path.file_name().unwrap())).unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&second, &link).unwrap();
        let read = through.read().unwrap();

        // Then: the file there is parsed.
        assert_eq!(read.entries, vec![note(1, "in the second")]);
    }

    #[test]
    fn a_read_opens_each_entry_file_in_the_directory_it_listed() {
        /// Point the symlink `link` at `at`.
        fn point(link: &Path, at: &Path) {
            let _ = std::fs::remove_file(link);
            std::os::unix::fs::symlink(at, link).unwrap();
        }

        // Given: a ledger reached through a symlink to its directory, and
        // another directory holding a file of the same name.
        let dir = tempfile::tempdir().unwrap();
        let checkpoint = dir.path().join("checkpoint.json");
        let first = dir.path().join("first");
        let path = Ledger::at(first.clone())
            .append(&note(1, "in the first"))
            .unwrap();
        let second = dir.path().join("second");
        std::fs::create_dir_all(&second).unwrap();
        let other = Ledger::at(dir.path().join("elsewhere"))
            .append(&note(1, "in the second"))
            .unwrap();
        std::fs::rename(&other, second.join(path.file_name().unwrap())).unwrap();
        let link = dir.path().join("linked");
        let through = Ledger::at(link.clone());

        // A whole read, a read that writes the checkpoint, one that takes
        // the entry from it, and a read of each entry.
        for case in ["whole", "parsed", "kept", "each"] {
            // When: the link is pointed at the other directory once the read
            // lists the first.
            point(&link, &first);
            let (moving, to) = (link.clone(), second.clone());
            let watching = watch::watch(move |seen| {
                if matches!(seen, Seen::Listed) {
                    point(&moving, &to);
                }
            });
            let entries: Vec<Entry> = match case {
                "whole" => through.read().unwrap().entries,
                "each" => through
                    .entry_reads()
                    .unwrap()
                    .into_iter()
                    .map(|(_, read)| read.unwrap())
                    .collect(),
                _ => checkpointed(&through, &checkpoint).read().unwrap().entries,
            };
            drop(watching);

            // Then: the read takes the entry from the directory it listed.
            assert_eq!(entries, vec![note(1, "in the first")], "{case}");
        }
    }

    #[test]
    fn a_checkpoint_another_knives_or_another_directory_wrote_is_not_taken() {
        let knives = knives().unwrap();
        for case in ["format", "version", "build", "directory"] {
            // Given: an entry, and a checkpoint that holds another text for
            // its file under its stamp, written in another format, by
            // another version, by another build of this version, or from a
            // read of another directory.
            let dir = tempfile::tempdir().unwrap();
            let (ledger, checkpoint) = ledgers(dir.path());
            let _ = ledger.append(&note(1, "on disk")).unwrap();
            let _ = checkpointed(&ledger, &checkpoint).read().unwrap();
            let mut forged = held(&checkpoint);
            assert_eq!(forged.entries.len(), 1);
            for kept in forged.entries.values_mut() {
                "forged".clone_into(&mut kept.entry.text);
            }
            match case {
                "format" => forged.format += 1,
                "version" => format!("0.0.0 {}", knives.split_once(' ').unwrap().1)
                    .clone_into(&mut forged.knives),
                "build" => format!("{} 1:2:3:4:5", env!("CARGO_PKG_VERSION"))
                    .clone_into(&mut forged.knives),
                _ => forged.ledger = dir.path().join("elsewhere"),
            }
            forged.write(&checkpoint, MOST).unwrap();

            // When: the ledger is read with it.
            let read = checkpointed(&ledger, &checkpoint).read().unwrap();

            // Then: the file is parsed, and the checkpoint is this read's.
            assert_eq!(read.entries, vec![note(1, "on disk")], "{case}");
            let now = held(&checkpoint);
            assert_eq!(now.format, FORMAT, "{case}");
            assert_eq!(now.knives, knives, "{case}");
            assert_eq!(now.ledger, ledger.path(), "{case}");
            let texts: Vec<&str> = now
                .entries
                .values()
                .map(|kept| kept.entry.text.as_str())
                .collect();
            assert_eq!(texts, vec!["on disk"], "{case}");
        }
    }

    #[test]
    fn a_checkpoint_that_cannot_be_read_or_written_costs_only_a_parse() {
        // Given: an entry, and a checkpoint that was read once, kept aside.
        let dir = tempfile::tempdir().unwrap();
        let (ledger, checkpoint) = ledgers(dir.path());
        let _ = ledger.append(&note(1, "read")).unwrap();
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();
        let aside = dir.path().join("aside.json");
        std::fs::copy(&checkpoint, &aside).unwrap();

        // When: the ledger is read with each thing in place of the
        // checkpoint that no read loads: what is no checkpoint, a FIFO no
        // one writes, and a symlink to a checkpoint.
        let unloaded: [(&str, Put<'_>); 3] = [
            (
                "text",
                Box::new(|path| std::fs::write(path, "not a checkpoint").unwrap()),
            ),
            (
                "fifo",
                // mkfifo(1), as every Unix has it: rustix builds no
                // `mknodat` for Apple's.
                Box::new(|path| {
                    let made = std::process::Command::new("mkfifo")
                        .arg(path)
                        .status()
                        .unwrap();
                    assert!(made.success(), "mkfifo {}: {made}", path.display());
                    assert!(
                        std::fs::symlink_metadata(path)
                            .unwrap()
                            .file_type()
                            .is_fifo(),
                        "{}",
                        path.display()
                    );
                }),
            ),
            (
                "symlink",
                Box::new(|path| std::os::unix::fs::symlink(&aside, path).unwrap()),
            ),
        ];
        for (case, put) in unloaded {
            std::fs::remove_file(&checkpoint).unwrap();
            put(&checkpoint);
            let (parsed, watching) = parses();
            let read = checkpointed(&ledger, &checkpoint).read().unwrap();
            drop(watching);

            // Then: the read parses the entry, and writes a checkpoint in
            // place of what was there.
            assert_eq!(read.entries, vec![note(1, "read")], "{case}");
            assert_eq!(parsed.borrow().len(), 1, "{case}");
            assert!(
                std::fs::symlink_metadata(&checkpoint).unwrap().is_file(),
                "{case}"
            );
            assert_eq!(held(&checkpoint).entries.len(), 1, "{case}");
        }

        // When: the checkpoint cannot be opened for its mode.
        std::fs::set_permissions(&checkpoint, std::fs::Permissions::from_mode(0o000)).unwrap();
        let shut = std::fs::read(&checkpoint).is_err();
        let (parsed, watching) = parses();
        let read = checkpointed(&ledger, &checkpoint).read().unwrap();
        drop(watching);

        // Then: the read parses the entry (unless the test runs as a user
        // whom no mode shuts out, who opens it anyway).
        assert_eq!(read.entries, vec![note(1, "read")]);
        assert_eq!(parsed.borrow().len(), usize::from(shut));

        // When: the ledger is read with a checkpoint whose directory is a
        // file, where none can be written.
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, "a file").unwrap();
        let unwritten = checkpointed(&ledger, &blocked.join("checkpoint.json"))
            .read()
            .unwrap();

        // Then: it reads the entry.
        assert_eq!(unwritten.entries, vec![note(1, "read")]);
    }

    #[test]
    fn the_build_a_checkpoint_names_moves_with_its_executables_change_time() {
        let executable = executable().unwrap();
        let changed = nanoseconds(executable.ctime(), executable.ctime_nsec());
        assert_eq!(
            knives().unwrap(),
            format!("{} {}", env!("CARGO_PKG_VERSION"), build(&executable))
        );
        assert!(
            build(&executable).ends_with(&format!(":{changed}")),
            "{}",
            build(&executable)
        );
    }

    #[test]
    fn a_checkpoint_larger_than_the_most_one_may_hold_is_neither_read_nor_written() {
        // Given: a checkpoint file that is what a read wrote, padded.
        let dir = tempfile::tempdir().unwrap();
        let (ledger, checkpoint) = ledgers(dir.path());
        let _ = ledger.append(&note(1, "read")).unwrap();
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();
        let mut bytes = std::fs::read(&checkpoint).unwrap();
        bytes.resize(bytes.len() + 10, b' ');
        std::fs::write(&checkpoint, &bytes).unwrap();
        let size = u64::try_from(bytes.len()).unwrap();

        // When: it is read with a bound of its size, and of one byte less.
        // Then: only the first reads it.
        assert_eq!(read_regular(&checkpoint, size).unwrap(), bytes);
        assert_eq!(
            read_regular(&checkpoint, size - 1).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );

        // When: what it holds is written with a bound of its size, and of
        // one byte less. Then: only the first writes it.
        let holding = held(&checkpoint);
        let size = u64::try_from(serde_json::to_vec(&holding).unwrap().len()).unwrap();
        let (fits, over) = (dir.path().join("fits.json"), dir.path().join("over.json"));
        holding.write(&fits, size).unwrap();
        assert_eq!(
            holding.write(&over, size - 1).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(held(&fits).entries.len(), 1);
        assert!(!over.exists());
    }

    #[test]
    fn a_checkpoint_write_stops_at_the_byte_past_its_bound() {
        // Given: what a checkpoint holds, with a ledger path no JSON text can
        // hold, which follows a few tens of bytes of other fields.
        let dir = tempfile::tempdir().unwrap();
        let checkpoint = dir.path().join("checkpoint.json");
        let holding = Held {
            format: FORMAT,
            knives: "a knives".to_owned(),
            ledger: PathBuf::from(std::ffi::OsStr::from_bytes(b"/not \xff UTF-8")),
            entries: BTreeMap::new(),
        };

        // When: it is written with the bound a read writes with. Then: the
        // write fails at the path, which no JSON can hold.
        assert_eq!(
            holding.write(&checkpoint, MOST).unwrap_err().kind(),
            std::io::ErrorKind::Other
        );

        // When: it is written with a bound of eight bytes. Then: the write
        // stops at the bound, before it serializes the path, and leaves no
        // file.
        assert_eq!(
            holding.write(&checkpoint, 8).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_entry_read_within_moments_of_its_write_is_parsed_again_by_the_next_read() {
        // Given: an entry written a moment ago.
        let dir = tempfile::tempdir().unwrap();
        let (ledger, checkpoint) = ledgers(dir.path());
        let path = ledger.append(&note(1, "new")).unwrap();

        // When: it is read twice with a checkpoint, by the rule reads keep.
        let rule = watch::settling(SETTLED, Duration::ZERO);
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();
        let (parsed, watching) = parses();
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();
        drop((watching, rule));

        // Then: the second read parses it again, and no checkpoint holds it.
        assert_eq!(*parsed.borrow(), vec![path]);
        assert!(!checkpoint.exists());

        // When: it is read twice by the same rule, the clock a minute on, as
        // if it was written a minute before.
        let rule = watch::settling(SETTLED, Duration::from_mins(1));
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();
        let (parsed, watching) = parses();
        let read = checkpointed(&ledger, &checkpoint).read().unwrap();
        drop((watching, rule));

        // Then: the first keeps it, and the second parses nothing.
        assert_eq!(read.entries, vec![note(1, "new")]);
        assert_eq!(*parsed.borrow(), Vec::<PathBuf>::new());
        assert_eq!(held(&checkpoint).entries.len(), 1);
    }

    #[test]
    fn a_kept_entry_this_process_may_no_longer_open_fails_the_read_as_a_whole_read_does() {
        // Given: an entry, read with a checkpoint.
        let dir = tempfile::tempdir().unwrap();
        let (ledger, checkpoint) = ledgers(dir.path());
        let path = ledger.append(&note(1, "kept")).unwrap();
        let _ = checkpointed(&ledger, &checkpoint).read().unwrap();

        // When: its file's mode shuts this process out, and the checkpoint is
        // given the stamp the file has now, so only the open can tell.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut forging = held(&checkpoint);
        for kept in forging.entries.values_mut() {
            kept.stamp = Stamp::of(&std::fs::metadata(&path).unwrap());
        }
        forging.write(&checkpoint, MOST).unwrap();
        let whole = ledger
            .read()
            .map(|read| read.entries)
            .map_err(|error| error.to_string());
        let warm = checkpointed(&ledger, &checkpoint)
            .read()
            .map(|read| read.entries)
            .map_err(|error| error.to_string());

        // Then: the read fails as a read without the checkpoint fails (or
        // reads it as that read does, for a user whom no mode shuts out).
        assert_eq!(warm, whole);
        if std::fs::read(&path).is_err() {
            assert!(
                whole
                    .as_ref()
                    .is_err_and(|error| error.contains("ermission")),
                "{whole:?}"
            );
        }
    }

    #[test]
    fn no_upstreams_checkpoint_stands_where_anothers_needs_a_directory() {
        let root = Path::new("/home/someone/.config/knives/ledger");
        let long = "x".repeat(255);
        let names = [
            "acme",
            "acme.json/demo",
            "acme/checkpoint.json",
            "acme/widgets",
            "widgets",
            long.as_str(),
        ];
        let paths: Vec<PathBuf> = names
            .iter()
            .map(|name| beside(root, &UpstreamName::new(*name)))
            .collect();
        assert_eq!(
            paths.get(3).map(PathBuf::as_path),
            Some(Path::new(
                "/home/someone/.config/knives/ledger-checkpoints/2/acme/widgets/checkpoint.json"
            ))
        );
        for (one, path) in paths.iter().enumerate() {
            assert!(path.iter().all(|part| part.len() <= 255), "{path:?}");
            for (other, beyond) in paths.iter().enumerate() {
                assert!(
                    one == other || !beyond.starts_with(path),
                    "{path:?} is above {beyond:?}"
                );
            }
        }
    }
}
