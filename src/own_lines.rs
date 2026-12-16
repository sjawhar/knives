//! A member's own lines, and whether a release holds them: the rule of spec
//! R9 and its Design, with R8's clause for release logs.
//!
//! A member's own change is the diff from its base by spec R6 to its tip,
//! and this module calls that base the member's fork point. The base is
//! the member's fork point with the upstream trunk. For a member that the
//! trunk contains, it depends on how the trunk took the member in
//! ([`crate::jj::Repo::release_base`]). The rule follows each line of that
//! change from the tip to the release, as `git blame --reverse` follows a
//! line forward, instead of replaying the change as one commit. For each
//! path that the change touches, it takes the member's hunks, the line diff
//! of the fork point and the tip, in the tip's lines, and the survival
//! diff, the line diff of the tip and the release.
//!
//! - A non-blank line that the member added is lost where the survival diff
//!   deletes it, unless R8 holds it: the release's one `[Unreleased]`
//!   section of a release log holds the same line. Where the survival diff
//!   replaces a range of the tip's lines with a range of the release's
//!   lines, the line is followed one level down, by its words.
//! - A non-blank line that the member removed is lost where the survival
//!   diff inserts it again at the place of its hunk, when it holds a letter
//!   or a digit, or when every non-blank line of its hunk is back there.
//! - A path that is not text, a deletion, an empty added file and the
//!   executable bit are each read by a rule of their own
//!   ([`MemberLines::read_path`]).
//!
//! Like [`crate::detect`] and [`crate::changelog_union`], the module is
//! pure: it takes the values that [`crate::jj`] read from three trees, and
//! returns the reading. It opens no repository.

mod difflib;
mod placement;
mod words;

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::ops::Range;

use jj_lib::diff::{ContentDiff, DiffHunkKind};
use sha2::Digest as _;

use crate::changelog_union;
use crate::ids::CommitId;

use placement::Place;
use words::WordStep;

pub use placement::{Placed, PlacedLost, Version, change_lines, conflict_regions, place};

/// The most words that the word step follows on either side of a replaced
/// range.
///
/// A range with more is not followed by words: the member's lines in it
/// count as lost ([`LostKind::WordLimit`]), and the reading names the range
/// ([`MemberLines::word_step_skipped`]). The limit bounds the time of one
/// word diff.
pub const WORD_LIMIT: usize = 30_000;

/// The text of a [`LostKind::Conflict`] entry where the member's tip holds
/// the unresolved conflict.
const CONFLICT_AT_TIP: &str = "at the member's tip";

/// The text of a [`LostKind::Conflict`] entry where the release holds the
/// unresolved conflict.
const CONFLICT_IN_RELEASE: &str = "in the release";

/// The text of a [`LostKind::File`] entry for a file that is not text.
const BINARY_FILE: &str = "a binary file";

/// The text of a [`LostKind::File`] entry for a text file of the member's
/// that the release holds as a file that is not text.
const TEXT_FILE: &str = "a text file";

/// The text of a [`LostKind::File`] entry for a file that the member added
/// with no non-blank line.
const EMPTY_FILE: &str = "an empty file";

/// The text of a [`LostKind::File`] entry for a text file that the member
/// changed and that the release no longer holds at its path.
const GONE_FILE: &str = "absent from the release";

/// The most characters of a line that a reading names, as the prototype of
/// the rule showed a line; a longer line is cut there, with `…` after it.
const TEXT_CAP: usize = 300;

/// How many bytes of a file are read for a NUL byte, as git's
/// `buffer_is_binary` reads them: a file with one there is not text.
const BINARY_PROBE: usize = 8000;

/// What one tree holds at one path, as the rule reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// No file: nothing at the path, or a directory.
    Absent,
    /// A regular file, with its executable bit and its content.
    File { executable: bool, content: Vec<u8> },
    /// A symbolic link, by its target.
    Symlink { target: String },
    /// A submodule, by the commit it records.
    Submodule { commit: String },
    /// An unresolved conflict.
    Conflict,
}

/// One path of a member's change, with what the member's fork point, its tip
/// and the release hold there.
///
/// The member's change is read with no rename detection, so a rename is two
/// paths: the old one, which the tip does not hold, and the new one, which
/// the fork point does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathValues {
    /// The repository-internal path, with `/` between its components.
    pub path: String,
    pub fork: Value,
    pub tip: Value,
    pub release: Value,
}

/// One member's own lines against one release: what the release lacks of
/// them, and the lines it holds only by their words.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MemberLines {
    /// The member, as the report that reads it names it.
    pub label: String,
    /// The member's tip.
    pub commit: CommitId,
    /// Where the member's own change starts: its base by spec R6
    /// ([`crate::jj::Repo::release_base`]). That is its fork point with the
    /// upstream trunk. For a member that the trunk contains, it depends on
    /// how the trunk took the member in, and it is the member itself where
    /// the release reaches it.
    pub fork_point: CommitId,
    pub reading: Reading,
    /// Each of the member's own lines, or paths, that the release lacks, and
    /// each path that the rule cannot read.
    pub lost: Vec<Lost>,
    /// Each line that the release holds only by its words.
    pub held_by_words: Vec<HeldByWords>,
    /// Each replaced range that the word step did not follow.
    pub word_step_skipped: Vec<SkippedRange>,
}

/// Whether a release carries a member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reading {
    /// The release holds every one of the member's own lines.
    Carried,
    /// The release lacks a line, or a path, of the member's own change.
    Missing,
    /// A path of the member's change holds an unresolved conflict, in the
    /// release or at the member's tip, and the release lacks nothing else
    /// that the release before it did not lack too.
    Inconclusive,
    /// The release lacks only what the release before it lacked too
    /// ([`MemberLines::carry_forward`]), or what another member replaced by
    /// a commit of its own ([`MemberLines::carry_forward_rewritten`]), or the
    /// member's own change replays onto the release with no change.
    CarriedForward,
}

/// One line, or one path, of a member's own change that a release lacks, or
/// a path that the rule cannot read.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Lost {
    pub path: String,
    pub kind: LostKind,
    /// For an added line, its line number at the member's tip; for a removed
    /// line, its line number at the fork point. `None` for a path read
    /// whole, a mode and a conflict.
    pub line: Option<u32>,
    /// For a line, its text. For a path read whole, what the member made of
    /// it (`deleted`, `a binary file`, `an empty file`, `a symlink to …`,
    /// `a submodule at …`), or `absent from the release` for a text file the
    /// member changed that the release no longer holds; for a mode,
    /// `executable yes` or `executable no`; for
    /// [`LostKind::AddedFileChanged`], a stable digest of the release file's
    /// non-blank lines, used only to carry forward the same version; for a
    /// conflict, where it is (`in the release` or `at the member's tip`).
    pub text: Option<String>,
    /// Whether the release before this one lacks the same line too
    /// ([`MemberLines::carry_forward`]), another member replaced it by a
    /// commit of its own ([`MemberLines::carry_forward_rewritten`]), or the
    /// member's own change replays onto the release with no change.
    pub carried_forward: bool,
    /// For a conflict, which side holds it: the member's tip or the
    /// release; `None` for every other kind. The report names the side by
    /// `text`, so the JSON leaves this out.
    #[serde(skip)]
    pub conflict: Option<ConflictAt>,
}

/// Why a line or a path of a member's change counts as lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LostKind {
    /// A non-blank line that the member added, which the release does not
    /// hold.
    Added,
    /// A non-blank line that the member removed, which the release holds
    /// again at the place where the member removed it: a line that holds a
    /// letter or a digit, or any line of a hunk the release puts back whole.
    Removed,
    /// A path read whole: not text, deleted, or an empty added file; or a
    /// text file the member changed that the release no longer holds.
    File,
    /// The executable bit that the member changed, or set on a file it adds.
    Mode,
    /// A line that the member added, in a replaced range of more than
    /// [`WORD_LIMIT`] words, which the word step did not follow.
    WordLimit,
    /// An unresolved conflict in the path, in the release or at the
    /// member's tip: the rule cannot read the path.
    Conflict,
    /// A file that the member adds, which the release holds with another
    /// value, though the reading lost no line, bit or kind of it. The
    /// member's change from the fork point holds the file whole, so it
    /// cannot show a line that the member's own history removed from the
    /// file (a member stacked on a branch that adds it): the rule cannot
    /// tell such a line put back from another change's edit, and leaves
    /// the file to a person, as it does a conflict.
    AddedFileChanged,
}

impl LostKind {
    /// Whether the rule cannot read the path of an entry of this kind, so
    /// it makes the member inconclusive rather than missing: an unresolved
    /// conflict, or a file the member adds that the release changed.
    pub const fn unreadable(self) -> bool {
        matches!(self, Self::Conflict | Self::AddedFileChanged)
    }
}

impl Lost {
    /// Whether another member's commit can rewrite this entry
    /// ([`MemberLines::carry_forward_rewritten`]): a line that the member
    /// added ([`LostKind::Added`], [`LostKind::WordLimit`]), a line that it
    /// removed and the release holds again ([`LostKind::Removed`]), the
    /// other half of a line it replaced, or a text file that it changed and
    /// the release no longer holds ([`GONE_FILE`]). A mode, another path
    /// read whole and a path the rule cannot read are not.
    #[must_use]
    pub fn rewritable(&self) -> bool {
        matches!(
            self.kind,
            LostKind::Added | LostKind::WordLimit | LostKind::Removed
        ) || (self.kind == LostKind::File && self.text.as_deref() == Some(GONE_FILE))
    }
}

/// Which side holds the unresolved conflict of a [`LostKind::Conflict`]
/// entry ([`Lost::conflict`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictAt {
    /// The member's tip: the entry's text is `at the member's tip`.
    Tip,
    /// The release: the entry's text is `in the release`.
    Release,
}

/// A line of the member that the release holds only by its words: the
/// survival diff replaced it, and the word step holds it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HeldByWords {
    pub path: String,
    /// Its line number at the member's tip.
    pub line: u32,
    pub text: String,
    /// The release's lines of the replaced range that hold its words.
    pub release_lines: Vec<ReleaseLine>,
}

/// A line of the release.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReleaseLine {
    pub line: u32,
    pub text: String,
}

/// A replaced range that the word step did not follow, because one of its
/// sides holds more than [`WORD_LIMIT`] words.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SkippedRange {
    pub path: String,
    /// The range's first and last line at the member's tip.
    pub first_line: u32,
    pub last_line: u32,
    /// The words of the range at the member's tip and in the release.
    pub tip_words: usize,
    pub release_words: usize,
}

impl MemberLines {
    /// The reading of a member whose change touches no path yet: carried.
    pub const fn new(label: String, commit: CommitId, fork_point: CommitId) -> Self {
        Self {
            label,
            commit,
            fork_point,
            reading: Reading::Carried,
            lost: Vec::new(),
            held_by_words: Vec::new(),
            word_step_skipped: Vec::new(),
        }
    }

    /// Reads one path of the member's change, and the member's reading
    /// again.
    ///
    /// - A path that holds an unresolved conflict at the member's tip or in
    ///   the release cannot be read: it is lost as a conflict, and the
    ///   member reads inconclusive unless it lacks something else.
    /// - A path where the release holds what the tip holds loses nothing.
    /// - A path that the member deletes, and one that the tip holds as a
    ///   symlink or a submodule, is read whole: the release lacks it unless
    ///   it holds the tip's value there.
    /// - A file: where the member changes its executable bit, or adds the
    ///   file, a release that holds a file there must give it the tip's bit.
    ///   A file that is not text, whose first 8000 bytes hold a NUL byte, is
    ///   read whole: where the member changed its content, the release's
    ///   file must hold the tip's. A text file that the member adds with no
    ///   non-blank line is carried where the release holds a file at that
    ///   path. A text file that the release holds as a file that is not text
    ///   is lost whole. Every other text file is read line by line; a
    ///   version that holds no file there reads as empty.
    /// - A text file that the member changed, and that the release no longer
    ///   holds at its path, is also lost as a file (`absent from the
    ///   release`): another change moved or removed it, and nothing here
    ///   follows it into another file, so its absence holds none of the
    ///   member's removals. The member's review judges where its change went.
    pub fn read_path(&mut self, values: &PathValues) {
        let path = values.path.as_str();
        if values.tip == Value::Conflict {
            self.lost.push(conflict_entry(path, ConflictAt::Tip));
        } else if values.release == Value::Conflict {
            self.lost.push(conflict_entry(path, ConflictAt::Release));
        } else if values.tip != values.release {
            if values.release == Value::Absent
                && let (Some(_), Some((executable, content))) =
                    (file_of(&values.fork), file_of(&values.tip))
                && matches!(
                    file_change(&values.fork, (executable, content)).content,
                    ContentChange::Text(_)
                )
            {
                let gone = GONE_FILE.to_owned();
                self.lost
                    .push(entry(path, LostKind::File, None, Some(gone)));
            }
            let mut out = Out {
                lost: &mut self.lost,
                held_by_words: &mut self.held_by_words,
                word_step_skipped: &mut self.word_step_skipped,
                places: None,
            };
            out.read_change(path, (&values.fork, &values.tip, &values.release));
        }
        self.reading = self.settled();
    }

    /// Carries forward, line by line, what `previous`, the reading of the
    /// same member, from the same fork point and tip, against another commit
    /// (the release before this one, or another member's tip) lacks too: a
    /// lost entry other than a conflict is carried forward where `previous`
    /// lost one of the same path, kind and line. An entry an earlier call
    /// carried forward stays so. A member whose every lost line is carried
    /// forward reads carried forward, or inconclusive where a path cannot be
    /// read; one with any other lost line still reads missing. A file the
    /// member adds that `previous` changed too is carried forward only where
    /// both hold the same non-blank lines: its entry's text is their digest.
    pub fn carry_forward(&mut self, previous: &Self) {
        self.carry_forward_where_each(previous, &[]);
    }

    /// [`Self::carry_forward`], also requiring every one of `others` to
    /// lack the same entry. Each reading is of the same member, from the
    /// same fork point and tip, against another version. An `adopt` reads a
    /// superseded tip at a path the replaced write leaves conflicted so:
    /// `previous` is its earlier listing write, and `others` reads each
    /// added side of the conflict with the merged content outside it.
    pub fn carry_forward_where_each(&mut self, previous: &Self, others: &[Self]) {
        let keys: HashSet<_> = previous.lost.iter().map(carry_key).collect();
        let others: Vec<HashSet<_>> = others
            .iter()
            .map(|reading| reading.lost.iter().map(carry_key).collect())
            .collect();
        for lost in &mut self.lost {
            let lacked = lost.kind != LostKind::Conflict && {
                let key = carry_key(lost);
                keys.contains(&key) && others.iter().all(|other| other.contains(&key))
            };
            lost.carried_forward = lost.carried_forward || lacked;
        }
        self.reading = self.settled();
    }

    /// Carries forward each lost entry that another member replaced by a
    /// commit of its own, and returns how many it carried forward. `base`
    /// and each of `tips` are this member's readings, from the same fork
    /// point and tip, against that commit's parent and against later
    /// versions: the commit, each later commit on any way from it to the
    /// release that changes the path, and each later recorded write that
    /// holds the commit. An entry is that commit's rewrite where `base`
    /// reads the path line by line and lacks no entry of its path and line
    /// ([`rewrite_key`]), so the commit starts from a version that holds
    /// it, and every one of `tips` lacks one, so the commit takes it away
    /// and nothing later puts it back ([`lacks_entry`], as a fix's line is
    /// charged to the member whose own commits change it). A base that
    /// holds no line to read there, as a conflict or a file read whole such
    /// as a binary file ([`blinds_lines`]), shows nothing held. Whether the
    /// release holds the commit's own change is the caller's to read
    /// (`release::read_carried_rewrites`). Only an entry another member's
    /// commit can rewrite is asked ([`Lost::rewritable`]); one already
    /// carried forward is left as it is.
    pub fn carry_forward_rewritten(&mut self, (base, tips): (&Self, &[&Self])) -> usize {
        let blind: HashSet<&str> = base
            .lost
            .iter()
            .filter(|lost| blinds_lines(lost))
            .map(|lost| lost.path.as_str())
            .collect();
        let lacked: HashSet<_> = base.lost.iter().map(rewrite_key).collect();
        let taken: Vec<HashSet<_>> = tips
            .iter()
            .map(|tip| tip.lost.iter().map(rewrite_key).collect())
            .collect();
        let mut carried = 0;
        for lost in &mut self.lost {
            let key = rewrite_key(lost);
            if !lost.carried_forward
                && lost.rewritable()
                && !blind.contains(lost.path.as_str())
                && !lacked.contains(&key)
                && !taken.is_empty()
                && taken.iter().all(|tip| tip.contains(&key))
            {
                lost.carried_forward = true;
                carried += 1;
            }
        }
        self.reading = self.settled();
        carried
    }

    /// Whether every path the member cannot be read at holds its unresolved
    /// conflict at the member's tip ([`ConflictAt::Tip`]), whether or not
    /// the release holds one there too: [`Self::read_path`] records a path
    /// conflicted at both as at the tip. `false` where no path holds a
    /// conflict, and where the member cannot be read at a file it adds
    /// ([`LostKind::AddedFileChanged`]).
    #[must_use]
    pub fn conflicted_only_at_tip(&self) -> bool {
        let mut unreadable = self
            .lost
            .iter()
            .filter(|lost| lost.kind.unreadable() && !lost.carried_forward)
            .peekable();
        unreadable.peek().is_some() && unreadable.all(|lost| lost.conflict == Some(ConflictAt::Tip))
    }

    /// Whether the release holds every line of the member's change as the
    /// member left it: the member reads [`Reading::Carried`], so no line is
    /// lost and no path holds an unresolved conflict, and the release holds
    /// no line only by its words, which another change edited. `knives
    /// release members --carries` and `--census` read a release that reaches
    /// the member's tip by this: a line that the release changed is a changed
    /// line, which a person judges.
    #[must_use]
    pub fn holds_every_line(&self) -> bool {
        self.reading == Reading::Carried && self.held_by_words.is_empty()
    }

    /// The reading that the lost entries give.
    fn settled(&self) -> Reading {
        let open = |lost: &&Lost| !lost.carried_forward;
        if self
            .lost
            .iter()
            .filter(open)
            .any(|lost| !lost.kind.unreadable())
        {
            Reading::Missing
        } else if self
            .lost
            .iter()
            .filter(open)
            .any(|lost| lost.kind.unreadable())
        {
            Reading::Inconclusive
        } else if self.lost.is_empty() {
            Reading::Carried
        } else {
            Reading::CarriedForward
        }
    }
}

/// The key that [`remove_lost_in`] matches a lost entry by: its kind, path
/// and line. The scans look these keys up in a hash set rather than compare
/// every pair of entries, so a reading with many lost lines is matched in
/// linear time.
const fn line_key(lost: &Lost) -> (LostKind, &str, Option<u32>) {
    (lost.kind, lost.path.as_str(), lost.line)
}

/// The key that [`MemberLines::carry_forward_rewritten`] matches a lost
/// entry by: its [`line_key`], with a line lost by the word limit
/// ([`LostKind::WordLimit`]) counted as an added line lost
/// ([`LostKind::Added`]), since a reading against one version can lose the
/// line by either, so a base that lacks the line by either kind does not
/// hold it; and, for a path read whole ([`LostKind::File`]), its text, so a
/// file absent from one version ([`GONE_FILE`]) is not matched by a file
/// that another holds as not text ([`TEXT_FILE`]).
fn rewrite_key(lost: &Lost) -> ((LostKind, &str, Option<u32>), Option<&str>) {
    let kind = match lost.kind {
        LostKind::WordLimit => LostKind::Added,
        kind => kind,
    };
    let text = if kind == LostKind::File {
        lost.text.as_deref()
    } else {
        None
    };
    ((kind, lost.path.as_str(), lost.line), text)
}

/// Whether `lost`, an entry of a reading against the parent of another
/// member's commit, shows that the parent holds no line of the member's to
/// read at its path: a path read whole there ([`LostKind::File`]: a binary
/// file, a text file where the parent holds one that is not text, or no
/// file), or a conflict ([`LostKind::Conflict`]). A file the member adds
/// that the parent holds with other lines too
/// ([`LostKind::AddedFileChanged`]) still holds each of the member's lines,
/// so it blinds nothing.
const fn blinds_lines(lost: &Lost) -> bool {
    matches!(lost.kind, LostKind::File | LostKind::Conflict)
}

/// The key that [`MemberLines::carry_forward`] matches a lost entry by: its
/// [`line_key`], and, for a [`LostKind::AddedFileChanged`] entry, its text,
/// the digest of the release file's non-blank lines.
fn carry_key(lost: &Lost) -> ((LostKind, &str, Option<u32>), Option<&str>) {
    let text = if lost.kind == LostKind::AddedFileChanged {
        lost.text.as_deref()
    } else {
        None
    };
    (line_key(lost), text)
}

/// Removes from `entries` each one that an entry of `other` shares its kind,
/// path and line with, whatever their texts; the rest keep their order.
pub(crate) fn remove_lost_in(entries: &mut Vec<Lost>, other: &[Lost]) {
    let keys: HashSet<_> = other.iter().map(line_key).collect();
    entries.retain(|lost| !keys.contains(&line_key(lost)));
}

/// Whether an entry of `entries` shares its kind, path and line with
/// `lost`, whatever their texts: the same line of the same change, read
/// against another version ([`crate::jj::Repo::cut_reference_hold`] reads
/// a fix's line so against a member's base and its tip).
pub(crate) fn lacks_entry(entries: &[Lost], lost: &Lost) -> bool {
    let key = line_key(lost);
    entries.iter().any(|entry| line_key(entry) == key)
}

/// Where a reading puts what it finds: each lost entry, each line held only
/// by its words and each range the word step did not follow, and, for spec
/// R11's placement, the place of each lost entry, in the order of the
/// entries ([`place`]).
struct Out<'o> {
    lost: &'o mut Vec<Lost>,
    held_by_words: &'o mut Vec<HeldByWords>,
    word_step_skipped: &'o mut Vec<SkippedRange>,
    places: Option<&'o mut Vec<Place>>,
}

impl Out<'_> {
    /// Pushes `lost`, and its place where places are kept.
    fn lost(&mut self, lost: Lost, place: impl FnOnce() -> Place) {
        self.lost.push(lost);
        if let Some(places) = self.places.as_deref_mut() {
            places.push(place());
        }
    }

    /// Reads a path where the release holds another value than the tip,
    /// and neither holds a conflict.
    fn read_change(&mut self, path: &str, (fork, tip, release): (&Value, &Value, &Value)) {
        if let Value::File {
            executable,
            content,
        } = tip
        {
            self.read_file((path, fork, release), (*executable, content));
        } else if let Some(made) = made_of(tip) {
            self.lost(entry(path, LostKind::File, None, Some(made)), || {
                Place::Path
            });
        }
    }

    /// Reads a path that the tip holds as a file, with its executable bit
    /// and content: the bit, then the content, each as [`file_change`]
    /// reads the member's change of it. A file that the member adds is its
    /// change whole: where the release holds another version of it, blank
    /// lines aside, and the reading lost nothing of it, the path is left to
    /// a person ([`LostKind::AddedFileChanged`]).
    fn read_file(
        &mut self,
        (path, fork, release): (&str, &Value, &Value),
        (executable, content): (bool, &[u8]),
    ) {
        let release = file_of(release);
        let change = file_change(fork, (executable, content));
        let before = self.lost.len();
        // A member sets the bit where it changes the bit of a file the fork
        // point holds, and where it adds the file. A release that lacks an
        // added file lacks all of it, and the content's entries say so: its
        // missing bit adds nothing.
        let bit_lost = if change.adds_file {
            release.is_some_and(|(bit, _)| bit != executable)
        } else {
            change.bit_changed && release.is_none_or(|(bit, _)| bit != executable)
        };
        if bit_lost {
            let bit = bit_text(executable);
            self.lost(entry(path, LostKind::Mode, None, Some(bit)), || Place::Path);
        }
        match change.content {
            ContentChange::Unchanged => {}
            ContentChange::Binary => {
                if release.is_none_or(|(_, held)| held != content) {
                    let made = BINARY_FILE.to_owned();
                    self.lost(entry(path, LostKind::File, None, Some(made)), || {
                        Place::Path
                    });
                }
            }
            ContentChange::Empty => {
                if release.is_none() {
                    let made = EMPTY_FILE.to_owned();
                    self.lost(entry(path, LostKind::File, None, Some(made)), || {
                        Place::Path
                    });
                }
            }
            ContentChange::Text(fork_text) => match release {
                // A file that is not text holds none of the lines of the
                // member's text file, and its bytes are no reading of them:
                // the whole file differs.
                Some((_, held)) if is_binary(held) => {
                    let made = TEXT_FILE.to_owned();
                    self.lost(entry(path, LostKind::File, None, Some(made)), || {
                        Place::Path
                    });
                }
                _ => {
                    let empty: &[u8] = &[];
                    let held = release.map_or(empty, |(_, held)| held);
                    TextPath::new(path, fork_text, content, held).read(self);
                }
            },
        }
        if change.adds_file
            && self.lost.len() == before
            && let Some((_, held)) =
                release.filter(|(_, held)| non_blank_lines(held).ne(non_blank_lines(content)))
        {
            self.lost(
                entry(
                    path,
                    LostKind::AddedFileChanged,
                    None,
                    Some(non_blank_digest(held)),
                ),
                || Place::Path,
            );
        }
    }
}

/// The non-blank lines of `text`, each without its line ending: what a
/// reading compares of a file, since it reads no blank line.
fn non_blank_lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split_inclusive(|byte| *byte == b'\n')
        .filter(|line| !is_blank(line))
        .map(bare)
}

/// A stable digest of `text`'s non-blank lines, each without its line
/// ending, with its length before it. An [`LostKind::AddedFileChanged`] entry
/// carries this: a later release carries the entry forward only where its
/// added file has the same non-blank lines.
fn non_blank_digest(text: &[u8]) -> String {
    let mut hash = sha2::Sha256::new();
    for line in non_blank_lines(text) {
        let length = u64::try_from(line.len()).unwrap_or(u64::MAX);
        hash.update(length.to_be_bytes());
        hash.update(line);
    }
    let digest: [u8; 32] = hash.finalize().into();
    let mut text = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// What a member did to a file that its tip holds, from what its fork
/// point holds at the path. This is the one reading of a file change: R9's
/// rule reads a release against it ([`Out::read_file`]), and spec R11 lists
/// the lines of a change by it ([`change_lines`]).
struct FileChange<'v> {
    /// Whether the fork point holds a file with the other executable bit.
    bit_changed: bool,
    /// Whether the fork point holds no file there: the member adds the
    /// file, and with it the tip's executable bit.
    adds_file: bool,
    content: ContentChange<'v>,
}

/// What a member did to the content of a file ([`FileChange`]).
enum ContentChange<'v> {
    /// Nothing: the member changed the bit alone.
    Unchanged,
    /// A file that is not text, whose first 8000 bytes hold a NUL byte:
    /// read whole.
    Binary,
    /// A text file that the member added with no non-blank line.
    Empty,
    /// Any other text file, read line by line from the fork point's text,
    /// which is empty where the fork point holds no file.
    Text(&'v [u8]),
}

/// The [`FileChange`] of a member whose tip holds a file with the bit
/// `executable` and `content`, where its fork point holds `fork`.
fn file_change<'v>(fork: &'v Value, (executable, content): (bool, &[u8])) -> FileChange<'v> {
    let before = file_of(fork);
    let content = if before.is_some_and(|(_, text)| text == content) {
        ContentChange::Unchanged
    } else if is_binary(content) {
        ContentChange::Binary
    } else if before.is_none() && is_blank(content) {
        ContentChange::Empty
    } else {
        let empty: &[u8] = &[];
        ContentChange::Text(before.map_or(empty, |(_, text)| text))
    };
    FileChange {
        bit_changed: before.is_some_and(|(bit, _)| bit != executable),
        adds_file: before.is_none(),
        content,
    }
}

/// What a member made of a path it does not leave a file: `deleted`, `a
/// symlink to …` or `a submodule at …`. `None` for a file or a conflict.
fn made_of(tip: &Value) -> Option<String> {
    match tip {
        Value::Absent => Some("deleted".to_owned()),
        Value::Symlink { target } => Some(format!("a symlink to {target}")),
        Value::Submodule { commit } => Some(format!("a submodule at {commit}")),
        Value::File { .. } | Value::Conflict => None,
    }
}

/// How a reading names an executable bit that the member set.
fn bit_text(executable: bool) -> String {
    if executable {
        "executable yes"
    } else {
        "executable no"
    }
    .to_owned()
}

/// A lost entry that no release before has been read for, and that no
/// conflict side names ([`conflict_entry`]).
fn entry(path: &str, kind: LostKind, line: Option<u32>, text: Option<String>) -> Lost {
    Lost {
        path: path.to_owned(),
        kind,
        line,
        text,
        carried_forward: false,
        conflict: None,
    }
}

/// The lost entry of `path`, which holds an unresolved conflict at `at`:
/// its text says where ([`CONFLICT_AT_TIP`], [`CONFLICT_IN_RELEASE`]).
fn conflict_entry(path: &str, at: ConflictAt) -> Lost {
    let text = match at {
        ConflictAt::Tip => CONFLICT_AT_TIP,
        ConflictAt::Release => CONFLICT_IN_RELEASE,
    };
    Lost {
        conflict: Some(at),
        ..entry(path, LostKind::Conflict, None, Some(text.to_owned()))
    }
}

/// A file's executable bit and content; `None` for a value that is no file.
const fn file_of(value: &Value) -> Option<(bool, &[u8])> {
    match value {
        Value::File {
            executable,
            content,
        } => Some((*executable, content.as_slice())),
        _ => None,
    }
}

/// Whether `content` is not text, as git's `buffer_is_binary` reads it: its
/// first 8000 bytes hold a NUL byte.
pub(crate) fn is_binary(content: &[u8]) -> bool {
    content.iter().take(BINARY_PROBE).any(|&byte| byte == 0)
}

/// Whether `text` holds no byte but ASCII whitespace, as Python's
/// `bytes.strip` reads it, which is how the prototype of the rule told a
/// blank line: space, tab, line feed, carriage return, vertical tab and form
/// feed.
fn is_blank(text: &[u8]) -> bool {
    text.iter()
        .all(|&byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0b' | b'\x0c'))
}

/// Whether `line` holds a letter or a digit: an ASCII letter or digit, or
/// a byte that is not ASCII, as a letter of another script is. A line of
/// punctuation and whitespace alone (`}`, `},`, `);`) holds none.
fn holds_content(line: &[u8]) -> bool {
    line.iter()
        .any(|byte| byte.is_ascii_alphanumeric() || !byte.is_ascii())
}

/// `line` without its line feed: a line as two lines compare.
fn bare(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\n").unwrap_or(line)
}

/// `line` as a reading names it: without its line feed, each sequence that
/// is not UTF-8 replaced, and cut at [`TEXT_CAP`] characters.
fn shown(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(bare(line));
    if let Some(head) = text
        .char_indices()
        .nth(TEXT_CAP)
        .and_then(|(cut, _)| text.get(..cut))
    {
        return format!("{head}…");
    }
    text.into_owned()
}

/// The 1-based number of the line at `index`.
fn number(index: usize) -> u32 {
    u32::try_from(index + 1).unwrap_or(u32::MAX)
}

/// Whether `needles` are all in `haystack`, in order, with other items
/// between them or not.
fn is_subsequence<T: PartialEq>(needles: &[T], haystack: &[T]) -> bool {
    let mut rest = haystack.iter();
    needles.iter().all(|needle| rest.any(|item| item == needle))
}

/// One hunk of a line diff: the lines it changes on each side, by 0-based
/// index, half open. Either side can be empty, at the gap where the other
/// side's lines go.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hunk {
    old: Range<usize>,
    new: Range<usize>,
}

/// The hunks of the line diff of `old` and `new`, as jj diffs lines
/// ([`ContentDiff::by_line`]): lines compare byte for byte, each with its
/// line feed.
fn line_hunks(old: &[u8], new: &[u8]) -> Vec<Hunk> {
    let (old_starts, new_starts) = (line_starts(old), line_starts(new));
    ContentDiff::by_line([old, new])
        .hunk_ranges()
        .filter(|range| range.kind == DiffHunkKind::Different)
        .filter_map(|range| {
            let (old_bytes, new_bytes) = (range.ranges.first()?, range.ranges.get(1)?);
            Some(Hunk {
                old: lines_in(&old_starts, old_bytes),
                new: lines_in(&new_starts, new_bytes),
            })
        })
        .collect()
}

/// Whether the change from `start` to `held` touches the change from
/// `start` to `changed`.
///
/// Both are read as line diffs from `start` ([`line_hunks`]): the hunks of
/// `start` to `changed`, and the hunks of `start` to `held`. Each hunk is
/// read as a half-open range `[a, b)` of `start`'s lines, an insertion as
/// the empty range at its place. They touch where a hunk of one meets a
/// hunk of the other ([`meet`]): their ranges overlap, or meet at an end
/// (`a1 <= b2 && a2 <= b1`), so an insertion at a place meets any hunk that
/// starts or ends there, and two adjacent hunks touch, whether either
/// inserts, removes or replaces lines.
pub fn touches_change(start: &[u8], changed: &[u8], held: &[u8]) -> bool {
    let fix_hunks = line_hunks(start, changed);
    line_hunks(start, held)
        .iter()
        .any(|hunk| fix_hunks.iter().any(|fix| meet(&hunk.old, &fix.old)))
}

/// The byte offset where each line of `text` starts.
fn line_starts(text: &[u8]) -> Vec<usize> {
    text.split_inclusive(|byte| *byte == b'\n')
        .scan(0, |at, line| {
            let start = *at;
            *at += line.len();
            Some(start)
        })
        .collect()
}

/// The lines that `bytes`, a range of a line diff, spans. Its ends are line
/// starts, or the text's end.
fn lines_in(starts: &[usize], bytes: &Range<usize>) -> Range<usize> {
    let line = |offset: usize| starts.partition_point(|&start| start < offset);
    line(bytes.start)..line(bytes.end)
}

/// Whether two gap intervals meet. A run of lines `[start, end)` covers the
/// closed interval of gaps `[start, end]`, where gap `g` lies between lines
/// `g - 1` and `g`, so an empty run at `g` covers `[g, g]`; two runs whose
/// intervals share a gap meet, at an edge too.
const fn meet(one: &Range<usize>, other: &Range<usize>) -> bool {
    one.start <= other.end && other.start <= one.end
}

/// One text path, as the line rule reads it.
struct TextPath<'t> {
    path: &'t str,
    /// The lines of each version, each with its line feed.
    fork: Vec<&'t [u8]>,
    tip: Vec<&'t [u8]>,
    release: Vec<&'t [u8]>,
    /// The member's hunks: the line diff of the fork point and the tip.
    member: Vec<Hunk>,
    /// The survival diff: the line diff of the tip and the release.
    survival: Vec<Hunk>,
    /// For each line of the tip, the survival hunk that deletes or replaces
    /// it.
    gone: Vec<Option<usize>>,
    /// The release's text, which R8 reads ([`Self::held_by_r8`]).
    release_text: &'t [u8],
    /// R8: where the path is a release log and the release's file has one
    /// `[Unreleased]` section, that section's lines, trailing whitespace
    /// cut ([`changelog_union::unreleased_lines`]). It is read the first
    /// time a line needs it.
    unreleased: OnceCell<Option<HashSet<&'t [u8]>>>,
}

/// What the rule reads of one line that the member added and the survival
/// diff deletes or replaces.
enum Judged {
    /// The line is lost.
    Lost(LostKind),
    /// The line is held only by its words: the indices of the release's
    /// lines that hold them.
    HeldByWords(Vec<usize>),
}

/// A line that the member added and the survival diff deletes or replaces.
#[derive(Clone, Copy)]
struct Added<'t> {
    /// Its index at the tip.
    index: usize,
    text: &'t [u8],
    /// The line that it replaced, where the pairing pairs it with one. Only
    /// a line of a range that the word step follows asks for its pair
    /// ([`TextPath::judge`]): a line that the survival diff deletes is lost
    /// whatever it replaced, and so is a line of a range over
    /// [`WORD_LIMIT`] words.
    fork: Option<&'t [u8]>,
}

impl<'t> TextPath<'t> {
    fn new(path: &'t str, fork: &'t [u8], tip: &'t [u8], release: &'t [u8]) -> Self {
        let survival = line_hunks(tip, release);
        let tip_lines: Vec<&[u8]> = tip.split_inclusive(|byte| *byte == b'\n').collect();
        let mut gone = vec![None; tip_lines.len()];
        for (at, hunk) in survival.iter().enumerate() {
            for index in hunk.old.clone() {
                if let Some(slot) = gone.get_mut(index) {
                    *slot = Some(at);
                }
            }
        }
        Self {
            path,
            fork: fork.split_inclusive(|byte| *byte == b'\n').collect(),
            tip: tip_lines,
            release: release.split_inclusive(|byte| *byte == b'\n').collect(),
            member: line_hunks(fork, tip),
            survival,
            gone,
            release_text: release,
            unreleased: OnceCell::new(),
        }
    }

    /// Reads every hunk of the member: its added lines, then its removed
    /// lines, then the ranges that the word step did not follow.
    fn read(&self, out: &mut Out<'_>) {
        let mut steps: Vec<Option<WordStep<'t>>> = std::iter::repeat_with(|| None)
            .take(self.survival.len())
            .collect();
        for hunk in &self.member {
            self.read_added(hunk, &mut steps, out);
        }
        for hunk in &self.member {
            self.read_removed(hunk, out);
        }
        for (hunk, step) in self.survival.iter().zip(&steps) {
            if let Some(WordStep::Skipped {
                tip_words,
                release_words,
            }) = step
            {
                out.word_step_skipped.push(SkippedRange {
                    path: self.path.to_owned(),
                    first_line: number(hunk.old.start),
                    // The 1-based number of the range's last line is the
                    // index one past it.
                    last_line: u32::try_from(hunk.old.end).unwrap_or(u32::MAX),
                    tip_words: *tip_words,
                    release_words: *release_words,
                });
            }
        }
    }

    /// Reads the non-blank lines that `hunk` adds: each that the survival
    /// diff keeps is held; each that R8 holds is held; each other is judged
    /// ([`Self::judge`]). The pairing of the hunk's removed and added lines
    /// ([`words::pair_hunk`]) runs once for the whole hunk, the first time a
    /// line asks for its pair, so not at all for a hunk where the word step
    /// follows no range.
    fn read_added(&self, hunk: &Hunk, steps: &mut [Option<WordStep<'t>>], out: &mut Out<'_>) {
        let removed = self.fork.get(hunk.old.clone()).unwrap_or_default();
        let added = self.tip.get(hunk.new.clone()).unwrap_or_default();
        let mut pairs: Option<Vec<Option<usize>>> = None;
        for (offset, &text) in added.iter().enumerate() {
            let index = hunk.new.start + offset;
            let Some(survival) = self.gone.get(index).copied().flatten() else {
                continue;
            };
            if is_blank(text) || self.held_by_r8(text) {
                continue;
            }
            let pair = || {
                pairs
                    .get_or_insert_with(|| words::pair_hunk(removed, added))
                    .get(offset)
                    .copied()
                    .flatten()
                    .and_then(|at| removed.get(at))
                    .copied()
            };
            match self.judge((index, text), (survival, &mut *steps), pair) {
                Judged::Lost(kind) => out.lost(
                    entry(self.path, kind, Some(number(index)), Some(shown(text))),
                    // The place of a line the survival diff deletes or
                    // replaces: the release's lines of that hunk.
                    || {
                        Place::Lines(
                            self.survival
                                .get(survival)
                                .map(|hunk| vec![hunk.new.clone()])
                                .unwrap_or_default(),
                        )
                    },
                ),
                Judged::HeldByWords(holding) => out.held_by_words.push(HeldByWords {
                    path: self.path.to_owned(),
                    line: number(index),
                    text: shown(text),
                    release_lines: holding
                        .into_iter()
                        .map(|at| ReleaseLine {
                            line: number(at),
                            text: shown(self.release.get(at).copied().unwrap_or_default()),
                        })
                        .collect(),
                }),
            }
        }
    }

    /// R8: whether `line` is a line of the release's one `[Unreleased]`
    /// section, trailing whitespace aside, in a release log.
    fn held_by_r8(&self, line: &[u8]) -> bool {
        self.unreleased
            .get_or_init(|| {
                changelog_union::eligible(self.path)
                    .then(|| changelog_union::unreleased_lines(self.release_text))
                    .flatten()
            })
            .as_ref()
            .is_some_and(|held| held.contains(line.trim_ascii_end()))
    }

    /// Judges the tip's line `text` at `index`, which the survival hunk at
    /// `survival` deletes or replaces. A deletion loses it. In a replaced
    /// range, the range's word step is built first, or taken from `steps`:
    /// a range that holds more than [`WORD_LIMIT`] words on either side
    /// loses the line by the line rule, and its line is not paired. Else
    /// `pair` gives the line that it replaced in the member's hunk, and the
    /// word diff of the range decides ([`words::WordDiff::loses`]).
    fn judge(
        &self,
        (index, text): (usize, &'t [u8]),
        (survival, steps): (usize, &mut [Option<WordStep<'t>>]),
        pair: impl FnOnce() -> Option<&'t [u8]>,
    ) -> Judged {
        let Some(hunk) = self.survival.get(survival) else {
            return Judged::Lost(LostKind::Added);
        };
        if hunk.new.is_empty() {
            return Judged::Lost(LostKind::Added);
        }
        let Some(slot) = steps.get_mut(survival) else {
            return Judged::Lost(LostKind::Added);
        };
        let step = slot.get_or_insert_with(|| {
            WordStep::of(
                self.tip.get(hunk.old.clone()).unwrap_or_default(),
                self.release.get(hunk.new.clone()).unwrap_or_default(),
            )
        });
        let WordStep::Followed(diff) = step else {
            return Judged::Lost(LostKind::WordLimit);
        };
        let line = Added {
            index,
            text,
            fork: pair(),
        };
        let offset = line.index - hunk.old.start;
        if diff.loses(offset, line) {
            return Judged::Lost(LostKind::Added);
        }
        let holding = diff.holding_lines(offset);
        Judged::HeldByWords(holding.into_iter().map(|at| hunk.new.start + at).collect())
    }

    /// Reads the non-blank lines that `hunk` removes. Each is put back where
    /// a survival hunk at the hunk's place inserts it again, whatever the
    /// release holds of the lines around it, when it holds a letter or a
    /// digit ([`holds_content`]), or when the survival hunks there insert
    /// every non-blank line of the hunk again, in order (R9's whole hunk). A
    /// line of punctuation alone (`}`, `},`, `);`) is otherwise not read:
    /// another change's new code at the same place ends in such lines too,
    /// so it does not show that the member's line came back. One release
    /// line puts back one removed line at most, the first of its text. The
    /// hunk's place is the gaps between tip lines where the member removed
    /// them; a survival hunk is at that place where its tip lines' gaps meet
    /// those gaps ([`meet`]).
    fn read_removed(&self, hunk: &Hunk, out: &mut Out<'_>) {
        let mut in_order: Vec<(&[u8], usize)> = Vec::new();
        for survival in self
            .survival
            .iter()
            .filter(|survival| meet(&survival.old, &hunk.new))
        {
            for at in survival.new.clone() {
                if let Some(&line) = self.release.get(at) {
                    in_order.push((bare(line), at));
                }
            }
        }
        if in_order.is_empty() {
            return;
        }
        let removed = self.fork.get(hunk.old.clone()).unwrap_or_default();
        // R9's whole hunk: the release holds every non-blank line of it again.
        let non_blank: Vec<&[u8]> = removed
            .iter()
            .copied()
            .filter(|line| !is_blank(line))
            .map(bare)
            .collect();
        let texts: Vec<&[u8]> = in_order.iter().map(|&(text, _)| text).collect();
        let whole = is_subsequence(&non_blank, &texts);
        let mut inserted: HashMap<&[u8], VecDeque<usize>> = HashMap::new();
        for (text, at) in in_order {
            inserted.entry(text).or_default().push_back(at);
        }
        for (offset, &line) in removed.iter().enumerate() {
            if is_blank(line) || !(whole || holds_content(line)) {
                continue;
            }
            let Some(at) = inserted.get_mut(bare(line)).and_then(VecDeque::pop_front) else {
                continue;
            };
            // The place of the line: the release's line that holds it again.
            let next = at + 1;
            let holding = at..next;
            out.lost(
                entry(
                    self.path,
                    LostKind::Removed,
                    Some(number(hunk.old.start + offset)),
                    Some(shown(bare(line))),
                ),
                || Place::Lines(vec![holding]),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a reading in a test is the assertion; a panic is the failure"
    )]

    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::thread;
    use std::time::Duration;

    use super::*;

    /// A file that is not executable, holding `content`.
    pub(super) fn file(content: &str) -> Value {
        Value::File {
            executable: false,
            content: content.as_bytes().to_vec(),
        }
    }

    /// A file with the executable bit `executable`, holding `content`.
    pub(super) fn file_with_bit(executable: bool, content: &[u8]) -> Value {
        Value::File {
            executable,
            content: content.to_vec(),
        }
    }

    /// A member's reading with nothing read yet.
    fn member() -> MemberLines {
        MemberLines::new(
            "feat/m".to_owned(),
            CommitId::new("tip"),
            CommitId::new("fork"),
        )
    }

    /// A member's reading whose lost entries are `entries`, read again.
    fn member_with(entries: Vec<Lost>) -> MemberLines {
        let mut lines = member();
        lines.lost = entries;
        lines.reading = lines.settled();
        lines
    }

    /// The reading of a member whose change touches only `path`, which its
    /// fork point, its tip and the release hold as given.
    fn read(path: &str, fork: Value, tip: Value, release: Value) -> MemberLines {
        let mut lines = member();
        lines.read_path(&PathValues {
            path: path.to_owned(),
            fork,
            tip,
            release,
        });
        lines
    }

    /// Each lost entry, as its kind, line and text.
    fn lost(lines: &MemberLines) -> Vec<(LostKind, Option<u32>, Option<&str>)> {
        lines
            .lost
            .iter()
            .map(|lost| (lost.kind, lost.line, lost.text.as_deref()))
            .collect()
    }

    /// A line held only by its words, as its line and text and the
    /// release's lines that hold its words.
    type WordHeld<'l> = (u32, &'l str, Vec<(u32, &'l str)>);

    /// Each line held only by its words ([`WordHeld`]).
    fn held(lines: &MemberLines) -> Vec<WordHeld<'_>> {
        lines
            .held_by_words
            .iter()
            .map(|held| {
                let release = held
                    .release_lines
                    .iter()
                    .map(|line| (line.line, line.text.as_str()))
                    .collect();
                (held.line, held.text.as_str(), release)
            })
            .collect()
    }

    #[test]
    fn an_added_line_the_release_keeps_is_held() {
        // Given: a member that adds `new`, and a release that keeps it and
        // adds a line of its own
        let lines = read(
            "f.txt",
            file("a\nb\n"),
            file("a\nnew\nb\n"),
            file("a\nnew\nb\nother\n"),
        );

        // Then: the member is carried, with nothing to name
        assert_eq!(lines.reading, Reading::Carried);
        assert_eq!(lost(&lines), []);
        assert_eq!(held(&lines), []);
    }

    #[test]
    fn an_added_line_the_release_deletes_is_lost_and_named() {
        // Given: a release that deletes the line the member added
        let lines = read("f.txt", file("a\nb\n"), file("a\nnew\nb\n"), file("a\nb\n"));

        // Then: the line is lost, by its tip line number and text
        assert_eq!(lines.reading, Reading::Missing);
        assert_eq!(lost(&lines), [(LostKind::Added, Some(2), Some("new"))]);
    }

    #[test]
    fn an_added_line_another_change_wrapped_is_held_by_its_words() {
        // Given: a member that adds a call, and a release that holds the
        // call wrapped in another (K11 (3))
        let lines = read(
            "lib.js",
            file("import x\nvalue = 1\nlog()\n"),
            file("import x\nvalue = 1\nrun(value, 2);\nlog()\n"),
            file("import x\nvalue = 1\nheld(run(value, 2));\nlog()\n"),
        );

        // Then: the member is carried, and the line is named as held only
        // by its words, with the release's line that holds them
        assert_eq!(lines.reading, Reading::Carried);
        assert_eq!(
            lines.held_by_words,
            [HeldByWords {
                path: "lib.js".to_owned(),
                line: 3,
                text: "run(value, 2);".to_owned(),
                release_lines: vec![ReleaseLine {
                    line: 3,
                    text: "held(run(value, 2));".to_owned(),
                }],
            }]
        );
    }

    #[test]
    fn a_removed_hunk_the_release_puts_back_whole_is_lost() {
        // Given: a member that removes `x` and `y`, and a release that
        // holds both again where they were (K11 (8))
        let lines = read(
            "f.txt",
            file("a\nx\ny\nb\n"),
            file("a\nb\n"),
            file("a\nx\ny\nb\n"),
        );

        // Then: each removed line is lost, by its fork point's line number
        assert_eq!(lines.reading, Reading::Missing);
        assert_eq!(
            lost(&lines),
            [
                (LostKind::Removed, Some(2), Some("x")),
                (LostKind::Removed, Some(3), Some("y")),
            ]
        );
    }

    #[test]
    fn a_removed_hunk_the_release_puts_back_in_part_is_lost() {
        // Given: a member that removes `x` and `y`, and a release that
        // holds `x` again
        let part = read(
            "f.txt",
            file("a\nx\ny\nb\n"),
            file("a\nb\n"),
            file("a\nx\nb\n"),
        );
        // And: a member that removes `a`, `b` and `c`, and a release that
        // holds `a` and `c` again with an edited `b` between them, as a
        // modify/delete conflict resolved toward the edit leaves it
        let edited = read(
            "f.txt",
            file("p\na\nb\nc\nq\n"),
            file("p\nq\n"),
            file("p\na\nX\nc\nq\n"),
        );
        // And: a member that empties a file, and a release that holds the
        // file again with one line edited
        let emptied = read("f.txt", file("a\nb\nc\n"), file(""), file("a\nB\nc\n"));
        // And: a member that removes `a`, `b` and `c`, and a release that
        // holds `c` again, alone
        let last = read(
            "f.txt",
            file("p\na\nb\nc\nq\n"),
            file("p\nq\n"),
            file("p\nc\nq\n"),
        );
        // And: a member that removes a doc comment, a function's first line,
        // its body and its `}`, and a release that holds all of them again,
        // the body edited
        let function = read(
            "f.ts",
            file("a\n/** Doc. */\nfunction f() {\n  return 1;\n}\nb\n"),
            file("a\nb\n"),
            file("a\n/** Doc. */\nfunction f() {\n  return 2;\n}\nb\n"),
        );

        // Then: each removed line that holds a letter or a digit and that
        // the release holds again is lost, by its fork point's line number;
        // the `}` is not read
        let removed = |entries: &[(u32, &'static str)]| -> Vec<_> {
            entries
                .iter()
                .map(|&(line, text)| (LostKind::Removed, Some(line), Some(text)))
                .collect()
        };
        for (lines, wanted) in [
            (part, removed(&[(2, "x")])),
            (edited, removed(&[(2, "a"), (4, "c")])),
            (emptied, removed(&[(1, "a"), (3, "c")])),
            (last, removed(&[(4, "c")])),
            (
                function,
                removed(&[(2, "/** Doc. */"), (3, "function f() {")]),
            ),
        ] {
            assert_eq!(lines.reading, Reading::Missing);
            assert_eq!(lost(&lines), wanted);
        }
    }

    #[test]
    fn a_removed_line_of_punctuation_alone_the_release_holds_again_is_not_read() {
        // Given: a member that removes a call and a lone `}`, and a release
        // that holds the `}` again (K11 (9))
        let brace = read(
            "f.txt",
            file("a\n  y();\n}\nb\n"),
            file("a\nb\n"),
            file("a\n}\nb\n"),
        );
        // And: a member that removes two lines `}`, and a release that holds
        // one `}` again
        let braces = read(
            "f.txt",
            file("a\n  }\n}\n}\nb\n"),
            file("a\n  }\nb\n"),
            file("a\n  }\n}\nb\n"),
        );
        // And: a member that removes a method and its `},`, and a release
        // where another change's new method at the same place ends in `},`
        let neighbour = read(
            "f.ts",
            file("{\n  a: 1,\n  b: () => {\n  },\n}\n"),
            file("{\n  a: 1,\n}\n"),
            file("{\n  a: 1,\n  c: () => {\n    go();\n  },\n}\n"),
        );

        // Then: each hunk removed a line that the release does not hold
        // again, so it is not back whole, and a `}` or `},` the release holds
        // there does not show that the member's line came back: each member
        // is carried
        for lines in [brace, braces, neighbour] {
            assert_eq!(lines.reading, Reading::Carried);
            assert_eq!(lost(&lines), []);
        }
    }

    #[test]
    fn a_removed_hunk_of_punctuation_alone_put_back_whole_is_lost() {
        // Given: a member that removes a stray `}`, and a release that holds
        // it again
        let stray = read(
            "f.txt",
            file("a\n}\nb\n"),
            file("a\nb\n"),
            file("a\n}\nb\n"),
        );
        // And: a member that removes a markdown rule, and a release that
        // holds it again
        let rule = read(
            "f.md",
            file("a\n\n---\n\nb\n"),
            file("a\n\nb\n"),
            file("a\n\n---\n\nb\n"),
        );
        // And: a member that removes two lines `}`, and a release that holds
        // both again
        let braces = read(
            "f.txt",
            file("a\n  }\n}\n}\nb\n"),
            file("a\n  }\nb\n"),
            file("a\n  }\n}\n}\nb\n"),
        );

        // Then: the hunk is back whole, as R9 reads it, so each of its lines
        // is lost, punctuation or not
        for (lines, wanted) in [
            (stray, vec![(LostKind::Removed, Some(2), Some("}"))]),
            (rule, vec![(LostKind::Removed, Some(3), Some("---"))]),
            (
                braces,
                vec![
                    (LostKind::Removed, Some(3), Some("}")),
                    (LostKind::Removed, Some(4), Some("}")),
                ],
            ),
        ] {
            assert_eq!(lines.reading, Reading::Missing);
            assert_eq!(lost(&lines), wanted);
        }
    }

    #[test]
    fn a_removed_hunk_the_release_holds_no_line_of_is_carried() {
        // Given: a member that removes `a`, `b` and `c`; one release that
        // keeps the removal, and one that writes each line back edited
        let kept = read(
            "f.txt",
            file("p\na\nb\nc\nq\n"),
            file("p\nq\n"),
            file("p\nq\n"),
        );
        let edited = read(
            "f.txt",
            file("p\na\nb\nc\nq\n"),
            file("p\nq\n"),
            file("p\nA\nB\nC\nq\n"),
        );

        // Then: neither holds a removed line again, so both read carried
        for lines in [kept, edited] {
            assert_eq!(lines.reading, Reading::Carried);
            assert_eq!(lost(&lines), []);
        }
    }

    #[test]
    fn a_removed_line_counts_as_put_back_only_at_the_hunks_place() {
        // Given: a member that removes the first line, and a release that
        // holds it again two lines further down
        let elsewhere = read(
            "f.txt",
            file("x\na\nb\nc\n"),
            file("a\nb\nc\n"),
            file("a\nb\nx\nc\n"),
        );
        // Then: it is not put back at the hunk's place, so it is carried
        assert_eq!(elsewhere.reading, Reading::Carried);

        // Given: a member that removes `x` between `a` and `b`, and a
        // release that replaces `a` with two lines, the second of them `x`
        let edge = read(
            "f.txt",
            file("a\nx\nb\n"),
            file("a\nb\n"),
            file("a2\nx\nb\n"),
        );
        // Then: the replaced range's gaps meet the hunk's at its edge, so
        // `x` is put back
        assert_eq!(lost(&edge), [(LostKind::Removed, Some(2), Some("x"))]);
    }

    /// A release log whose `[Unreleased]` section holds one `### Fixed`
    /// list: the fork point's, and the member's, which adds `- Member.`
    /// above the base entry.
    const LOG_FORK: &str = "## [Unreleased]\n\n### Fixed\n\n- Base.\n\n## [1.0.0]\n\n- Old.\n";
    const LOG_TIP: &str =
        "## [Unreleased]\n\n### Fixed\n\n- Member.\n- Base.\n\n## [1.0.0]\n\n- Old.\n";
    /// The release's log: another member's entry where the member wrote
    /// its own, and the member's entry joined below the base entry, with
    /// trailing spaces.
    const LOG_JOINED: &str = "## [Unreleased]\n\n### Fixed\n\n- Other.\n- Base.\n- Member.  \n\n\
                              ## [1.0.0]\n\n- Old.\n";

    #[test]
    fn a_release_log_entry_the_unreleased_section_holds_is_held_wherever_it_moved() {
        // Given: the member's entry, which the line diff loses at its
        // place, and which the release's one `[Unreleased]` section holds
        // further down (K9 (1))
        for name in ["CHANGELOG.md", "docs/RELEASE_NOTES.md"] {
            let lines = read(name, file(LOG_FORK), file(LOG_TIP), file(LOG_JOINED));

            // Then: R8 holds it
            assert_eq!(lines.reading, Reading::Carried, "{name}");
            assert_eq!(lost(&lines), [], "{name}");
        }

        // Given: the same lines in a file that is no release log (K9 (3))
        let notes = read("NOTES.md", file(LOG_FORK), file(LOG_TIP), file(LOG_JOINED));
        // Then: the entry is lost
        assert_eq!(
            lost(&notes),
            [(LostKind::Added, Some(5), Some("- Member."))]
        );
    }

    #[test]
    fn a_release_log_entry_is_not_held_by_two_unreleased_sections_or_a_released_one() {
        // Given: a release log with a second `## [Unreleased]` heading line
        let two = format!("{LOG_JOINED}\n## [Unreleased]\n");
        // And: a release log that holds the member's entry only in a
        // released section (K9 (2))
        let released = "## [Unreleased]\n\n### Fixed\n\n- Other.\n- Base.\n\n## [1.0.0]\n\n\
                        - Member.\n- Old.\n";

        for release in [two.as_str(), released] {
            // When: the member's entry is read against it
            let lines = read("CHANGELOG.md", file(LOG_FORK), file(LOG_TIP), file(release));

            // Then: R8 does not hold it
            assert_eq!(lines.reading, Reading::Missing, "{release}");
            assert_eq!(
                lost(&lines),
                [(LostKind::Added, Some(5), Some("- Member."))],
                "{release}"
            );
        }
    }

    #[test]
    fn a_conflict_in_the_members_path_makes_it_inconclusive() {
        // Given: a release that holds a conflict in the member's path
        // (K11 (11)), and a member whose tip holds one (K11 (18))
        let in_release = read("f.txt", file("a\n"), file("b\n"), Value::Conflict);
        let at_tip = read("f.txt", file("a\n"), Value::Conflict, file("b\n"));

        // Then: each reads inconclusive, and names the path and where the
        // conflict is
        assert_eq!(in_release.reading, Reading::Inconclusive);
        assert_eq!(
            lost(&in_release),
            [(LostKind::Conflict, None, Some("in the release"))]
        );
        assert_eq!(at_tip.reading, Reading::Inconclusive);
        assert_eq!(
            lost(&at_tip),
            [(LostKind::Conflict, None, Some("at the member's tip"))]
        );

        // Given: a member with such a path and a lost line in another path
        let mut both = member();
        both.read_path(&PathValues {
            path: "f.txt".to_owned(),
            fork: file("a\n"),
            tip: file("b\n"),
            release: Value::Conflict,
        });
        both.read_path(&PathValues {
            path: "g.txt".to_owned(),
            fork: file("a\n"),
            tip: file("a\nnew\n"),
            release: file("a\n"),
        });
        // Then: the lost line makes it missing
        assert_eq!(both.reading, Reading::Missing);
    }

    #[test]
    fn a_path_that_is_not_text_is_carried_where_the_release_holds_the_tips_value() {
        // Given: a binary file, a symlink and a submodule that the release
        // holds as the tip holds them
        let binary = read("a.bin", file("\0old"), file("\0new"), file("\0new"));
        let link = Value::Symlink {
            target: "a.txt".to_owned(),
        };
        let symlink = read("link", Value::Absent, link.clone(), link.clone());
        let sub = Value::Submodule {
            commit: "abc123".to_owned(),
        };
        let submodule = read("sub", Value::Absent, sub.clone(), sub.clone());
        // Then: each is carried
        for lines in [binary, symlink, submodule] {
            assert_eq!(lines.reading, Reading::Carried);
        }

        // Given: the release holds another version of each
        let binary = read("a.bin", file("\0old"), file("\0new"), file("\0other"));
        let other = Value::Symlink {
            target: "b.txt".to_owned(),
        };
        let symlink = read("link", Value::Absent, link, other);
        let submodule = read("sub", Value::Absent, sub, Value::Absent);
        // Then: each is lost as a file, with what the member made it
        assert_eq!(
            lost(&binary),
            [(LostKind::File, None, Some("a binary file"))]
        );
        assert_eq!(
            lost(&symlink),
            [(LostKind::File, None, Some("a symlink to a.txt"))]
        );
        assert_eq!(
            lost(&submodule),
            [(LostKind::File, None, Some("a submodule at abc123"))]
        );
    }

    #[test]
    fn a_deleted_file_is_carried_where_the_release_does_not_hold_it() {
        // Given: a member that deletes a file
        let gone = read("f.txt", file("x\n"), Value::Absent, Value::Absent);
        let kept = read("f.txt", file("x\n"), Value::Absent, file("x\n"));

        // Then: a release without it carries the member, and one that still
        // holds it does not
        assert_eq!(gone.reading, Reading::Carried);
        assert_eq!(lost(&kept), [(LostKind::File, None, Some("deleted"))]);
    }

    #[test]
    fn a_changed_text_file_the_release_no_longer_holds_is_lost_as_a_file() {
        // Given: a member that removes a line of a file, one that adds a
        // line to it, and a release that holds no file there (another change
        // moved or removed it)
        let removed = read("g.txt", file("a\nb\nc\n"), file("a\nc\n"), Value::Absent);
        let added = read("g.txt", file("a\n"), file("a\nb\n"), Value::Absent);

        // Then: each is lost as a file absent from the release, whose
        // absence holds no removal; the added line is lost too
        let gone = (LostKind::File, None, Some("absent from the release"));
        assert_eq!(lost(&removed), [gone]);
        assert_eq!(lost(&added), [gone, (LostKind::Added, Some(2), Some("b"))]);

        // And: the removal is carried where the release holds the file
        // without the line, and a file the member added reads as before
        let held = read("g.txt", file("a\nb\nc\n"), file("a\nc\n"), file("a\nc\n"));
        assert_eq!(held.reading, Reading::Carried);
        let new = read("g.txt", Value::Absent, file("b\n"), Value::Absent);
        assert_eq!(lost(&new), [(LostKind::Added, Some(1), Some("b"))]);
    }

    #[test]
    fn an_executable_bit_is_carried_where_the_release_has_the_tips_bit() {
        // Given: a member that sets the bit of a text file, and a release
        // that lacks it (K11 (10))
        let lacking = read(
            "run.sh",
            file_with_bit(false, b"x\n"),
            file_with_bit(true, b"x\n"),
            file_with_bit(false, b"x\n"),
        );
        // Then: the bit is lost, and named
        assert_eq!(lacking.reading, Reading::Missing);
        assert_eq!(
            lost(&lacking),
            [(LostKind::Mode, None, Some("executable yes"))]
        );

        // Given: a release that has the bit, and another text, which is not
        // the member's change
        let kept = read(
            "run.sh",
            file_with_bit(false, b"x\n"),
            file_with_bit(true, b"x\n"),
            file_with_bit(true, b"y\n"),
        );
        // And: a binary file whose bit the member clears, and a release
        // that cleared it too
        let binary = read(
            "tool.bin",
            file_with_bit(true, b"\0tool"),
            file_with_bit(false, b"\0tool"),
            file_with_bit(false, b"\0another tool"),
        );
        // Then: both are carried
        assert_eq!(kept.reading, Reading::Carried);
        assert_eq!(binary.reading, Reading::Carried);
    }

    #[test]
    fn an_added_files_bit_is_lost_where_the_release_holds_the_file_with_the_other_bit() {
        // Given: a member that adds an executable file and one that is not,
        // and releases that hold each with the other bit
        let cleared = read(
            "run.sh",
            Value::Absent,
            file_with_bit(true, b"x\n"),
            file_with_bit(false, b"x\n"),
        );
        let set = read(
            "notes.txt",
            Value::Absent,
            file_with_bit(false, b"x\n"),
            file_with_bit(true, b"x\n"),
        );
        // Then: each bit is lost, and named
        assert_eq!(
            lost(&cleared),
            [(LostKind::Mode, None, Some("executable yes"))]
        );
        assert_eq!(lost(&set), [(LostKind::Mode, None, Some("executable no"))]);

        // Given: releases that keep the file whole, with its bit, beside
        // another file, or lack the file
        let kept = read(
            "run.sh",
            Value::Absent,
            file_with_bit(true, b"x\n"),
            file_with_bit(true, b"x\n"),
        );
        let absent = read(
            "run.sh",
            Value::Absent,
            file_with_bit(true, b"x\n"),
            Value::Absent,
        );
        // Then: the first is carried, and the second lacks the line alone:
        // its missing bit adds nothing
        assert_eq!(kept.reading, Reading::Carried);
        assert_eq!(lost(&absent), [(LostKind::Added, Some(1), Some("x"))]);
    }

    #[test]
    fn a_text_file_the_release_holds_as_a_binary_file_is_lost_whole() {
        // Given: a member that adds a text file, and one that changes one,
        // and releases that hold each with the member's lines and a NUL byte
        let added = read("f.txt", Value::Absent, file("a\nc\n"), file("a\nc\n\0\n"));
        let changed = read("f.txt", file("a\nb\n"), file("a\nc\n"), file("a\nc\n\0\n"));
        // Then: each file is lost whole, and named as text
        for lines in [added, changed] {
            assert_eq!(lines.reading, Reading::Missing);
            assert_eq!(lost(&lines), [(LostKind::File, None, Some("a text file"))]);
        }
    }

    #[test]
    fn an_added_file_with_no_non_blank_line_is_carried_where_the_release_holds_it_whole() {
        // Given: a member that adds an empty file and one of blank lines
        for content in ["", "\n  \n"] {
            // When: the release holds the same file there, another one, or
            // none
            let held = read("e.txt", Value::Absent, file(content), file(content));
            let other = read("e.txt", Value::Absent, file(content), file("other\n"));
            let absent = read("e.txt", Value::Absent, file(content), Value::Absent);

            // Then: the first carries it; the second, which can put back a
            // line the member's history emptied out, is left to a person;
            // the third lacks it
            assert_eq!(held.reading, Reading::Carried, "{content:?}");
            assert_eq!(other.reading, Reading::Inconclusive, "{content:?}");
            assert_eq!(lost(&other)[0].0, LostKind::AddedFileChanged, "{content:?}");
            assert!(other.lost[0].text.is_some(), "{content:?}");
            assert_eq!(
                lost(&absent),
                [(LostKind::File, None, Some("an empty file"))],
                "{content:?}"
            );
        }
    }

    #[test]
    fn an_added_file_the_release_changed_is_left_to_a_person() {
        // Given: a member that adds `f.txt` as `a`, `c`, and a release that
        // holds another version of it with both lines (a line the member's
        // history removed, put back, or another change's edit)
        let changed = read("f.txt", Value::Absent, file("a\nc\n"), file("a\nb\nc\n"));
        // Then: the member is inconclusive, with the file and a digest of
        // the release's non-blank lines named
        assert_eq!(changed.reading, Reading::Inconclusive);
        assert_eq!(lost(&changed)[0].0, LostKind::AddedFileChanged);
        assert!(changed.lost[0].text.is_some());
        assert!(!changed.holds_every_line());
        assert!(!changed.conflicted_only_at_tip());

        // Given: a release that lacks a line of it, and a member that changes
        // a file the fork point holds in the same way
        let lacking = read("f.txt", Value::Absent, file("a\nc\n"), file("a\nb\n"));
        let modified = read("f.txt", file("a\n"), file("a\nc\n"), file("a\nb\nc\n"));
        // Then: the first is missing its line, and names no other entry; the
        // second is read line by line and carried
        assert_eq!(lost(&lacking), [(LostKind::Added, Some(2), Some("c"))]);
        assert_eq!(modified.reading, Reading::Carried);

        // Given: a release that drops a blank line of the added file, or
        // adds one, and holds every other line as the tip does
        let dropped = read("f.txt", Value::Absent, file("a\n\nc\n"), file("a\nc\n"));
        let blank = read("f.txt", Value::Absent, file("a\nc\n"), file("a\n\nc\n"));
        // Then: both are carried: the reading reads no blank line
        assert_eq!(dropped.reading, Reading::Carried);
        assert_eq!(blank.reading, Reading::Carried);

        // Given: a release before that changed the file's non-blank lines,
        // and one that held the same lines with a blank line added
        let mut different = read("f.txt", Value::Absent, file("a\nc\n"), file("a\nb\nc\n"));
        let previous_different = read("f.txt", Value::Absent, file("a\nc\n"), file("a\nc\nd\n"));
        let mut same = read("f.txt", Value::Absent, file("a\nc\n"), file("a\nb\nc\n"));
        let previous_same = read("f.txt", Value::Absent, file("a\nc\n"), file("a\n\nb\nc\n"));
        assert_ne!(different.lost[0].text, previous_different.lost[0].text);
        assert_eq!(same.lost[0].text, previous_same.lost[0].text);

        // When: each reading carries forward what the release before lacked
        different.carry_forward(&previous_different);
        same.carry_forward(&previous_same);
        // Then: an entry whose file changed differently is not carried
        // forward (plant A carries every entry unconditionally), while one
        // that holds the same non-blank lines is
        assert_eq!(different.reading, Reading::Inconclusive);
        assert_eq!(same.reading, Reading::CarriedForward);
    }

    #[test]
    fn a_range_of_more_than_30000_words_is_not_followed_by_words() {
        // Given: a member that changes line 2, and a release that replaces
        // it with a line holding its words and 30001 more (K11 (17))
        let fork = file("keep\nkey = 1\nend\n");
        let tip = file("keep\nkey = 2\nend\n");
        let over = format!("keep\nkey = 2{}\nend\n", " w".repeat(30_001));
        let lines = read("big.txt", fork.clone(), tip.clone(), file(&over));

        // Then: the line is lost, and the range is named as not followed
        assert_eq!(lines.reading, Reading::Missing);
        assert_eq!(
            lost(&lines),
            [(LostKind::WordLimit, Some(2), Some("key = 2"))]
        );
        assert_eq!(
            lines.word_step_skipped,
            [SkippedRange {
                path: "big.txt".to_owned(),
                first_line: 2,
                last_line: 2,
                tip_words: 3,
                release_words: 30_004,
            }]
        );

        // Given: the same with exactly 30000 words in the release's range
        let limit = format!("keep\nkey = 2{}\nend\n", " w".repeat(29_997));
        let lines = read("big.txt", fork, tip, file(&limit));
        // Then: the word step follows it, and holds the line by its words;
        // the release's line is named cut at 300 characters
        assert_eq!(lines.reading, Reading::Carried);
        assert_eq!(lines.word_step_skipped, []);
        let word_held = held(&lines);
        assert_eq!(word_held.len(), 1);
        let (line, text, release) = &word_held[0];
        assert_eq!((*line, *text), (2, "key = 2"));
        let (release_line, release_text) = release[0];
        assert_eq!(release_line, 2);
        assert_eq!(release_text.chars().count(), TEXT_CAP + 1);
        assert!(release_text.starts_with("key = 2 w w"), "{release_text}");
        assert!(release_text.ends_with('…'), "{release_text}");
    }

    #[test]
    fn a_hunk_where_the_word_step_follows_no_range_is_not_paired() {
        // Given: a hunk that removes one line of 20000 words and adds two
        // such lines, each with one word changed; a release that replaces
        // both with one line, so that the range holds 40000 words
        let words: Vec<String> = (0..20_000).map(|at| format!("w{}", at * 7 % 50)).collect();
        let changed = |at: usize, word: &str| {
            let mut edited = words.clone();
            edited[at] = word.to_owned();
            edited.join(" ")
        };
        let (one, two) = (changed(5_000, "one"), changed(15_000, "two"));
        let fork = file(&format!("keep\n{}\nend\n", words.join(" ")));
        let tip = file(&format!("keep\n{one}\n{two}\nend\n"));
        let release = file(&format!("keep\n{one} {two}\nend\n"));
        super::difflib::made();

        // When: the member is read
        let lines = read("big.txt", fork, tip, release);

        // Then: the word step follows no range of the hunk, so no matcher
        // was made: its lines are not paired
        let made = super::difflib::made();
        assert!(made.is_empty(), "{made:?}");
        // And: the range is named as not followed
        assert_eq!(lines.word_step_skipped.len(), 1);
    }

    #[test]
    fn a_removed_argument_put_back_beside_another_is_lost() {
        // Given: M changes `call(a, insecure=True)` to `call(a)`, and the
        // release holds `call(a, insecure=True, timeout=5)` (K11 (12))
        let lines = read(
            "lib.py",
            file("call(a, insecure=True)\n"),
            file("call(a)\n"),
            file("call(a, insecure=True, timeout=5)\n"),
        );

        // Then: the release inserts every word M removed at the line, so
        // the line is lost
        assert_eq!(lost(&lines), [(LostKind::Added, Some(1), Some("call(a)"))]);
    }

    #[test]
    fn a_whitespace_change_is_held_only_byte_for_byte() {
        // Given: M re-indents four lines; the release keeps their old
        // indentation, and N changed one of them (K11 (13))
        let fork = file("  a = 1\n  b = 2\n  c = 3\n  d = 4\n");
        let tip = file("    a = 1\n    b = 2\n    c = 3\n    d = 4\n");
        let lines = read(
            "lib.py",
            fork.clone(),
            tip.clone(),
            file("  a = 1\n  b = 2\n  c = 30\n  d = 4\n"),
        );
        // Then: each of the four lines is lost, and the three old lines that
        // the release holds again are put back
        assert_eq!(
            lost(&lines),
            [
                (LostKind::Added, Some(1), Some("    a = 1")),
                (LostKind::Added, Some(2), Some("    b = 2")),
                (LostKind::Added, Some(3), Some("    c = 3")),
                (LostKind::Added, Some(4), Some("    d = 4")),
                (LostKind::Removed, Some(1), Some("  a = 1")),
                (LostKind::Removed, Some(2), Some("  b = 2")),
                (LostKind::Removed, Some(4), Some("  d = 4")),
            ]
        );

        // Given: a release that keeps the lines byte for byte
        let kept = read(
            "lib.py",
            fork,
            tip,
            file("    a = 1\n    b = 2\n    c = 3\n    d = 4\nmore\n"),
        );
        // Then: they are held
        assert_eq!(kept.reading, Reading::Carried);
    }

    #[test]
    fn a_line_the_release_replaced_whole_keeps_none_of_its_words_and_is_lost() {
        // Given: M changes `call(a, b)` to `call(a)`, and the release holds
        // N's `pass` in its place (K11 (14))
        let lines = read(
            "lib.py",
            file("call(a, b)\n"),
            file("call(a)\n"),
            file("pass\n"),
        );

        // Then: the line is lost
        assert_eq!(lost(&lines), [(LostKind::Added, Some(1), Some("call(a)"))]);
    }

    #[test]
    fn the_fifth_runs_synthetic_checks_read_as_the_prototype_read_them() {
        // Given: an added `}` whose `}` the release keeps in `});`
        let brace = read(
            "f.js",
            file("a\nb\n"),
            file("a\n}\nb\n"),
            file("a\n});\nb\n"),
        );
        // Then: it is held by its words
        assert_eq!(held(&brace), [(2, "}", vec![(2, "});")])]);

        // Given: `x = f(a)` changed to `x = f(a);`, and the release holds
        // `y = g(b);`
        let semicolon = read(
            "f.js",
            file("x = f(a)\n"),
            file("x = f(a);\n"),
            file("y = g(b);\n"),
        );
        // Then: the member's `;` is kept, so it is held by its words
        assert_eq!(held(&semicolon), [(1, "x = f(a);", vec![(1, "y = g(b);")])]);

        // Given: `alpha beta gamma` changed to `alpha beta`, and the release
        // holds `delta epsilon`
        let none_kept = read(
            "f.txt",
            file("alpha beta gamma\n"),
            file("alpha beta\n"),
            file("delta epsilon\n"),
        );
        // Then: no word of it is kept, so it is lost
        assert_eq!(
            lost(&none_kept),
            [(LostKind::Added, Some(1), Some("alpha beta"))]
        );

        // Given: an added line whose words the release keeps and extends
        let extended = read(
            "f.js",
            file("a\nb\n"),
            file("a\nfoo(bar)\nb\n"),
            file("a\nfoo(bar, baz)\nb\n"),
        );
        // Then: it is held by its words
        assert_eq!(
            held(&extended),
            [(2, "foo(bar)", vec![(2, "foo(bar, baz)")])]
        );
        for lines in [brace, semicolon, extended] {
            assert_eq!(lines.reading, Reading::Carried);
        }
    }

    #[test]
    fn a_lost_line_the_release_before_lacked_too_is_carried_forward() {
        // Given: a member that adds two lines; the candidate lacks both,
        // and the previous release lacks the first
        let (fork, tip) = (file("a\n"), file("a\nl1\nl2\n"));
        let candidate = read("f.txt", fork.clone(), tip.clone(), file("a\n"));
        let previous = read("f.txt", fork, tip, file("a\nl2\n"));

        // When: the candidate carries forward what the previous lacked
        let mut one_more = candidate.clone();
        one_more.carry_forward(&previous);
        // Then: only the first line is carried forward, so it is missing
        let forward: Vec<bool> = one_more
            .lost
            .iter()
            .map(|lost| lost.carried_forward)
            .collect();
        assert_eq!(forward, [true, false]);
        assert_eq!(one_more.reading, Reading::Missing);

        // Given: a previous release that lacks both lines
        let both = candidate.clone();
        // When/Then: the member reads carried forward
        let mut same = candidate;
        same.carry_forward(&both);
        assert_eq!(same.reading, Reading::CarriedForward);
    }

    #[test]
    fn entries_a_resolution_kept_beside_other_members_entries_are_held() {
        // Given: Rocq's `dev/doc/critical-bugs.md`, cut down to the two
        // places where a member adds entries, one to the table of contents
        // and three below it; a release that holds the member's entries
        // first at each place, with other members' entries after them, as a
        // hand resolution of the conflicts there wrote them
        let (base, member, release) = (
            include_str!("../tests/fixtures/side_by_side/critical-bugs/base.md"),
            include_str!("../tests/fixtures/side_by_side/critical-bugs/member.md"),
            include_str!("../tests/fixtures/side_by_side/critical-bugs/release.md"),
        );
        let path = "dev/doc/critical-bugs.md";

        // Then: the member is carried, with nothing to name
        let lines = read(path, file(base), file(member), file(release));
        assert_eq!(lines.reading, Reading::Carried);
        assert_eq!(lost(&lines), []);
        assert_eq!(held(&lines), []);
        assert!(lines.holds_every_line());
    }

    #[test]
    fn a_deletion_beside_another_members_rewrite_is_carried_and_put_back_is_lost() {
        // Given: a member that deletes the two `let` lines after a `raise`
        // line, and another member that rewrote the `raise` line and
        // inserted lines after it
        let fork =
            file("fail =\n  raise X in\n  let first = 1 in\n  let second = 2 in\n  fail ()\n");
        let member = file("fail =\n  raise X in\n  fail ()\n");

        // When: the release holds the other member's lines and the deletion
        let both = file("fail =\n  raise X\n  and note = 1\n  and trace = 2 in\n  fail ()\n");
        let lines = read("f.ml", fork.clone(), member.clone(), both);
        // Then: the member is carried, with nothing to name
        assert_eq!(lines.reading, Reading::Carried);
        assert_eq!(lost(&lines), []);
        assert_eq!(held(&lines), []);
        assert!(lines.holds_every_line());

        // When: the release holds the other member's lines and puts the two
        // `let` lines back
        let put_back = file(
            "fail =\n  raise X\n  and note = 1\n  and trace = 2 in\n  let first = 1 in\n  \
             let second = 2 in\n  fail ()\n",
        );
        let lines = read("f.ml", fork, member, put_back);
        // Then: the member is missing each removed line, put back
        assert_eq!(lines.reading, Reading::Missing);
        assert_eq!(
            lost(&lines),
            [
                (LostKind::Removed, Some(3), Some("  let first = 1 in")),
                (LostKind::Removed, Some(4), Some("  let second = 2 in")),
            ]
        );
        assert!(!lines.holds_every_line());
    }

    #[test]
    fn a_line_held_only_by_its_words_is_not_held_as_the_member_left_it() {
        // Given: a member that adds a call, and a release that holds the
        // call wrapped in another
        let lines = read(
            "lib.js",
            file("import x\nvalue = 1\nlog()\n"),
            file("import x\nvalue = 1\nrun(value, 2);\nlog()\n"),
            file("import x\nvalue = 1\nheld(run(value, 2));\nlog()\n"),
        );

        // Then: the member reads carried, but its line is held only by its
        // words, so the release does not hold every line as the member
        // left it
        assert_eq!(lines.reading, Reading::Carried);
        assert_eq!(held(&lines).len(), 1);
        assert!(!lines.holds_every_line());
    }

    #[test]
    fn a_removed_line_put_back_only_in_the_candidate_is_not_carried_forward() {
        // Given: a member that removes `a`, `b` and `c`; the previous
        // release holds `a` again, and the candidate holds `a` and `c`
        let (fork, tip) = (file("p\na\nb\nc\nq\n"), file("p\nq\n"));
        let previous = read("f.txt", fork.clone(), tip.clone(), file("p\na\nq\n"));
        let mut candidate = read("f.txt", fork, tip, file("p\na\nc\nq\n"));

        // When: the candidate carries forward what the previous lacked
        candidate.carry_forward(&previous);

        // Then: `a` is carried forward and `c`, which the candidate alone
        // puts back, is not, so the member is missing
        let forward: Vec<(Option<u32>, bool)> = candidate
            .lost
            .iter()
            .map(|lost| (lost.line, lost.carried_forward))
            .collect();
        assert_eq!(forward, [(Some(2), true), (Some(4), false)]);
        assert_eq!(candidate.reading, Reading::Missing);
    }

    #[test]
    fn a_line_another_members_own_change_rewrote_is_carried_forward() {
        // Given: a member that adds `kept two`, and a release that holds
        // `kept 2` there; another member's base holds `kept two`, and its
        // tip `kept 2`: its own change rewrote the line
        let (fork, tip) = (file("kept one\n"), file("kept one\nkept two\n"));
        let mut lines = read(
            "f.txt",
            fork.clone(),
            tip.clone(),
            file("kept one\nkept 2\n"),
        );
        let base = read(
            "f.txt",
            fork.clone(),
            tip.clone(),
            file("kept one\nkept two\n"),
        );
        let rewrote = read("f.txt", fork, tip, file("kept one\nkept 2\n"));
        assert_eq!(lines.reading, Reading::Missing);

        // When: the reading carries forward what that change rewrote
        let carried = lines.carry_forward_rewritten((&base, &[&rewrote]));

        // Then: the line is carried forward, and the member with it
        assert_eq!(carried, 1);
        assert!(lines.lost.iter().all(|lost| lost.carried_forward));
        assert_eq!(lines.reading, Reading::CarriedForward);
    }

    #[test]
    fn a_line_of_an_added_file_another_members_base_holds_with_more_lines_is_carried_forward() {
        // Given: a member that adds `f.txt` with `a` and `b`, and a release
        // that holds `a`, `B` and `c`; another member's base holds `a`, `b`
        // and `c`, every line of the member's file and one more, and its tip
        // `a`, `B` and `c`: its own change rewrote `b`
        let (fork, tip) = (Value::Absent, file("a\nb\n"));
        let mut lines = read("f.txt", fork.clone(), tip.clone(), file("a\nB\nc\n"));
        let base = read("f.txt", fork.clone(), tip.clone(), file("a\nb\nc\n"));
        let rewrote = read("f.txt", fork, tip, file("a\nB\nc\n"));
        let kinds: Vec<_> = base.lost.iter().map(|lost| lost.kind).collect();
        assert_eq!(kinds, [LostKind::AddedFileChanged]);

        // When: the reading carries forward what that change rewrote
        let carried = lines.carry_forward_rewritten((&base, &[&rewrote]));

        // Then: the base held each of the member's lines, so the rewritten
        // `b` is carried forward
        assert_eq!(carried, 1);
        assert_eq!(lines.reading, Reading::CarriedForward);
    }

    #[test]
    fn a_line_another_members_base_already_lacked_stays_lost() {
        // Given: a member that adds `kept two`, which the release lacks;
        // another member's base and tip both lack it, as a member stacked
        // on it that keeps its own base does, and a third member's base
        // and tip both hold it
        let (fork, tip) = (file("kept one\n"), file("kept one\nkept two\n"));
        let mut lines = read("f.txt", fork.clone(), tip.clone(), file("kept one\n"));
        let lacked = read("f.txt", fork.clone(), tip.clone(), file("kept one\n"));
        let held = read("f.txt", fork, tip, file("kept one\nkept two\n"));

        // When: the reading carries forward what either change rewrote
        let carried = lines.carry_forward_rewritten((&lacked, &[&lacked]))
            + lines.carry_forward_rewritten((&held, &[&held]));

        // Then: neither change rewrote it, so it stays lost
        assert_eq!(carried, 0);
        assert_eq!(lines.reading, Reading::Missing);
        assert!(lines.lost.iter().all(|lost| !lost.carried_forward));
    }

    #[test]
    fn a_removed_line_another_members_own_change_put_back_is_carried_forward() {
        // Given: a member that replaces `old` with `new`, and a release
        // that holds `old` again; another member's base holds the member's
        // `new`, and its tip `old`: its own change put the replaced line
        // back, as 66511bc3 put back what oh-my-pi's members replaced
        let (fork, tip) = (file("keep\nold\n"), file("keep\nnew\n"));
        let mut lines = read("f.txt", fork.clone(), tip.clone(), file("keep\nold\n"));
        let base = read("f.txt", fork.clone(), tip.clone(), file("keep\nnew\n"));
        let put_back = read("f.txt", fork, tip, file("keep\nold\n"));
        assert_eq!(
            lost(&lines),
            [
                (LostKind::Added, Some(2), Some("new")),
                (LostKind::Removed, Some(2), Some("old")),
            ]
        );

        // When: the reading carries forward what that change rewrote
        let carried = lines.carry_forward_rewritten((&base, &[&put_back]));

        // Then: both halves of the member's replacement are carried
        // forward: the line it added and the line it removed
        assert_eq!(carried, 2);
        assert_eq!(lines.reading, Reading::CarriedForward);
    }

    #[test]
    fn a_changed_file_another_members_own_change_deleted_is_carried_forward() {
        // Given: a member that adds `b` to `f.txt`, and a release that no
        // longer holds the file; another member's base holds the member's
        // file, and its tip holds no file there: its own change deleted it
        let (fork, tip) = (file("a\n"), file("a\nb\n"));
        let mut lines = read("f.txt", fork.clone(), tip.clone(), Value::Absent);
        let base = read("f.txt", fork.clone(), tip.clone(), file("a\nb\n"));
        let deleted = read("f.txt", fork, tip, Value::Absent);
        assert_eq!(
            lost(&lines),
            [
                (LostKind::File, None, Some(GONE_FILE)),
                (LostKind::Added, Some(2), Some("b")),
            ]
        );

        // When: the reading carries forward what that change rewrote
        let carried = lines.carry_forward_rewritten((&base, &[&deleted]));

        // Then: the file and its line are carried forward
        assert_eq!(carried, 2);
        assert_eq!(lines.reading, Reading::CarriedForward);
    }

    #[test]
    fn a_changed_file_another_members_change_made_binary_stays_lost() {
        // Given: a member that adds `b` to `f.txt`, and a release that no
        // longer holds the file; another member's base holds the member's
        // file, and its tip holds a binary file there: its change replaced
        // the text, but did not delete the file
        let (fork, tip) = (file("a\n"), file("a\nb\n"));
        let mut lines = read("f.txt", fork.clone(), tip.clone(), Value::Absent);
        let base = read("f.txt", fork.clone(), tip.clone(), file("a\nb\n"));
        let binary = read("f.txt", fork, tip, file("\0bin\n"));
        assert_eq!(lost(&binary), [(LostKind::File, None, Some(TEXT_FILE))]);

        // When: the reading carries forward what that change rewrote
        let carried = lines.carry_forward_rewritten((&base, &[&binary]));

        // Then: the file absent from the release is not the binary file
        // the change left, so nothing is carried forward
        assert_eq!(carried, 0);
        assert_eq!(lines.reading, Reading::Missing);
    }

    #[test]
    fn a_line_another_members_base_holds_as_a_binary_file_stays_lost() {
        // Given: a member that adds `f.txt` as text, and a release with no
        // file there; another member's base holds `f.txt` as a binary file,
        // and its tip holds no file there: its change deleted the binary
        // file, never the member's text
        let (fork, tip) = (Value::Absent, file("a\nb\n"));
        let mut lines = read("f.txt", fork.clone(), tip.clone(), Value::Absent);
        let binary = read("f.txt", fork.clone(), tip.clone(), file("\0bin\n"));
        let deleted = read("f.txt", fork, tip, Value::Absent);
        assert_eq!(lost(&binary), [(LostKind::File, None, Some(TEXT_FILE))]);

        // When: the reading carries forward what that change rewrote
        let carried = lines.carry_forward_rewritten((&binary, &[&deleted]));

        // Then: the base held no line of the member's, so nothing is
        // carried forward
        assert_eq!(carried, 0);
        assert_eq!(lines.reading, Reading::Missing);
    }

    #[test]
    fn a_line_another_members_base_leaves_conflicted_stays_lost() {
        // Given: a member that adds `kept two`, which the release lacks;
        // another member's base leaves the path conflicted, and its tip
        // lacks the line
        let (fork, tip) = (file("kept one\n"), file("kept one\nkept two\n"));
        let mut lines = read("f.txt", fork.clone(), tip.clone(), file("kept one\n"));
        let conflicted = read("f.txt", fork.clone(), tip.clone(), Value::Conflict);
        let lacked = read("f.txt", fork, tip, file("kept one\n"));

        // When: the reading carries forward what that change rewrote
        let carried = lines.carry_forward_rewritten((&conflicted, &[&lacked]));

        // Then: no reading shows that the base held the line, so nothing is
        // carried forward
        assert_eq!(carried, 0);
        assert_eq!(lines.reading, Reading::Missing);
    }

    #[test]
    fn a_line_another_members_base_lost_by_the_word_limit_stays_lost() {
        // Given: a member that changes `key = 1` to `key = 2`, and a
        // release that holds `key = 3`; another member's base holds
        // `key = 2` followed by more words than the word step follows, so
        // its reading loses the line by the word limit, and its tip holds
        // `key = 3`
        let (fork, tip) = (file("keep\nkey = 1\nend\n"), file("keep\nkey = 2\nend\n"));
        let over = format!("keep\nkey = 2{}\nend\n", " w".repeat(30_001));
        let mut lines = read(
            "big.txt",
            fork.clone(),
            tip.clone(),
            file("keep\nkey = 3\nend\n"),
        );
        let base = read("big.txt", fork.clone(), tip.clone(), file(&over));
        let rewrote = read("big.txt", fork, tip, file("keep\nkey = 3\nend\n"));
        assert!(
            base.lost
                .iter()
                .any(|lost| lost.kind == LostKind::WordLimit)
        );
        assert!(lines.lost.iter().any(|lost| lost.kind == LostKind::Added));

        // When: the reading carries forward what that change rewrote
        let carried = lines.carry_forward_rewritten((&base, &[&rewrote]));

        // Then: the base's reading lacks the line, under another kind, so
        // the base is not shown to hold it, and nothing is carried forward
        assert_eq!(carried, 0);
        assert_eq!(lines.reading, Reading::Missing);
    }

    #[test]
    fn the_reading_serializes_with_snake_case_fields_and_kebab_case_values() {
        // Given: a reading carried forward, with a line lost by the word
        // limit
        let over = format!("keep\nkey = 2{}\nend\n", " w".repeat(30_001));
        let (fork, tip) = (file("keep\nkey = 1\nend\n"), file("keep\nkey = 2\nend\n"));
        let mut lines = read("big.txt", fork, tip, file(&over));
        let previous = lines.clone();
        lines.carry_forward(&previous);

        // When: it is written as JSON
        let json = serde_json::to_value(&lines).expect("the reading serializes");

        // Then: its fields and values read as the report's
        assert_eq!(json["label"], "feat/m");
        assert_eq!(json["commit"], "tip");
        assert_eq!(json["fork_point"], "fork");
        assert_eq!(json["reading"], "carried-forward");
        assert_eq!(
            json["lost"],
            serde_json::json!([{
                "path": "big.txt",
                "kind": "word-limit",
                "line": 2,
                "text": "key = 2",
                "carried_forward": true,
            }])
        );
        assert_eq!(json["held_by_words"], serde_json::json!([]));
        assert_eq!(
            json["word_step_skipped"],
            serde_json::json!([{
                "path": "big.txt",
                "first_line": 2,
                "last_line": 2,
                "tip_words": 3,
                "release_words": 30_004,
            }])
        );
    }

    #[test]
    fn an_added_file_changed_entry_serializes_its_version_digest() {
        // Given: a member that adds `f.txt`, and a release that holds another
        // version of it
        let lines = read("f.txt", Value::Absent, file("a\nc\n"), file("a\nb\nc\n"));

        // When: it is written as JSON
        let json = serde_json::to_value(&lines).expect("the reading serializes");

        // Then: the unreadable entry names its kind and the stable digest of
        // the release file's non-blank lines, so a later audit can carry
        // forward only that same version
        assert_eq!(json["reading"], "inconclusive");
        assert_eq!(json["lost"][0]["kind"], "added-file-changed");
        assert_eq!(json["lost"][0]["text"], non_blank_digest(b"a\nb\nc\n"));
    }

    #[test]
    fn the_key_set_scans_keep_and_mark_what_a_scan_of_every_pair_does() {
        // Given: a reading's lost entries, and another reading's to scan them
        // against, in another order: lines added and removed, a removed line
        // with the same key and another text, paths read whole, a file added
        // and changed with the same key and another text, and with the same
        // text, a conflict both lists hold, a key repeated in both lists and
        // one repeated in the first alone, and entries already carried
        // forward
        let line = |path: &str, kind, number, text: &str| {
            entry(path, kind, Some(number), Some(text.to_owned()))
        };
        let whole = |path: &str, kind, text: &str| entry(path, kind, None, Some(text.to_owned()));
        let marked = |mut lost: Lost| {
            lost.carried_forward = true;
            lost
        };
        let entries = vec![
            line("a.rs", LostKind::Added, 1, "in both"),
            line("a.rs", LostKind::Added, 2, "here alone"),
            line("a.rs", LostKind::Removed, 3, "removed"),
            line("b.rs", LostKind::Removed, 3, "removed"),
            whole("c.bin", LostKind::File, BINARY_FILE),
            whole("d.bin", LostKind::File, "deleted"),
            whole("e.txt", LostKind::AddedFileChanged, "digest one"),
            whole("f.txt", LostKind::AddedFileChanged, "digest one"),
            conflict_entry("g.txt", ConflictAt::Tip),
            line("h.rs", LostKind::Added, 7, "repeated"),
            line("h.rs", LostKind::Added, 7, "repeated"),
            line("i.rs", LostKind::Added, 9, "repeated here"),
            line("i.rs", LostKind::Added, 9, "repeated here"),
            marked(line("j.rs", LostKind::Added, 4, "marked")),
            marked(conflict_entry("k.txt", ConflictAt::Release)),
            marked(line("h.rs", LostKind::Added, 7, "repeated")),
        ];
        let other = vec![
            line("h.rs", LostKind::Added, 7, "repeated"),
            conflict_entry("g.txt", ConflictAt::Tip),
            whole("f.txt", LostKind::AddedFileChanged, "digest one"),
            whole("e.txt", LostKind::AddedFileChanged, "digest two"),
            line("b.rs", LostKind::Added, 3, "removed"),
            line("a.rs", LostKind::Removed, 3, "removed, edited"),
            whole("c.bin", LostKind::File, BINARY_FILE),
            line("a.rs", LostKind::Added, 1, "in both"),
            line("h.rs", LostKind::Added, 7, "repeated"),
            line("z.rs", LostKind::Added, 1, "there alone"),
        ];

        // When: the entries lose what the other reading lost too, by the key
        // set and by a scan of every pair of entries
        let mut by_keys = entries.clone();
        remove_lost_in(&mut by_keys, &other);
        let mut pairwise = entries.clone();
        pairwise.retain(|lost| {
            !other.iter().any(|before| {
                before.kind == lost.kind && before.path == lost.path && before.line == lost.line
            })
        });
        // Then: both keep the same entries, in the same order, whatever the
        // texts of the same key
        assert_eq!(by_keys, pairwise);
        let kept: Vec<(&str, Option<u32>)> = by_keys
            .iter()
            .map(|lost| (lost.path.as_str(), lost.line))
            .collect();
        assert_eq!(
            kept,
            [
                ("a.rs", Some(2)),
                ("b.rs", Some(3)),
                ("d.bin", None),
                ("i.rs", Some(9)),
                ("i.rs", Some(9)),
                ("j.rs", Some(4)),
                ("k.txt", None),
            ]
        );

        // When: a reading of the entries carries forward what a reading of
        // the other entries lacks, by the key set and by a scan of every pair
        // of entries
        let mut by_keys = member_with(entries.clone());
        by_keys.carry_forward(&member_with(other.clone()));
        let mut pairwise = entries;
        for lost in &mut pairwise {
            lost.carried_forward = lost.carried_forward
                || lost.kind != LostKind::Conflict
                    && other.iter().any(|before| {
                        before.kind == lost.kind
                            && before.path == lost.path
                            && before.line == lost.line
                            && (lost.kind != LostKind::AddedFileChanged || before.text == lost.text)
                    });
        }
        // Then: both mark the same entries, and read the same: a conflict is
        // never carried forward, and a file added and changed only with the
        // same text
        assert_eq!(by_keys, member_with(pairwise));
        let forward: Vec<bool> = by_keys
            .lost
            .iter()
            .map(|lost| lost.carried_forward)
            .collect();
        assert_eq!(
            forward,
            [
                true, false, true, false, true, false, false, true, false, true, true, false,
                false, true, true, true,
            ]
        );
    }

    /// What `scan` returns, run in a thread of its own; a panic that names
    /// the scan, `name`, where it does not return within ten seconds.
    fn within_ten_seconds<T: Send + 'static>(
        name: &str,
        scan: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(scan());
        });
        match receiver.recv_timeout(Duration::from_secs(10)) {
            Ok(value) => value,
            Err(RecvTimeoutError::Timeout) => {
                panic!("`{name}` did not return within ten seconds")
            }
            Err(RecvTimeoutError::Disconnected) => panic!("`{name}` panicked"),
        }
    }

    #[test]
    fn the_key_set_scans_read_100000_lost_lines_within_ten_seconds() {
        // Given: two readings of 100,000 distinct lost lines each, the last
        // half of the first's keys the first half of the second's
        let added = |number: u32| {
            let (path, text) = (format!("f{number}.rs"), format!("line {number}"));
            entry(&path, LostKind::Added, Some(number), Some(text))
        };
        let entries: Vec<Lost> = (0..100_000).map(added).collect();
        let other: Vec<Lost> = (50_000..150_000).map(added).collect();
        let (mut carried, previous) = (member_with(entries.clone()), member_with(other.clone()));

        // When: each scan runs in a thread of its own
        let forward = within_ten_seconds("carry_forward", move || {
            carried.carry_forward(&previous);
            carried
                .lost
                .iter()
                .filter(|lost| lost.carried_forward)
                .count()
        });
        let kept = within_ten_seconds("remove_lost_in", move || {
            let mut entries = entries;
            remove_lost_in(&mut entries, &other);
            entries.len()
        });

        // Then: each returns within ten seconds, the shared half carried
        // forward and the other half kept
        assert_eq!(forward, 50_000);
        assert_eq!(kept, 50_000);
    }
}
