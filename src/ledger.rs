// allow: SIZE_OK: 3124 lines - entry type, storage, filters, and writer are one domain.
//! What agents did and decided here, in order, forever.
//!
//! [`crate::store`] holds current intent and is rewritten whole on every change:
//! `knives finish` deletes the claim that said why a branch exists, and nothing
//! remembers it afterwards. Agents then rediscover a mysterious branch by
//! archaeology, or draw a conclusion from a stale one.
//!
//! One directory of immutable markdown files per repository, beside
//! `state.json` — each entry its own file, TOML frontmatter between `+++`
//! fences, the text as the body. An entry is an event (this tool observed one
//! of its own commands) or a note (an agent asserted something), anchored to
//! the subject's tip at write time. That anchor is why the record does not
//! rot: a reader who sees the tip has moved since knows to re-verify rather
//! than inherit the conclusion. Nothing derived is stored — a recorded
//! past-tense judgment stays true, while a cached disposition goes wrong the
//! moment upstream moves.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::hash::{BuildHasher, Hash, Hasher};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::config::default_config_path;
use crate::ids::{BookmarkRef, CommitId, UpstreamName};
use crate::statement::Statement;

mod checkpoint;
pub mod transitions;

use checkpoint::Checkpoint;
pub use checkpoint::beside as checkpoint_beside;

/// The directory holding every repository's ledger, beside `state.json`.
pub fn default_ledger_root() -> PathBuf {
    default_config_path().with_file_name("ledger")
}

/// Where a fork's ledger lives: `<owner>/<name>/` of the repository it is a
/// fork of ([`crate::config::RepoEntry::upstream_name`]), a directory of entry
/// files beside `state.json`.
///
/// The name is lowercase, owner and repository both, and must stay so. GitHub
/// treats an owner and a repository name case-insensitively, and so does
/// knives everywhere it compares remotes ([`crate::remote_url::same_remote`]
/// uses `eq_ignore_ascii_case`): two machines whose `repos.toml` spells
/// `acme/tool` and `Acme/Tool` check out one repository. Spelled as written,
/// they would file that repository's entries in two directories on a
/// case-sensitive filesystem, each machine reading only its own half, and the
/// ledger would diverge without a word. That divergence is what naming a
/// ledger after its upstream repository exists to end; the capitals are not
/// to come back for tidiness.
///
/// Each entry is immutable, so concurrent writers never share a file and a git
/// history over the directory is pure additions.
pub fn default_ledger_path(repo: &UpstreamName) -> PathBuf {
    default_ledger_root().join(repo.as_str())
}

/// Whether `part` can be one directory name on the way to a fork's ledger.
///
/// Not empty, `.` or `..`, holding no `/` or `\` and no control character,
/// and not a `.git` in any letter case, which is where the git directory
/// over the root lives. No forge names a repository or an owner with a
/// control character; a name holding one comes only from a hand-built peer
/// tree, and printed it would run in a reader's terminal.
pub fn is_ledger_component(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && !part.contains(['/', '\\'])
        && !part.chars().any(char::is_control)
        && !part.eq_ignore_ascii_case(".git")
}

/// Whether `name` is `<owner>/<name>`, each an [`is_ledger_component`].
///
/// That is the directory a fork whose upstream is a forge repository is
/// kept under, and the one shape a ledger repository carries. The registry
/// refuses an upstream whose name is not one, and so does
/// [`crate::ledger_git::Repository::new`].
pub fn is_fork_directory(name: &str) -> bool {
    name.split_once('/').is_some_and(|(owner, repository)| {
        is_ledger_component(owner) && is_ledger_component(repository)
    })
}

/// One entry this process appended: the fork it is about, and its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appended {
    pub fork: UpstreamName,
    pub path: PathBuf,
}

/// Every entry this process has appended through a [`Scribe`], in order;
/// see [`appended`].
static APPENDED: Mutex<Vec<Appended>> = Mutex::new(Vec::new());

/// [`APPENDED`], held. A writer that panicked holding it left a whole list
/// behind, since each change is one push or one removal, so a poisoned lock
/// is taken as it is.
fn appended_list() -> MutexGuard<'static, Vec<Appended>> {
    APPENDED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Every entry this process has appended, in the order it appended them:
/// what the process sends before it exits
/// ([`crate::ledger_sweep::send_now`]). A copy, so the list goes on growing
/// behind it.
pub fn appended() -> Vec<Appended> {
    appended_list().clone()
}

/// Take the entry at `path` out of [`appended`], once; whether it was there.
///
/// For an entry no send is to report or carry: the one a claim's change
/// wrote before a push that applied nothing, which its writer removed
/// again, and the one a claim's push already put on the ledger's remote,
/// which no send has to look for there.
pub fn forget_appended(path: &Path) -> bool {
    let mut list = appended_list();
    list.iter()
        .position(|appended| appended.path == path)
        .map(|index| list.remove(index))
        .is_some()
}

/// What an entry records.
///
/// Events record observations, notes record assertions, and historical records
/// carry checked composition evidence that older clients must not ignore.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Event,
    /// A checked historical composition with a distinct inherited predecessor.
    /// Older clients refuse release recording when this kind is in the ledger.
    Historical,
    Note,
    /// A kind a newer knives writes and this one does not know. Ledgers are
    /// shared between machines that upgrade at different times, so a file
    /// of one parses, and [`Ledger::read`] leaves it out and names it as a
    /// problem, rather than every read of its fork failing. Never written
    /// ([`Ledger::append`] refuses it).
    #[serde(other)]
    Unknown,
}

impl Kind {
    /// Machine-recorded events, including checked historical compositions.
    pub const fn is_event(self) -> bool {
        matches!(self, Self::Event | Self::Historical)
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Event => "event",
            Self::Historical => "historical",
            Self::Note => "note",
            Self::Unknown => "unknown",
        })
    }
}

/// Which entry class a read wants; a disposition remains a note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryClass {
    Note,
    Event,
    Disposition,
}

/// What a `start` or a `finish` did to the claim on an entry's subject.
///
/// Four words, named here once: every writer spells them from this enum and
/// every reader reads them through [`ClaimChange::read`], so a reader asking
/// who holds a branch never parses an entry's prose, which is written for a
/// person and free to be reworded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimChange {
    /// A claim written for the caller where no other owner name held one: a
    /// first claim, an adopted workspace, and a forced start over the
    /// caller's own claim alike.
    Claimed,
    /// A claim written for the caller over a claim another owner name held.
    Taken,
    /// A claim released, by its own owner or by a forced finish.
    Released,
    /// A claim resumed, by its own owner name or by possession of its
    /// workspace.
    Resumed,
}

impl ClaimChange {
    /// The word an entry carries for this change.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claimed => "claimed",
            Self::Taken => "taken",
            Self::Released => "released",
            Self::Resumed => "resumed",
        }
    }

    /// The change `word` names, or `None` for any other string.
    ///
    /// Entries are never rewritten, so a later knives may record a change
    /// this one has no word for. Such an entry reads as changing no claim
    /// rather than as an error, exactly as an unknown frontmatter key does.
    pub fn read(word: &str) -> Option<Self> {
        match word {
            "claimed" => Some(Self::Claimed),
            "taken" => Some(Self::Taken),
            "released" => Some(Self::Released),
            "resumed" => Some(Self::Resumed),
            _ => None,
        }
    }
}

/// The claim a write displaced, in the tokens an entry records it with.
///
/// Built once from the claim and its last sighting because `start --force`
/// and `finish --force` record the same five values about the same event,
/// and decide from the same sixth ([`Displaced::over`]) whether there was a
/// displacement at all: two hand-written mappings of a claim onto those
/// fields would drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Displaced {
    pub owner: String,
    /// How that owner's name was resolved
    /// ([`crate::commands::claim::owner_kind_label`]).
    pub kind: String,
    pub started: String,
    /// The last sighting of its work
    /// ([`crate::commands::claim::last_seen_provenance`]); `None` where its
    /// activity cannot be read here, so this machine has no sighting of it.
    pub last_seen: Option<String>,
    /// The displaced owner's own reason for the claim.
    pub why: String,
}

impl Displaced {
    pub fn of(claim: &crate::store::Claim, last_seen: Option<crate::seen::LastSeen>) -> Self {
        Self {
            owner: claim.owner.clone(),
            kind: crate::commands::claim::owner_kind_label(claim.kind).to_owned(),
            started: claim.started.clone(),
            last_seen: last_seen.map(crate::commands::claim::last_seen_provenance),
            why: claim.why.clone(),
        }
    }

    /// The same, where `identity` is taking the claim from another owner
    /// name, and nothing where the claim is its own.
    pub fn over(
        claim: &crate::store::Claim,
        identity: &crate::commands::claim::Identity,
        last_seen: Option<crate::seen::LastSeen>,
    ) -> Option<Self> {
        (claim.owner != identity.owner).then(|| Self::of(claim, last_seen))
    }
}

/// One entry of the ledger.
///
/// Unknown frontmatter keys are compatible extensions: entries are never
/// rewritten. A semantically new kind can instead require an upgraded reader,
/// as Historical does, so an older release writer refuses rather than ignoring
/// obligations it cannot interpret. No schema version is needed.
///
/// The serde derives here are the `--json` report surface — their
/// skip-if-absent attributes are why an absent anchor is absent in JSON too.
/// The file surface is `Frontmatter`, which is this struct minus `text`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// When it was written, RFC 3339 UTC.
    pub ts: String,
    /// Resolved exactly as a claim's owner is.
    pub owner: String,
    /// The writer's `git config user.email` where it wrote, so a reader can
    /// tell whose machine an `owner` was: absent when none was configured,
    /// and on every entry written before knives recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The ref this is about — a branch or a release name. Absent for an entry
    /// about the repository itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub kind: Kind,
    /// Checked provenance of a Historical composition. Its parents remain the
    /// real Git parents, never this distinct inherited predecessor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub historical: Option<Historical>,
    /// A later ordinary record keeps the Historical predecessor without
    /// pretending it is a Git parent or a newly published Historical cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_predecessor: Option<String>,
    /// A terminal ruling about the subject — `merged-elsewhere`, `withdrawn`,
    /// `ruled-out` — with provenance in [`Entry::evidence`]. It stays a note:
    /// unknown frontmatter keys are the ledger's compatible extension point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<String>,
    /// A statement about the subject that knives cannot infer — its pull
    /// request, that it has none upstream, what superseded it, what it needs
    /// first. Only this field states anything: an event's prose never does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement: Option<Statement>,
    pub text: String,
    /// Free strings backing the entry: commit ids, `file:line`, `<repo>#<number>`,
    /// URLs, and they may name other repositories. Every audit claim that
    /// survived red-teaming cited one; every false finding lacked one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// The subject's tip when this was written, absent when it did not resolve:
    /// of its tips here, local and on each remote, the one the entry's evidence
    /// names, else what the subject resolves to here ([`Scribe`]).
    ///
    /// Never caller-supplied: evidence chooses among the subject's own tips and
    /// names no other commit. A branch deleted since leaves the entry valid with
    /// no anchor; a tip that has moved tells the reader to re-verify.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    /// The ref [`Entry::anchor`] was read from, where the entry's evidence chose
    /// it: `<subject>` for the local bookmark, `<subject>@<remote>` for a
    /// remote's, the local one first where several hold the commit. Absent
    /// where the anchor is what the subject resolves to here, its local
    /// bookmark, and on every entry an older knives wrote. `--verify` reads
    /// this ref, not whichever ref holds the commit now ([`verify_entries`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_ref: Option<String>,
    /// The pull request stated for the subject, from its live `pull` statement
    /// only. Never a forge call: this is a write path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    /// The parent set a release cut, edit or adopt recorded, one item per
    /// parent with every local bookmark holding it at the time. Written by
    /// `cut`, `include`, `drop`, `advance` and `rebase`, and by `adopt`, which
    /// copies the replaced write's list and adds each fast-forward carrier
    /// under the label `<release> earlier write (carrier, not a member)`; the
    /// record a later edit uses to tell which parent is which branch once a
    /// rebase done outside jj has left no ancestry or change id to say so.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parents: Vec<RecordedParent>,
    /// The files of an `adopt`'s fix by hand, each path whole, in the order
    /// its text names them: those it resolved by hand, then those it changed
    /// beyond its baseline's conflicts. `adopt` writes the list beside its
    /// text, which names the same files joined by `, ` and so gives back a
    /// path that holds a separator in pieces
    /// ([`crate::release_model::adopted_fix_text`]). Empty on every other
    /// entry, on an adopt that changed no file, and on every adopt an older
    /// knives wrote: a reader then reads the files from the text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fix_files: Vec<FixFile>,
    /// The files a release-claim holder decided at one cut commit each, each
    /// path whole, with the SHA-256 of its exact bytes there and the cut's full
    /// commit id: written by `knives release decide`, one file per event,
    /// whose subject is the release. A cut of that release at that commit
    /// reads a file of a fix by hand that it leaves undecided as carried
    /// only where such a record names that commit and that path and the
    /// file's bytes there have that SHA-256
    /// ([`crate::commands::release::apply_decision_records`]). Empty on every
    /// other entry. An older knives ignores the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decided_files: Vec<DecidedFile>,
    /// New files a `knives release decide --resolution-only` reviewed: a
    /// file created only by one cut's merge resolution, with the SHA-256 of
    /// its exact bytes there and the cut's full commit id. A cut of that
    /// release at that commit reads such a file, which no member or trunk
    /// explains, as reviewed rather than unexplained drift, only where a
    /// record names that commit and that path and the file's bytes there
    /// have that SHA-256. Empty on every other entry. An older knives
    /// ignores the field, so it never settles a fix by hand.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolution_files: Vec<DecidedFile>,
    /// The superseded tips and accepted lost members a release write keeps
    /// as loss references. A dated or series cut keeps each member whose
    /// lines it records as lost (`; lost: …` in its text) that is no member
    /// parent of the cut but that a member parent holds in its history.
    /// An `advance` keeps each old tip its pass reads because the new tip
    /// holds it, whether or not it records a lost line. An `adopt` reads
    /// each loss reference of the write it replaces exactly once: a member
    /// parent of the adopted commit by its measure, a member kept through an
    /// inherited predecessor against its listing reference, and every other
    /// one, one with no base included, as a tip against the adopted tree. It
    /// keeps each loss reference here too.
    ///
    /// Every affected writer also appends each accepted lost member whose
    /// line comparison used qualified same-name published supersession.
    /// This includes fixed cuts and preserves each writer's computed
    /// references, with each identity recorded once. Carried-forward losses
    /// and drops add none through this rule.
    ///
    /// Each is a full commit id. Adding a loss reference changes no member,
    /// evidence or parent role. An existing role may independently name the
    /// same commit. The listing-write rule takes this write as one that
    /// lists the commit ([`crate::release_model::CompositionBaseline::listing_write`]),
    /// so a later write is not charged again for lines this write already
    /// lacked. Empty on every other entry and on every entry an older
    /// knives wrote. An older knives ignores the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loss_references: Vec<String>,
    /// What happened to the claim on the subject, as [`ClaimChange`] words it;
    /// absent on an entry that changed no claim.
    ///
    /// A string on both surfaces on purpose: a typed field would make an
    /// entry a later knives wrote, recording a change this one has no word
    /// for, unreadable here. [`Entry::claim_change`] reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_change: Option<String>,
    /// The reason the claim carries after this entry — the caller's `--why` —
    /// so a reader learns why a branch changed hands without the prose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_change_why: Option<String>,
    /// The owner whose claim this entry took or released. Absent where the
    /// write displaced nobody: its own owner's claim, or no claim at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_owner: Option<String>,
    /// How [`Entry::previous_owner`]'s name was resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_kind: Option<String>,
    /// When [`Entry::previous_owner`]'s claim was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_started: Option<String>,
    /// The last sighting of [`Entry::previous_owner`]'s work: the durable
    /// token, never the "3h ago" a refusal shows, which rots on the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_last_seen: Option<String>,
    /// [`Entry::previous_owner`]'s own reason, which this write ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_why: Option<String>,
}

impl Entry {
    /// The claim change this entry records, read through [`ClaimChange`]: a
    /// word this knives does not know reads as no change, so a search over
    /// the ledger skips it rather than failing on it.
    pub fn claim_change(&self) -> Option<ClaimChange> {
        self.claim_change.as_deref().and_then(ClaimChange::read)
    }
}

/// Explicit evidence for a published historical composition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Historical {
    pub predecessor: String,
    pub tree: String,
}

impl Historical {
    /// Historical provenance uses full Git object identities, not revsets.
    fn check(&self) -> bool {
        [&self.predecessor, &self.tree]
            .into_iter()
            .all(|id| full_git_id(id))
    }
}

fn full_git_id(id: &str) -> bool {
    id.len() == 40 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn provenance_problem(
    kind: Kind,
    historical: Option<&Historical>,
    inherited: Option<&str>,
) -> Option<&'static str> {
    if kind == Kind::Historical {
        let Some(historical) = historical.filter(|evidence| evidence.check()) else {
            return Some("a historical record requires its full predecessor and Git tree ids");
        };
        if inherited.is_some_and(|inherited| inherited != historical.predecessor) {
            return Some("the historical and inherited predecessors contradict each other");
        }
    }
    if kind.is_event() && !inherited.is_none_or(full_git_id) {
        return Some("an inherited predecessor requires a full Git commit id");
    }
    None
}

/// One release parent as an event recorded it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedParent {
    pub commit: String,
    /// Every local bookmark at the commit when the event was written; empty for
    /// a parent nothing named.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<String>,
}

/// One file of an `adopt`'s fix by hand, as the adopt recorded it
/// ([`Entry::fix_files`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixFile {
    /// The repository-internal path, `/`-separated, whole.
    pub path: String,
    /// How the adopt changed the file.
    pub change: FixChange,
}

/// How an `adopt` changed one file of its fix by hand ([`FixFile`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FixChange {
    /// Resolved by hand: the adopt's baseline left the file conflicted.
    Resolved,
    /// Changed beyond the baseline's conflicts: the baseline held the file
    /// without a conflict.
    Beyond,
    /// A word a newer knives writes and this one does not know, so that
    /// entry still reads here. Its path is a file of the fix all the same.
    /// Never written.
    #[serde(other)]
    Unknown,
}

/// One file of one cut commit of a release, decided by its owner
/// ([`Entry::decided_files`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecidedFile {
    /// The repository-internal path, `/`-separated, whole.
    pub path: String,
    /// The SHA-256 of the file's exact bytes at [`Self::cut`], in lowercase
    /// hex, which `knives release decide` reads from the commit itself.
    pub sha256: String,
    /// The cut's full commit id.
    pub cut: String,
}

/// The machine surface of an entry file: every 1.1 field except the text,
/// which is the markdown body rather than a TOML value, so prose reads and
/// writes as prose.
///
/// Kept separate from [`Entry`] deliberately: `Entry`'s serde is the `--json`
/// report surface and must keep `text`; this is the file surface and must not.
///
/// The statement is read as any TOML value and checked on its own
/// ([`read_statement`]), so one this knives cannot read costs that entry its
/// statement rather than the whole file; it is written by
/// [`Frontmatter::into_toml`] from the entry's own.
#[derive(Debug, Serialize, Deserialize)]
struct Frontmatter {
    ts: String,
    owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
    kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    historical: Option<Historical>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inherited_predecessor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disposition: Option<String>,
    #[serde(default, skip_serializing)]
    statement: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchor_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pr: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    parents: Vec<RecordedParent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fix_files: Vec<FixFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    decided_files: Vec<DecidedFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    resolution_files: Vec<DecidedFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    loss_references: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim_change: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim_change_why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_started: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_last_seen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_why: Option<String>,
}

impl Frontmatter {
    fn of(entry: &Entry) -> Self {
        Self {
            ts: entry.ts.clone(),
            owner: entry.owner.clone(),
            email: entry.email.clone(),
            subject: entry.subject.clone(),
            kind: entry.kind,
            historical: entry.historical.clone(),
            inherited_predecessor: entry.inherited_predecessor.clone(),
            disposition: entry.disposition.clone(),
            statement: None,
            evidence: entry.evidence.clone(),
            anchor: entry.anchor.clone(),
            anchor_ref: entry.anchor_ref.clone(),
            pr: entry.pr,
            parents: entry.parents.clone(),
            fix_files: entry.fix_files.clone(),
            decided_files: entry.decided_files.clone(),
            resolution_files: entry.resolution_files.clone(),
            loss_references: entry.loss_references.clone(),
            claim_change: entry.claim_change.clone(),
            claim_change_why: entry.claim_change_why.clone(),
            previous_owner: entry.previous_owner.clone(),
            previous_kind: entry.previous_kind.clone(),
            previous_started: entry.previous_started.clone(),
            previous_last_seen: entry.previous_last_seen.clone(),
            previous_why: entry.previous_why.clone(),
        }
    }

    /// The frontmatter as TOML, with `statement` as one inline table.
    ///
    /// toml writes every nested struct as a `[section]`, never inline, so the
    /// statement is rendered on its own and put first: the first line of a
    /// document always belongs to its root table, whatever sections follow.
    fn into_toml(self, statement: Option<&Statement>) -> Result<String, toml::ser::Error> {
        let mut text = String::new();
        if let Some(statement) = statement {
            text.push_str("statement = ");
            statement.serialize(toml::ser::ValueSerializer::new(&mut text))?;
            text.push('\n');
        }
        text.push_str(&toml::to_string(&self)?);
        Ok(text)
    }

    fn into_entry(self, statement: Option<Statement>, text: String) -> Entry {
        Entry {
            ts: self.ts,
            owner: self.owner,
            email: self.email,
            subject: self.subject,
            kind: self.kind,
            historical: self.historical,
            inherited_predecessor: self.inherited_predecessor,
            disposition: self.disposition,
            statement,
            text,
            evidence: self.evidence,
            anchor: self.anchor,
            anchor_ref: self.anchor_ref,
            pr: self.pr,
            parents: self.parents,
            fix_files: self.fix_files,
            decided_files: self.decided_files,
            resolution_files: self.resolution_files,
            loss_references: self.loss_references,
            claim_change: self.claim_change,
            claim_change_why: self.claim_change_why,
            previous_owner: self.previous_owner,
            previous_kind: self.previous_kind,
            previous_started: self.previous_started,
            previous_last_seen: self.previous_last_seen,
            previous_why: self.previous_why,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LedgerError {
    /// The reason rides in the message rather than in the error chain. `main`
    /// prints an error with its chain (`{error:#}`) and a status row prints
    /// an unreadable ledger's text alone, so a `source` field would read
    /// twice in the one and be missing from the other.
    #[error("reading the fork's ledger at {path}: {reason}")]
    Read {
        path: PathBuf,
        reason: std::io::Error,
    },
    /// The reason rides in the message, as [`LedgerError::Read`]'s does and
    /// for the same reason.
    #[error("writing {path}: {reason}")]
    Write {
        path: PathBuf,
        reason: std::io::Error,
    },
    #[error("{path} is not a ledger entry: {detail}")]
    Parse { path: PathBuf, detail: String },
    #[error("{path} has an unreadable timestamp `{ts}`")]
    Timestamp { path: PathBuf, ts: String },
    #[error(
        "{} is an entry of a kind this knives does not know, as a newer knives writes; every \
         read here leaves it out until this machine's knives is upgraded",
        path.display()
    )]
    UnknownKind { path: PathBuf },
    #[error(
        "{} makes a statement this knives cannot read ({detail}), so here it states nothing; \
         a newer knives may have written it, or a hand may have written it wrong",
        path.display()
    )]
    Statement { path: PathBuf, detail: String },
    #[error(
        "{} is not named as knives names a ledger entry \
         (YYYYMMDDTHHMMSS.nnnnnnnnnZ-xxxx.md), so no knives reads it or sends it to another \
         machine; rename or remove it",
        inline_human_text(&path.display().to_string())
    )]
    Misnamed { path: PathBuf },
    #[error("{0}")]
    Retain(String),
    #[error("{path} already exists: two writers drew the same nanosecond and suffix")]
    Collision { path: PathBuf },
    #[error(
        "{} still holds the entries an older knives filed under the fork's registry key; this \
         knives reads the fork's ledger at {}, so it would read it as holding none of them. \
         Run `knives ledger migrate` once to move them",
        former.display(),
        path.display()
    )]
    FormerName { path: PathBuf, former: PathBuf },
    #[error("serialising a ledger entry: {source}")]
    Serialise {
        #[from]
        source: toml::ser::Error,
    },
}

/// Whether `directory` holds a ledger entry file of its own.
///
/// That is a `*.md` regular file directly inside it, not inside a directory
/// below it: a registry key can be the owner directory of other forks'
/// upstream names (`acme` beside `acme/demo`). Unreadable is taken as
/// holding one, so a directory nobody could read is refused rather than
/// passed as migrated.
pub fn holds_entries(directory: &Path) -> bool {
    let Ok(listing) = std::fs::read_dir(directory) else {
        return directory.exists();
    };
    listing.into_iter().any(|dirent| {
        dirent.is_err()
            || dirent.is_ok_and(|dirent| {
                dirent.file_type().is_ok_and(|kind| kind.is_file())
                    && Path::new(&dirent.file_name()).extension() == Some(OsStr::new("md"))
            })
    })
}

/// Each `former` name whose directory under `root` still holds entries.
///
/// With the name its fork is kept under now, in name order ([`holds_entries`]
/// decides what holds entries): an older knives' ledger directory that
/// `knives ledger migrate` has not moved yet, and that every reader refuses
/// on until it does.
pub fn unmigrated<'a>(
    root: &'a Path,
    former: &'a crate::config::FormerNames,
) -> impl Iterator<Item = (&'a String, &'a UpstreamName)> + 'a {
    former
        .iter()
        .filter(move |(name, _)| holds_entries(&root.join(name)))
}

/// A problem line for each directory under `root` holding entries that no
/// fork in `registry` is kept under.
///
/// A fork is kept under `<owner>/<name>` of its upstream, and under its
/// registry key where an older knives kept it and a filesystem upstream
/// keeps it still; [`holds_entries`] decides what holds entries.
///
/// Nothing reads such a directory. It is what a fork leaves behind when its
/// `upstream` changes, or when two machines' registries spell one upstream
/// as two repositories: the fork then reads its ledger, under the new name,
/// as empty, and only this says where its entries went. A directory that
/// cannot be listed is a problem too, rather than a ledger with none.
pub fn unclaimed_problems(root: &Path, registry: &crate::config::Registry) -> Vec<String> {
    let claimed: BTreeSet<String> = registry
        .repos
        .iter()
        .flat_map(|(key, entry)| [key.clone(), entry.upstream_name(key).to_string()])
        .collect();
    let subdirectories = |directory: &Path| match std::fs::read_dir(directory) {
        Ok(listing) => Ok(listing
            .filter_map(|dirent| {
                let dirent = dirent.ok()?;
                let name = dirent.file_name().to_string_lossy().into_owned();
                (dirent.file_type().is_ok_and(|kind| kind.is_dir())
                    && !name.eq_ignore_ascii_case(".git"))
                .then_some(name)
            })
            .collect::<Vec<_>>()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(format!(
            "could not list {} for ledger entries no fork is kept under: {source}",
            directory.display()
        )),
    };
    let unclaimed = |name: String| {
        let directory = root.join(&name);
        (!claimed.contains(&name) && holds_entries(&directory)).then(|| {
            format!(
                "{} holds ledger entries that no fork in repos.toml is kept under, so nothing \
                 reads them, and the fork they belong to reads its ledger without them. Either \
                 correct that fork's `upstream` in repos.toml to the repository they were filed \
                 under, or move them into the directory of the fork they belong to, \
                 {}/<owner>/<name>",
                directory.display(),
                root.display()
            )
        })
    };
    let owners = match subdirectories(root) {
        Ok(owners) => owners,
        Err(problem) => return vec![problem],
    };
    let mut problems = Vec::new();
    for owner in owners {
        match subdirectories(&root.join(&owner)) {
            Ok(names) => problems.extend(
                names
                    .into_iter()
                    .filter_map(|name| unclaimed(format!("{owner}/{name}"))),
            ),
            Err(problem) => problems.push(problem),
        }
        problems.extend(unclaimed(owner));
    }
    problems
}

/// One repository's ledger directory.
#[derive(Debug, Clone)]
pub struct Ledger {
    path: PathBuf,
    /// Where an older knives filed this fork's entries, under its registry
    /// key, when that is not where they are now.
    former: Option<PathBuf>,
    /// Where a read keeps what it parsed for the next read, which then
    /// parses only the entry files that are new or changed since
    /// ([`checkpoint`]); none for a read that parses every file.
    checkpoint: Option<PathBuf>,
}

impl Ledger {
    /// A fork's ledger at the default location: the one place a command
    /// acting on a fork resolves it.
    ///
    /// An older knives filed a fork's entries under its registry key, and
    /// this one reads them under the fork's upstream name. Every read of a
    /// ledger resolved here refuses while the registry key's directory still
    /// holds entries ([`LedgerError::FormerName`]): read from the new
    /// directory alone, it would answer "no notches yet", or find no
    /// recorded cut for a release's drop guard to check against.
    pub fn for_fork(fork: &crate::bind::Fork<'_>) -> Self {
        let former = (fork.name.as_str() != fork.upstream.as_str())
            .then(|| default_ledger_root().join(fork.name.as_str()));
        Self {
            path: default_ledger_path(&fork.upstream),
            former,
            checkpoint: Some(checkpoint_beside(&default_ledger_root(), &fork.upstream)),
        }
    }

    /// At an exact path, for a test or for a caller with its own config home.
    /// Every read parses every entry file, until [`Ledger::checkpointed`].
    pub const fn at(path: PathBuf) -> Self {
        Self {
            path,
            former: None,
            checkpoint: None,
        }
    }

    /// This ledger, its reads keeping what they parse in a checkpoint at
    /// `checkpoint` for the next read ([`checkpoint_beside`]).
    #[must_use]
    pub fn checkpointed(self, checkpoint: PathBuf) -> Self {
        Self {
            checkpoint: Some(checkpoint),
            ..self
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Refuse while the fork's registry-key directory still holds entries;
    /// see [`Ledger::for_fork`].
    fn migrated(&self) -> Result<(), LedgerError> {
        match &self.former {
            Some(former) if holds_entries(former) => Err(LedgerError::FormerName {
                path: self.path.clone(),
                former: former.clone(),
            }),
            _ => Ok(()),
        }
    }

    /// Write one entry as one new immutable file, returning its path.
    ///
    /// The entry is written to a temporary file before `persist_noclobber`
    /// atomically makes its final name visible. Two agents appending at the
    /// same moment write two different files, so there is nothing to interleave
    /// and no lock to hold. A filename collision — same nanosecond, same random
    /// suffix — errors loudly instead of retrying, because at that resolution a
    /// retry would paper over a broken clock or random source.
    pub fn append(&self, entry: &Entry) -> Result<PathBuf, LedgerError> {
        self.migrated()?;
        let ts: jiff::Timestamp = entry.ts.parse().map_err(|_| LedgerError::Timestamp {
            path: self.path.clone(),
            ts: entry.ts.clone(),
        })?;
        // What every read would leave out or refuse is refused before it is
        // written: an entry or a statement of a kind only a reader has would
        // state nothing, and a value its kind cannot hold would state nothing
        // on every machine.
        let refused = if entry.kind == Kind::Unknown {
            Some("an entry of a kind this knives does not know is read by no one".to_owned())
        } else {
            entry.statement.as_ref().and_then(|statement| {
                if statement.kind == crate::statement::StatementKind::Unknown {
                    Some(
                        "a statement of a kind this knives does not know states nothing".to_owned(),
                    )
                } else {
                    statement.check().err()
                }
            })
        };
        if let Some(detail) = refused {
            return Err(LedgerError::Parse {
                path: self.path.clone(),
                detail,
            });
        }
        if let Some(detail) = provenance_problem(
            entry.kind,
            entry.historical.as_ref(),
            entry.inherited_predecessor.as_deref(),
        ) {
            return Err(LedgerError::Parse {
                path: self.path.clone(),
                detail: detail.to_owned(),
            });
        }
        let contents = format!(
            "+++\n{}+++\n{}\n",
            Frontmatter::of(entry).into_toml(entry.statement.as_ref())?,
            entry.text
        );
        std::fs::create_dir_all(&self.path).map_err(|reason| LedgerError::Write {
            path: self.path.clone(),
            reason,
        })?;
        let path = self.path.join(entry_file_name(ts));
        let mut temporary =
            tempfile::NamedTempFile::new_in(&self.path).map_err(|reason| LedgerError::Write {
                path: self.path.clone(),
                reason,
            })?;
        temporary
            .write_all(contents.as_bytes())
            .map_err(|reason| LedgerError::Write {
                path: path.clone(),
                reason,
            })?;
        persist_entry(temporary, path.clone())?;
        Ok(path)
    }

    /// Every entry this knives can read, oldest first (lexicographic filename
    /// order, which the fixed-width stamp makes chronological), and a
    /// problem for each it reads only in part.
    ///
    /// A ledger directory that does not exist yet is empty rather than an
    /// error: a repository nobody has notched is the normal case. An entry
    /// file that does not parse IS an error ([`parse_bytes`]), because a
    /// ledger the tool cannot read must not read as a ledger with nothing in
    /// it. What a newer knives may write is not: an entry of a kind this one
    /// does not know ([`Kind::Unknown`]) is left out, and a statement it
    /// cannot read states nothing, each a problem naming the file, so a
    /// machine running an older knives still reads every other entry. Only
    /// regular files named as [`is_entry_file_name`] says are entries. Any
    /// other `*.md` file is a problem naming it, never read: no knives wrote
    /// it, and no sweep sends it, so no other machine would read it either.
    /// Anything else (an editor's or a sync tool's droppings, a symlink,
    /// which a sweep never commits) is passed over. Each entry file is opened
    /// by name in the directory the read listed ([`open_in`]), never by its
    /// path, so the read walks the directory's path once.
    ///
    /// A ledger with a checkpoint ([`Ledger::checkpointed`]) opens each entry
    /// file it lists, takes from the checkpoint each that is still the file
    /// an earlier read parsed, unchanged, and reads and parses the others: an
    /// entry file is never rewritten, so what an earlier read parsed from one
    /// is what this read would parse. The one exception is a kept file that
    /// opens but whose bytes can no longer be read (a disk's `EIO`): a read
    /// without a checkpoint fails there, and one with it, which does not read
    /// those bytes, takes what the earlier read parsed. The read then keeps
    /// what it parsed for the next read. A ledger without one parses every
    /// entry file, O(all history).
    pub fn read(&self) -> Result<Entries, LedgerError> {
        let mut listed = self.listed()?;
        #[cfg(test)]
        watch::seen(&watch::Seen::Listed);
        let mut read = Entries {
            problems: std::mem::take(&mut listed.misnamed)
                .into_iter()
                .map(|path| LedgerError::Misnamed { path }.to_string())
                .collect(),
            ..Entries::default()
        };
        let mut checkpoint = self
            .checkpoint
            .as_deref()
            .and_then(|checkpoint| Checkpoint::load(checkpoint, &self.path));
        for (directory, file) in listed.entry_files() {
            let (entry, problem) = match checkpoint.as_mut() {
                Some(checkpoint) => checkpoint.parsed(directory, &file.name, &file.path)?,
                None => parse_entry(directory, file)?,
            };
            if entry.kind == Kind::Unknown {
                read.problems.push(
                    LedgerError::UnknownKind {
                        path: file.path.clone(),
                    }
                    .to_string(),
                );
                continue;
            }
            read.problems
                .extend(problem.map(|problem| problem.to_string()));
            read.entries.push(entry);
        }
        if let (Some(path), Some(checkpoint)) = (&self.checkpoint, checkpoint) {
            let names: HashSet<&str> = listed
                .entries
                .iter()
                .map(|file| file.name.as_str())
                .collect();
            checkpoint.save(path, &names);
        }
        Ok(read)
    }

    /// Each entry file in name order, beside what reading it gave: for a
    /// caller that has a use for the entries that do parse when one does
    /// not. Only listing the directory fails the call, or, for a ledger
    /// resolved with [`Ledger::for_fork`], entries still under the fork's
    /// former name ([`LedgerError::FormerName`]). An entry of a kind this
    /// knives does not know is returned as one, and a statement it cannot
    /// read as none; [`Ledger::read`] says so. A `*.md` file not named as an
    /// entry is not one, and is not returned.
    pub fn entry_reads(&self) -> Result<Vec<EntryRead>, LedgerError> {
        let listed = self.listed()?;
        #[cfg(test)]
        watch::seen(&watch::Seen::Listed);
        Ok(listed
            .entry_files()
            .map(|(directory, file)| {
                let read = parse_entry(directory, file).map(|(entry, _)| entry);
                (file.path.clone(), read)
            })
            .collect())
    }

    /// The regular `*.md` files directly in this ledger's directory, split
    /// into those named as entries and the rest, each in name order.
    fn listed(&self) -> Result<Listed, LedgerError> {
        self.migrated()?;
        let mut listed = Listed::default();
        let unlisted = |reason: std::io::Error| match reason.kind() {
            std::io::ErrorKind::NotFound => Ok(Listed::default()),
            _ => Err(LedgerError::Read {
                path: self.path.clone(),
                reason,
            }),
        };
        // Opened before it is listed, so each entry the listing names is
        // opened in the directory listed, or in none.
        let directory = match std::fs::File::open(&self.path) {
            Ok(directory) => directory,
            Err(reason) => return unlisted(reason),
        };
        let listing = match std::fs::read_dir(&self.path) {
            Ok(listing) => listing,
            Err(reason) => return unlisted(reason),
        };
        listed.directory = Some(directory);
        for dirent in listing {
            let unreadable = |reason| LedgerError::Read {
                path: self.path.clone(),
                reason,
            };
            let dirent = dirent.map_err(unreadable)?;
            let path = dirent.path();
            // `file_type` does not follow a symlink: one stays a symlink.
            if path.extension() != Some(OsStr::new("md"))
                || !dirent.file_type().map_err(unreadable)?.is_file()
            {
                continue;
            }
            match dirent.file_name().to_str() {
                Some(name) if is_entry_file_name(name) => listed.entries.push(EntryFile {
                    name: name.to_owned(),
                    path,
                }),
                _ => listed.misnamed.push(path),
            }
        }
        listed
            .entries
            .sort_by(|one, other| one.path.cmp(&other.path));
        listed.misnamed.sort();
        Ok(listed)
    }
}

/// What [`Ledger::listed`] found.
#[derive(Debug, Default)]
struct Listed {
    /// The directory listed, open; none where there is none.
    directory: Option<std::fs::File>,
    /// Each file named as [`is_entry_file_name`] says.
    entries: Vec<EntryFile>,
    /// Each other regular `*.md` file.
    misnamed: Vec<PathBuf>,
}

impl Listed {
    /// Each entry file listed, in name order, beside the directory listed.
    fn entry_files(&self) -> impl Iterator<Item = (&std::fs::File, &EntryFile)> {
        self.directory
            .iter()
            .flat_map(|directory| self.entries.iter().map(move |file| (directory, file)))
    }
}

/// One entry file a listing found.
#[derive(Debug)]
struct EntryFile {
    path: PathBuf,
    /// Its name, an entry's ([`is_entry_file_name`]).
    name: String,
}

/// The file `name` in `directory`, opened to read as [`std::fs::File::open`]
/// opens one: looked up by name in the directory, with no walk of the
/// directory's path. A walk for each entry file of a fork of twenty thousand
/// costs one path walk each, and where the path goes through a symlink on a
/// FUSE file system, as a config home linked to another disk in a container
/// does, each walk asks the FUSE server for the link: 0.8 ms each, 19 s for
/// the fork, where this took 0.2 s.
pub(crate) fn open_in(directory: &std::fs::File, name: &str) -> std::io::Result<std::fs::File> {
    rustix::fs::openat(
        directory,
        name,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map(std::fs::File::from)
    .map_err(std::io::Error::from)
}

/// What [`parse_bytes`] made of the entry file `file`, in `directory`.
fn parse_entry(directory: &std::fs::File, file: &EntryFile) -> Result<Parsed, LedgerError> {
    #[cfg(test)]
    watch::seen(&watch::Seen::Parsing(&file.path));
    let mut bytes = Vec::new();
    open_in(directory, &file.name)
        .and_then(|mut opened| std::io::Read::read_to_end(&mut opened, &mut bytes))
        .map_err(|reason| LedgerError::Read {
            path: file.path.clone(),
            reason,
        })?;
    parse_bytes(&file.path, &bytes)
}

/// What [`parse_bytes`] made of the file at `path`.
fn parse_file(path: &Path) -> Result<Parsed, LedgerError> {
    #[cfg(test)]
    watch::seen(&watch::Seen::Parsing(path));
    std::fs::read(path)
        .map_err(|reason| LedgerError::Read {
            path: path.to_owned(),
            reason,
        })
        .and_then(|bytes| parse_bytes(path, &bytes))
}

/// What a read of a ledger does, for a test to watch, and to act on between
/// its steps.
#[cfg(test)]
pub mod watch {
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    /// One step of a read.
    #[derive(Debug)]
    pub enum Seen<'a> {
        /// It listed the directory, and has read no entry file yet.
        Listed,
        /// It is about to read and parse the entry file at the path.
        Parsing(&'a Path),
    }

    type Watcher = Box<dyn FnMut(&Seen<'_>)>;

    thread_local! {
        static WATCHER: RefCell<Option<Watcher>> = const { RefCell::new(None) };
        static CLOCK: Cell<(Duration, Duration)> = const { Cell::new((Duration::ZERO, Duration::ZERO)) };
    }

    /// Until the guard it gives drops, `watcher` is called with each step
    /// of each read on this thread.
    pub fn watch(watcher: impl FnMut(&Seen<'_>) + 'static) -> Watching {
        WATCHER.with_borrow_mut(|slot| *slot = Some(Box::new(watcher)));
        Watching
    }

    /// Stops [`watch`]'s watcher when dropped.
    #[derive(Debug)]
    pub struct Watching;

    impl Drop for Watching {
        fn drop(&mut self) {
            WATCHER.with_borrow_mut(|slot| *slot = None);
        }
    }

    /// Tell this thread's watcher, if any, of `step`.
    pub(super) fn seen(step: &Seen<'_>) {
        WATCHER.with_borrow_mut(|slot| {
            if let Some(watcher) = slot {
                watcher(step);
            }
        });
    }

    /// Until the guard it gives drops, reads on this thread keep only files
    /// that last changed `settle` before the read began.
    ///
    /// They take the time as `ahead` of the clock, as if every file had been
    /// written that much earlier. Otherwise a read keeps any file that
    /// changed before it began: a test writes a file and reads it at once.
    pub fn settling(settle: Duration, ahead: Duration) -> Settling {
        CLOCK.set((settle, ahead));
        Settling
    }

    /// Ends [`settling`]'s rule when dropped.
    #[derive(Debug)]
    pub struct Settling;

    impl Drop for Settling {
        fn drop(&mut self) {
            CLOCK.set((Duration::ZERO, Duration::ZERO));
        }
    }

    /// When a read on this thread begins, and how long before that a file it
    /// keeps must have last changed ([`settling`]).
    pub fn clock() -> (SystemTime, Duration) {
        let (settle, ahead) = CLOCK.get();
        (SystemTime::now() + ahead, settle)
    }
}

/// Each of `files`, in order, beside what [`parse_bytes`] made of it.
fn parse_files(files: Vec<PathBuf>) -> impl Iterator<Item = ParsedFile> {
    files.into_iter().map(|path| {
        let parsed = parse_file(&path);
        (path, parsed)
    })
}

/// Each of `files`, in order, beside what reading it gave, as
/// [`Ledger::entry_reads`] gives each entry of a whole ledger: for a caller
/// that names the few entries it needs rather than reading every one.
pub fn entry_reads_of(files: Vec<PathBuf>) -> Vec<EntryRead> {
    parse_files(files)
        .map(|(path, parsed)| (path, parsed.map(|(entry, _)| entry)))
        .collect()
}

/// What [`Ledger::read`] found.
#[derive(Debug, Default)]
pub struct Entries {
    /// Every entry this knives can read, oldest first.
    pub entries: Vec<Entry>,
    /// One for each `*.md` file not named as an entry, each entry left out
    /// because its kind is one this knives does not know, and each statement
    /// that states nothing because this knives cannot read it, naming the
    /// file.
    pub problems: Vec<String>,
}

/// One entry file, beside what reading it gave ([`Ledger::entry_reads`]).
pub type EntryRead = (PathBuf, Result<Entry, LedgerError>);

/// Which entries a read wants.
#[derive(Debug, Default, Clone, Copy)]
pub struct Filter<'a> {
    /// Only entries about this ref.
    pub subject: Option<&'a str>,
    /// Only entries stamped with this pull request.
    pub pr: Option<u64>,
    /// Limit reads to one entry class. A disposition is also a note.
    pub only: Option<EntryClass>,
    /// Keep at most this many, the newest of them. `None` keeps everything.
    pub limit: Option<usize>,
}

/// Whether `entry` is under pull request `number`: stamped with it, or
/// written about it by subject, as `#14`.
///
/// One predicate, because a reader asking the same question two ways must
/// get the same answer. A commit read that tested only the stamp hid an
/// unstamped `#14` note that `notch --pr 14` showed.
pub fn names_pr(entry: &Entry, number: u64) -> bool {
    entry.pr == Some(number) || entry.subject.as_deref() == Some(&format!("#{number}"))
}

/// Entries matching `filter`, oldest first, and how many matched before the limit.
///
/// The count travels with the result so a truncated read can say so: a window
/// that silently drops the older half of a branch's history is how a reader
/// concludes the history is short.
pub fn select<'a>(entries: &'a [Entry], filter: &Filter<'_>) -> (Vec<&'a Entry>, usize) {
    let matched: Vec<&Entry> = entries
        .iter()
        .filter(|entry| {
            filter
                .subject
                .is_none_or(|wanted| entry.subject.as_deref() == Some(wanted))
        })
        .filter(|entry| filter.pr.is_none_or(|wanted| names_pr(entry, wanted)))
        .filter(|entry| {
            filter.only.is_none_or(|class| match class {
                EntryClass::Event => entry.kind.is_event(),
                EntryClass::Note => entry.kind == Kind::Note,
                EntryClass::Disposition => entry.disposition.is_some(),
            })
        })
        .collect();
    let matched_count = matched.len();
    let skipped = filter
        .limit
        .map_or(0, |limit| matched_count.saturating_sub(limit));
    (matched.into_iter().skip(skipped).collect(), matched_count)
}

/// The newest entry about `subject`: the last match in the order `entries`
/// returns, which is stamp order on disk.
///
/// The stamp is the authority now that every entry is its own file — there is
/// no shared file whose append order could disagree with it, and two writers
/// inside the same nanosecond have no meaningful "newer" to preserve.
pub fn newest_for<'a>(entries: &'a [Entry], subject: &str) -> Option<&'a Entry> {
    entries
        .iter()
        .rev()
        .find(|entry| entry.subject.as_deref() == Some(subject))
}

/// One re-verification failure: content the entry cites that the repository no
/// longer shows, or an anchor whose subject moved.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct VerifyFlag {
    pub ts: String,
    pub subject: Option<String>,
    pub what: String,
}

/// Re-check commit-shaped evidence and anchors against the repository.
///
/// Evidence against a visibility-scoped commit listing, where a short SHA
/// matches a visible full id by prefix; anchors against the tips of each
/// entry's subject here (`tips`: its local bookmark, then the same name on
/// each remote, [`crate::jj::Repo::tips_of`]).
///
/// An anchor has moved when the ref it was read from is at another commit now:
/// the ref its evidence chose ([`Entry::anchor_ref`]), else the subject's
/// local bookmark. A note its evidence anchored at a remote's tip holds while
/// that tip does, whatever the local bookmark holds; a note anchored at the
/// local bookmark, by its evidence or not, is flagged once that bookmark
/// moves, even while a remote still holds the old commit. A ref that is gone
/// here (a deleted branch) leaves the entry valid.
pub fn verify_entries<'t>(
    entries: &[Entry],
    visible: &BTreeSet<String>,
    tips: impl Fn(&str) -> &'t [(BookmarkRef, CommitId)],
) -> Vec<VerifyFlag> {
    let mut flags = Vec::new();
    for entry in entries {
        for evidence in &entry.evidence {
            if is_commit_token(evidence) && !visible_contains(visible, evidence) {
                flags.push(VerifyFlag {
                    ts: entry.ts.clone(),
                    subject: entry.subject.clone(),
                    what: format!("evidence {evidence} not found in this repository"),
                });
            }
        }
        let Some(anchor) = &entry.anchor else {
            continue;
        };
        let what = if visible_contains(visible, anchor) {
            entry
                .subject
                .as_deref()
                .and_then(|subject| moved(entry, anchor, tips(subject)))
        } else {
            Some(format!("anchor {anchor} vanished"))
        };
        if let Some(what) = what {
            flags.push(VerifyFlag {
                ts: entry.ts.clone(),
                subject: entry.subject.clone(),
                what,
            });
        }
    }
    flags
}

/// `anchor moved: <anchor> -> <tip> (<ref>)` when the ref `entry`'s anchor was
/// read from ([`verify_entries`]) is at another commit in `tips`; `None` while
/// it holds, and when that ref is not here.
fn moved(entry: &Entry, anchor: &str, tips: &[(BookmarkRef, CommitId)]) -> Option<String> {
    let read_from = |reference: &BookmarkRef| {
        entry
            .anchor_ref
            .as_deref()
            .map_or_else(|| reference.is_local(), |name| spells(reference, name))
    };
    let (reference, tip) = tips.iter().find(|(reference, _)| read_from(reference))?;
    let tip = tip.as_str();
    if tip.starts_with(anchor) {
        return None;
    }
    Some(format!("anchor moved: {anchor} -> {tip} ({reference})"))
}

/// Whether `name` spells `reference` as it displays: `<branch>` for a local
/// bookmark, `<branch>@<remote>` for a remote's.
fn spells(reference: &BookmarkRef, name: &str) -> bool {
    let rest = name.strip_prefix(reference.branch().as_str());
    match reference {
        BookmarkRef::Local(_) => rest == Some(""),
        BookmarkRef::Remote { remote, .. } => {
            rest.and_then(|rest| rest.strip_prefix('@')) == Some(remote.as_str())
        }
    }
}

fn is_commit_token(token: &str) -> bool {
    (12..=40).contains(&token.len())
        && token
            .chars()
            .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase())
}

fn visible_contains(visible: &BTreeSet<String>, token: &str) -> bool {
    visible
        .range(token.to_owned()..)
        .next()
        .is_some_and(|id| id.starts_with(token))
}

/// How long ago `ts` was, as a bare age: the shortest form that is still
/// true, `now`, `12m`, `4h`, `3d`. A sentence says it with [`ago`].
///
/// `None` when the timestamp does not parse.
pub fn age(ts: &str, now: jiff::Timestamp) -> Option<String> {
    Some(whole_units(seconds_since(ts, now)?).unwrap_or_else(|| "now".to_owned()))
}

/// [`age`] as a sentence says it: `just now` under a minute, else `12m ago`,
/// `4h ago`, `3d ago`. A bare age with " ago" after it would read `now ago`.
///
/// `None` when the timestamp does not parse.
pub fn ago(ts: &str, now: jiff::Timestamp) -> Option<String> {
    Some(
        whole_units(seconds_since(ts, now)?)
            .map_or_else(|| "just now".to_owned(), |age| format!("{age} ago")),
    )
}

/// The seconds from `ts` to `now`: never negative, since a clock that ran
/// backwards is not a negative age.
fn seconds_since(ts: &str, now: jiff::Timestamp) -> Option<i64> {
    let then = ts.parse::<jiff::Timestamp>().ok()?;
    Some(now.as_second().saturating_sub(then.as_second()).max(0))
}

/// `seconds` in its largest whole unit, `12m`, `4h`, `3d`; `None` under a
/// minute, which has none.
fn whole_units(seconds: i64) -> Option<String> {
    if seconds < 60 {
        None
    } else if seconds < 3600 {
        Some(format!("{}m", seconds / 60))
    } else if seconds < 86_400 {
        Some(format!("{}h", seconds / 3600))
    } else {
        Some(format!("{}d", seconds / 86_400))
    }
}

/// Render ledger text for an inline human terminal field.
///
/// Every control character becomes U+FFFD so compact fields cannot emit
/// terminal control sequences while JSON remains the raw structured
/// representation.
pub fn inline_human_text(text: &str) -> String {
    escape_human_text(text, false)
}

/// [`inline_human_text`] as one shell word, for a name inside a printed
/// command that a person pastes.
///
/// A name of only `A-Za-z0-9._/+-`, as every release name without a label
/// is, stays as it is. Any other is put in single quotes, each `'` in it
/// written `'\''`, so the shell runs no part of it: a label may hold `$`,
/// `(`, `;`, a quote or a backtick.
pub fn shell_word(text: &str) -> String {
    let shown = inline_human_text(text);
    let plain = |character: char| {
        character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '/' | '+' | '-')
    };
    if !shown.is_empty() && shown.chars().all(plain) {
        return shown;
    }
    format!("'{}'", shown.replace('\'', r"'\''"))
}

/// Render ledger body prose for a human terminal.
///
/// Line feeds remain available for the caller to indent; every other control
/// character becomes U+FFFD.
pub fn body_human_text(text: &str) -> String {
    escape_human_text(text, true)
}

/// Render a problem for a one-line human report.
///
/// A problem often quotes jj or git, which print more than one line (jj's
/// "Concurrent modification detected" before its error, git's "Another git
/// process" sentence). Each non-blank line is trimmed. A line that continues
/// a sentence git wrapped joins with a space; every other line joins with
/// `; `. The result is escaped as [`inline_human_text`] escapes it, so a line
/// break never reads as U+FFFD.
pub fn problem_human_text(text: &str) -> String {
    let mut joined = String::with_capacity(text.len());
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if !joined.is_empty() {
            joined.push_str(if continues_sentence(line) { " " } else { "; " });
        }
        joined.push_str(line);
    }
    inline_human_text(&joined)
}

/// Whether a line continues the sentence before it: it starts lower-case
/// and is not a new message under a prefix such as git's `fatal:`, `error:`,
/// `warning:` or `hint:` (a first word that ends in a colon).
fn continues_sentence(line: &str) -> bool {
    let prefixed = line
        .split_whitespace()
        .next()
        .is_some_and(|word| word.len() > 1 && word.ends_with(':'));
    line.starts_with(char::is_lowercase) && !prefixed
}

/// Every [`char::is_control`] character becomes U+FFFD: the C0 controls and
/// DEL, and the C1 controls U+0080 to U+009F too, two of which a terminal
/// reading UTF-8 as ISO 2022 takes for introducers (U+009B is CSI, U+009D is
/// OSC). [`is_ledger_component`] already judges a name by the same question,
/// and an escaper that asked a narrower one let half the controls through
/// every field it renders.
fn escape_human_text(text: &str, preserve_line_feeds: bool) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() && !(preserve_line_feeds && character == '\n') {
                '\u{fffd}'
            } else {
                character
            }
        })
        .collect()
}

/// An owned release event, built before a write lands and compared again
/// before its append. Automatic author, time and anchor fields are still
/// supplied by [`Scribe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventDraft {
    pub subject: Option<String>,
    pub historical: Option<Historical>,
    pub inherited_predecessor: Option<String>,
    pub text: String,
    pub evidence: Vec<String>,
    pub parents: Vec<RecordedParent>,
    pub fix_files: Vec<FixFile>,
    pub loss_references: Vec<String>,
}

impl EventDraft {
    /// Borrow the subject while supplying the event fields to the scribe.
    pub fn draft(&self) -> Draft<'_> {
        Draft {
            kind: if self.historical.is_some() {
                Kind::Historical
            } else {
                Kind::Event
            },
            historical: self.historical.clone(),
            inherited_predecessor: self.inherited_predecessor.clone(),
            evidence: self.evidence.clone(),
            parents: self.parents.clone(),
            fix_files: self.fix_files.clone(),
            loss_references: self.loss_references.clone(),
            ..Draft::event(self.subject.as_deref(), self.text.clone(), None)
        }
    }
}

/// An entry before its automatic fields are stamped.
#[derive(Debug)]
pub struct Draft<'a> {
    /// The ref this is about, or nothing for an entry about the repository.
    pub subject: Option<&'a str>,
    pub kind: Kind,
    pub historical: Option<Historical>,
    pub inherited_predecessor: Option<String>,
    /// A terminal ruling token when this note is a disposition.
    pub disposition: Option<String>,
    /// What the entry states about its subject, beside its prose.
    pub statement: Option<Stated>,
    pub text: String,
    pub evidence: Vec<String>,
    /// The pull request stated for the subject, read from the store by the
    /// caller. Never a forge call: a round trip here would make every claim,
    /// track and sync pay for a network hop to record what it just did.
    pub pr: Option<u64>,
    /// The parent set a release cut, edit or adopt records; empty for every
    /// other entry.
    pub parents: Vec<RecordedParent>,
    /// The files of an `adopt`'s fix by hand, whole ([`Entry::fix_files`]);
    /// empty for every other entry.
    pub fix_files: Vec<FixFile>,
    /// The file a `knives release decide` decided at one cut commit
    /// ([`Entry::decided_files`]); empty for every other entry.
    pub decided_files: Vec<DecidedFile>,
    /// The reviewed resolution-only new files a `knives release decide
    /// --resolution-only` recorded ([`Entry::resolution_files`]); empty for
    /// every other entry.
    pub resolution_files: Vec<DecidedFile>,
    /// The superseded tips the write keeps as loss references
    /// ([`Entry::loss_references`]); empty for every other entry.
    pub loss_references: Vec<String>,
    /// What the write this entry records did to the claim on its subject, as
    /// [`Draft::about_claim`] sets it; `None` on every entry that changed no
    /// claim.
    pub claim_change: Option<String>,
    pub claim_change_why: Option<String>,
    pub previous_owner: Option<String>,
    pub previous_kind: Option<String>,
    pub previous_started: Option<String>,
    pub previous_last_seen: Option<String>,
    pub previous_why: Option<String>,
}

/// A statement a [`Draft`] makes, with the stamp of the one it replaces.
#[derive(Debug, Clone)]
pub struct Stated {
    pub statement: Statement,
    /// The stamp of the live statement of the same kind about the subject,
    /// read under the state lock ([`crate::statement::Statements::stamp`]).
    /// The entry is stamped after it whatever this machine's clock says, so
    /// a writer whose clock runs behind the one that made it still replaces
    /// it.
    pub replaces: Option<jiff::Timestamp>,
}

impl<'a> Draft<'a> {
    /// An event: something this tool did, recorded as part of doing it. It
    /// states nothing until the caller sets [`Draft::statement`].
    pub const fn event(subject: Option<&'a str>, text: String, pr: Option<u64>) -> Self {
        Self {
            subject,
            kind: Kind::Event,
            historical: None,
            inherited_predecessor: None,
            disposition: None,
            statement: None,
            text,
            evidence: Vec::new(),
            pr,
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

    /// Record what this entry's write did to the claim on its subject:
    /// `change`, the reason `why` the claim carries after it, and the holder
    /// `displaced` where another owner name held the claim this write took
    /// or released.
    ///
    /// `None` for `change` records nothing about the holder, whatever else
    /// is given: a `finish` that only states a supersession, and every write
    /// that is not about a claim, left the holder as it was.
    #[must_use]
    pub fn about_claim(
        self,
        change: Option<ClaimChange>,
        why: Option<&str>,
        displaced: Option<&Displaced>,
    ) -> Self {
        let Some(change) = change else { return self };
        Self {
            claim_change: Some(change.as_str().to_owned()),
            claim_change_why: why.map(str::to_owned),
            previous_owner: displaced.map(|previous| previous.owner.clone()),
            previous_kind: displaced.map(|previous| previous.kind.clone()),
            previous_started: displaced.map(|previous| previous.started.clone()),
            previous_last_seen: displaced.and_then(|previous| previous.last_seen.clone()),
            previous_why: displaced.map(|previous| previous.why.clone()),
            ..self
        }
    }
}

/// The subject's refs a write read to anchor its entry
/// ([`Scribe::record_reading`]).
#[derive(Debug, Default)]
pub struct Anchoring {
    /// Where the subject points here: its local tip, then its tip on each
    /// remote ([`crate::jj::Repo::tips_of`]). Empty when it is no bookmark
    /// here, the entry has no subject, or the checkout could not be read.
    pub tips: Vec<(BookmarkRef, CommitId)>,
    pub(crate) ref_lock: Option<PathBuf>,
}

/// Where automatic events go, and who is writing them.
///
/// Bound once per command rather than threaded as four arguments: every event a
/// single run records has the same repository, checkout, owner and ledger.
#[derive(Debug)]
pub struct Scribe {
    ledger: Ledger,
    repo: UpstreamName,
    /// The checkout whose refs anchor entries; none for a writer acting on the
    /// ledger alone.
    checkout: Option<PathBuf>,
    owner: String,
    /// The writer's `git config user.email`, asked once, at the first entry:
    /// a command that writes nothing never asks.
    email: std::sync::OnceLock<Option<String>>,
    /// The fork's publish remote, for a recording command's writer
    /// ([`Scribe::publishing_to`]): each release write it records is
    /// published there before its event is appended
    /// ([`crate::ledger_retention::Publication`]), and it appends no event of
    /// a write that was not ([`crate::ledger_retention::before_record`]).
    /// `None` for a writer that records no release write of its own, such as
    /// a claim's or a note's: its entries touch no ref.
    publish_remote: Option<String>,
}

impl Scribe {
    /// A writer that publishes nothing: a recording command's writer is
    /// [`Scribe::publishing_to`] the fork's publish remote.
    pub const fn new(ledger: Ledger, repo: UpstreamName, path: PathBuf, owner: String) -> Self {
        Self {
            ledger,
            repo,
            checkout: Some(path),
            owner,
            email: std::sync::OnceLock::new(),
            publish_remote: None,
        }
    }

    /// A writer with no checkout of the fork to ask, whose entries carry no
    /// anchor.
    pub const fn unanchored(ledger: Ledger, repo: UpstreamName, owner: String) -> Self {
        Self {
            ledger,
            repo,
            checkout: None,
            owner,
            email: std::sync::OnceLock::new(),
            publish_remote: None,
        }
    }

    /// This writer, recording each release write only once this process
    /// published it to `remote`, the fork's publish remote
    /// ([`crate::config::RepoEntry::publish_remote`]): the writer every
    /// recording command records with. The command publishes each write
    /// before the write moves a bookmark
    /// ([`crate::ledger_retention::Publication::push`]).
    #[must_use]
    pub fn publishing_to(self, remote: &str) -> Self {
        Self {
            publish_remote: Some(remote.to_owned()),
            ..self
        }
    }

    pub const fn repo(&self) -> &UpstreamName {
        &self.repo
    }

    pub const fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Append `draft`, stamping the fields no caller supplies, and list it
    /// among what this process appended ([`appended`]).
    pub fn record(&self, draft: &Draft<'_>) -> Result<Entry, LedgerError> {
        self.record_to(draft).map(|(entry, _)| entry)
    }

    /// [`Scribe::record`], with the subject's refs its anchor was chosen
    /// from, for a writer that tells its caller what the anchor misses.
    pub fn record_reading(&self, draft: &Draft<'_>) -> Result<(Entry, Anchoring), LedgerError> {
        let (entry, anchoring) = self.stamped(draft, true);
        let _ = self.write(&entry)?;
        Ok((entry, anchoring))
    }

    /// [`Scribe::record`], with the path of the file the entry was written to.
    pub fn record_to(&self, draft: &Draft<'_>) -> Result<(Entry, PathBuf), LedgerError> {
        let (entry, _) = self.stamped(draft, false);
        let path = self.write(&entry)?;
        Ok((entry, path))
    }

    /// Append `drafts` as entries stamped in the order given, each after the
    /// one before it, and write the newest first.
    ///
    /// A run cut short between two writes, or a write that fails, leaves the
    /// later entries without the earlier ones, never the reverse: a `depends`
    /// forget followed by the list it leaves never lands as the forget alone,
    /// which would erase every requirement.
    pub fn record_in_order(&self, drafts: &[Draft<'_>]) -> Result<Vec<Entry>, LedgerError> {
        let entries: Vec<Entry> = drafts
            .iter()
            .map(|draft| self.stamped(draft, false).0)
            .collect();
        for entry in entries.iter().rev() {
            let _ = self.write(entry)?;
        }
        Ok(entries)
    }

    /// `draft` as an entry, its automatic fields stamped, and the subject's
    /// refs its anchor was chosen from ([`Scribe::anchor`]).
    fn stamped(&self, draft: &Draft<'_>, reading: bool) -> (Entry, Anchoring) {
        let ts = monotonic_after(draft.statement.as_ref().and_then(|stated| stated.replaces))
            .to_string();
        let (anchor, anchor_ref, anchoring) = self.anchor(draft, reading);
        let entry = Entry {
            ts,
            owner: self.owner.clone(),
            email: self
                .email
                .get_or_init(|| git_user_email(self.checkout.as_deref()))
                .clone(),
            subject: draft.subject.map(str::to_owned),
            kind: draft.kind,
            historical: draft.historical.clone(),
            inherited_predecessor: draft.inherited_predecessor.clone(),
            disposition: draft.disposition.clone(),
            statement: draft
                .statement
                .as_ref()
                .map(|stated| stated.statement.clone()),
            text: draft.text.clone(),
            evidence: draft.evidence.clone(),
            anchor,
            anchor_ref,
            pr: draft.pr,
            parents: draft.parents.clone(),
            fix_files: draft.fix_files.clone(),
            decided_files: draft.decided_files.clone(),
            resolution_files: draft.resolution_files.clone(),
            loss_references: draft.loss_references.clone(),
            claim_change: draft.claim_change.clone(),
            claim_change_why: draft.claim_change_why.clone(),
            previous_owner: draft.previous_owner.clone(),
            previous_kind: draft.previous_kind.clone(),
            previous_started: draft.previous_started.clone(),
            previous_last_seen: draft.previous_last_seen.clone(),
            previous_why: draft.previous_why.clone(),
        };
        (entry, anchoring)
    }

    /// Write `entry` as one file and list it among what this process
    /// appended ([`appended`]). A writer [`Scribe::publishing_to`] the
    /// fork's publish remote appends an event that records a release write
    /// only once this process published the write there, and its local root
    /// holds ([`crate::ledger_retention::before_record`]).
    fn write(&self, entry: &Entry) -> Result<PathBuf, LedgerError> {
        if let (Some(checkout), Some(remote)) = (&self.checkout, &self.publish_remote) {
            crate::ledger_retention::before_record(checkout, remote, entry)
                .map_err(LedgerError::Retain)?;
        }
        let path = self.ledger.append(entry)?;
        appended_list().push(Appended {
            fork: self.repo.clone(),
            path: path.clone(),
        });
        Ok(path)
    }

    /// Record that this tool did something, as part of doing it.
    pub fn event(
        &self,
        subject: Option<&str>,
        text: String,
        pr: Option<u64>,
    ) -> Result<Entry, LedgerError> {
        self.record(&Draft::event(subject, text, pr))
    }

    /// The subject's tip now, or nothing when it does not resolve; the ref it
    /// was read from, where the draft's evidence chose it
    /// ([`Entry::anchor_ref`]); and the subject's refs it was chosen from,
    /// read when `reading`, or when the draft names evidence, which needs them.
    ///
    /// The first of the subject's tips, local or on a remote, that an evidence
    /// item resolves to, the local one first where several hold the commit: a
    /// clone's local bookmark can be behind the head another clone pushed, or
    /// missing, while the entry is evidence of that head. Evidence that is no
    /// tip of the subject, such as the trunk commit a reproduction ran on,
    /// never anchors it, so the anchor is always where the subject points.
    /// Else what the subject resolves to here, its local bookmark.
    ///
    /// One local repository open per append. A branch deleted since, a reaped
    /// release ref, and a checkout that is not a repository all land here, and
    /// none of them is a reason to lose the entry.
    fn anchor(
        &self,
        draft: &Draft<'_>,
        reading: bool,
    ) -> (Option<String>, Option<String>, Anchoring) {
        let Some(subject) = draft.subject else {
            return (None, None, Anchoring::default());
        };
        let Some(checkout) = &self.checkout else {
            return (None, None, Anchoring::default());
        };
        let repo = match crate::jj::Repo::open(checkout) {
            Ok(repo) => repo,
            Err(crate::jj::JjError::OpenRefLocked { lock, .. }) if reading => {
                return (
                    None,
                    None,
                    Anchoring {
                        ref_lock: Some(lock),
                        ..Anchoring::default()
                    },
                );
            }
            Err(_) => return (None, None, Anchoring::default()),
        };
        let tips = if reading || !draft.evidence.is_empty() {
            repo.tips_of(subject)
        } else {
            Vec::new()
        };
        let named = if tips.is_empty() {
            None
        } else {
            draft
                .evidence
                .iter()
                .filter_map(|item| repo.resolve_commit(item.trim()).ok())
                .find_map(|commit| tips.iter().find(|(_, tip)| *tip == commit))
        };
        let (anchor, anchor_ref) = named.map_or_else(
            || (repo.resolve_commit(subject).ok(), None),
            |(reference, tip)| (Some(tip.clone()), Some(reference.to_string())),
        );
        let anchor = anchor.map(|commit| commit.as_str().to_owned());
        (
            anchor,
            anchor_ref,
            Anchoring {
                tips,
                ..Anchoring::default()
            },
        )
    }
}

/// `git config user.email` where the writer writes: in the fork's checkout,
/// where a repository's own identity overrides the user's, or where the
/// command runs when there is no checkout. `None` when git reports none, or
/// an empty one: an entry carries the address git would commit as, or no
/// address, never a guess.
fn git_user_email(checkout: Option<&Path>) -> Option<String> {
    let mut command = checkout.map_or_else(crate::bind::git_command, crate::bind::git);
    let output = command
        .args(["config", "--get", "user.email"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let email = String::from_utf8(output.stdout).ok()?;
    let email = email.trim();
    (!email.is_empty()).then(|| email.to_owned())
}

/// Make a completed temporary entry visible without replacing an existing one.
fn persist_entry(temporary: tempfile::NamedTempFile, path: PathBuf) -> Result<(), LedgerError> {
    temporary
        .persist_noclobber(&path)
        .map(|_| ())
        .map_err(|error| {
            let reason = error.error;
            if reason.kind() == std::io::ErrorKind::AlreadyExists {
                LedgerError::Collision { path }
            } else {
                LedgerError::Write { path, reason }
            }
        })
}

/// `20260815T221403.123456789Z-4f2a.md`: the entry's timestamp compacted to a
/// filename at nanosecond precision, then four random hex characters. Every
/// column is fixed width, so lexicographic order over the directory is
/// chronological order — the property `entries` sorts by.
///
/// The suffix exists for two writers inside the same nanosecond. It comes from
/// `RandomState` hashing the stamp and a process-wide counter — the idiom
/// `src/hook/guidance.rs` already uses for its nonce — because the crate
/// carries no `rand` dependency and sixteen bits do not justify one.
fn entry_file_name(ts: jiff::Timestamp) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = RandomState::new().build_hasher();
    ts.as_nanosecond().hash(&mut hasher);
    COUNTER.fetch_add(1, Ordering::Relaxed).hash(&mut hasher);
    let suffix = hasher.finish() & 0xffff;
    format!(
        "{}.{:09}Z-{suffix:04x}.md",
        ts.strftime("%Y%m%dT%H%M%S"),
        ts.subsec_nanosecond()
    )
}

/// Whether `name` is a file name [`entry_file_name`] writes:
/// `YYYYMMDDTHHMMSS.nnnnnnnnnZ-xxxx.md`, digits where the stamp has them and
/// four lowercase hex characters for the suffix.
///
/// The one definition of an entry file every side holds to: a read takes
/// only these ([`Ledger::read`] names any other `*.md` as a problem), a
/// sweep sends only these, and a pull refuses a peer's tree naming anything
/// else, so a name no knives wrote, a terminal control sequence among them,
/// never enters a ledger from another machine.
pub fn is_entry_file_name(name: &str) -> bool {
    const SHAPE: &[u8] = b"00000000T000000.000000000Z-xxxx.md";
    name.len() == SHAPE.len()
        && name.bytes().zip(SHAPE).all(|(byte, &shape)| match shape {
            b'0' => byte.is_ascii_digit(),
            b'x' => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
            _ => byte == shape,
        })
}

/// An entry, and the problem with its statement when this knives cannot read
/// it ([`read_statement`]).
pub type Parsed = (Entry, Option<LedgerError>);

/// One entry file, beside what [`parse_bytes`] made of it.
type ParsedFile = (PathBuf, Result<Parsed, LedgerError>);

/// One entry file's bytes: TOML frontmatter between `+++` fences, then the
/// text.
///
/// `path` names the file in what goes wrong: a local read's own path, or
/// where a pull would put a peer's ([`crate::ledger_git`]), which parses
/// what it fetches with this before it writes it.
pub fn parse_bytes(path: &Path, bytes: &[u8]) -> Result<Parsed, LedgerError> {
    let text = std::str::from_utf8(bytes).map_err(|error| LedgerError::Parse {
        path: path.to_owned(),
        detail: format!("not UTF-8: {error}"),
    })?;
    let Some(rest) = text.strip_prefix("+++\n") else {
        return Err(LedgerError::Parse {
            path: path.to_owned(),
            detail: "missing the opening +++ fence".to_owned(),
        });
    };
    let (mut frontmatter, body) = split_fenced(rest).map_err(|detail| LedgerError::Parse {
        path: path.to_owned(),
        detail,
    })?;
    // Checked here rather than at every reader: a timestamp nothing can order
    // is a corrupt record, and one loud error beats a breadcrumb with no age.
    if frontmatter.ts.parse::<jiff::Timestamp>().is_err() {
        return Err(LedgerError::Timestamp {
            path: path.to_owned(),
            ts: frontmatter.ts,
        });
    }
    if let Some(detail) = provenance_problem(
        frontmatter.kind,
        frontmatter.historical.as_ref(),
        frontmatter.inherited_predecessor.as_deref(),
    ) {
        return Err(LedgerError::Parse {
            path: path.to_owned(),
            detail: detail.to_owned(),
        });
    }
    let (statement, problem) = match frontmatter.statement.take().map(read_statement) {
        None => (None, None),
        Some(Ok(statement)) => (Some(statement), None),
        Some(Err(detail)) => (
            None,
            Some(LedgerError::Statement {
                path: path.to_owned(),
                detail,
            }),
        ),
    };
    Ok((frontmatter.into_entry(statement, body), problem))
}

/// A `statement` table, when this knives can read every part of it: no field
/// it does not know, a kind it knows, and a value that kind holds.
///
/// Anything less states nothing, rather than a part of it: a reader that took
/// the parts it knows could read a newer knives' statement as a different one
/// of its own, and one that skipped a value its kind cannot hold would read
/// an older statement, or a shorter list, as the live one while saying so.
fn read_statement(value: toml::Value) -> Result<Statement, String> {
    let statement: Statement = value
        .try_into()
        .map_err(|error: toml::de::Error| error.message().trim_end().to_owned())?;
    if statement.kind == crate::statement::StatementKind::Unknown {
        return Err("its kind is one this knives does not know".to_owned());
    }
    statement.check()?;
    Ok(statement)
}

/// The frontmatter before the closing `+++` fence, and the body after it.
///
/// The closing fence is the first `+++` line whose preceding block parses as
/// TOML — not the first `+++` line outright, because a frontmatter value
/// containing a newline serializes as a multi-line TOML string, and such a
/// string may itself contain a bare `+++` line. A fence-looking line that does
/// not close a parseable block is part of the frontmatter and the scan moves
/// on; the body is returned verbatim minus the trailing newline `append` adds.
fn split_fenced(rest: &str) -> Result<(Frontmatter, String), String> {
    let mut front = String::new();
    let mut first_error: Option<toml::de::Error> = None;
    let mut lines = rest.split_inclusive('\n');
    while let Some(line) = lines.next() {
        if line == "+++\n" || line == "+++" {
            match toml::from_str::<Frontmatter>(&front) {
                Ok(frontmatter) => {
                    let mut body: String = lines.collect();
                    if body.ends_with('\n') {
                        body.pop();
                    }
                    return Ok((frontmatter, body));
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        front.push_str(line);
    }
    Err(first_error.map_or_else(
        || "missing the closing +++ fence".to_owned(),
        |error| error.to_string(),
    ))
}

/// `Timestamp::now`, bumped to be strictly later than every stamp this process
/// has handed out, and than `after` when there is one.
///
/// Two draws back-to-back can be equal on a coarse platform clock, and equal
/// stamps would leave read order to the random filename suffix — the sync
/// tests assert the order of entries one command writes, so that order must
/// not be a coin toss. A clock that did not advance is nudged one nanosecond
/// past the last stamp instead. Across processes the wall clock is the order,
/// as it always was, except that a statement is stamped after the one it
/// replaces ([`Stated::replaces`]); the suffix and `create_new` cover
/// genuinely concurrent writers.
fn monotonic_after(after: Option<jiff::Timestamp>) -> jiff::Timestamp {
    static LAST: std::sync::Mutex<Option<jiff::Timestamp>> = std::sync::Mutex::new(None);
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let stamp = stamp_after(jiff::Timestamp::now(), (*last).max(after));
    *last = Some(stamp);
    stamp
}

/// `now`, or one nanosecond past `floor` when `now` is not later than it.
fn stamp_after(now: jiff::Timestamp, floor: Option<jiff::Timestamp>) -> jiff::Timestamp {
    match floor {
        Some(floor) if now <= floor => floor + jiff::SignedDuration::from_nanos(1),
        _ => now,
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::*;
    use std::collections::BTreeSet;

    fn entry(subject: Option<&str>, text: &str) -> Entry {
        Entry {
            ts: "2026-08-15T22:14:03Z".to_owned(),
            owner: "ses_fff688".to_owned(),
            email: None,
            subject: subject.map(str::to_owned),
            kind: Kind::Note,
            historical: None,
            inherited_predecessor: None,
            text: text.to_owned(),
            evidence: Vec::new(),
            anchor: Some("6c42fe71".to_owned()),
            anchor_ref: None,
            pr: None,
            parents: Vec::new(),
            fix_files: Vec::new(),
            decided_files: Vec::new(),
            resolution_files: Vec::new(),
            loss_references: Vec::new(),
            disposition: None,
            statement: None,
            claim_change: None,
            claim_change_why: None,
            previous_owner: None,
            previous_kind: None,
            previous_started: None,
            previous_last_seen: None,
            previous_why: None,
        }
    }
    fn entry_at(ts: &str, subject: Option<&str>, text: &str) -> Entry {
        Entry {
            ts: ts.to_owned(),
            ..entry(subject, text)
        }
    }

    /// The one entry file in `dir`, for a test that inspects what was written.
    fn only_file(dir: &Path) -> PathBuf {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|dirent| dirent.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1, "expected exactly one entry file: {files:?}");
        files.remove(0)
    }

    #[test]
    fn entries_read_back_in_stamp_order_whatever_the_write_order() {
        // Chronology lives in the filename stamp now, not in a shared file's
        // append order: whoever wrote first by clock reads first, even when
        // the later entry hit the disk earlier.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));

        ledger
            .append(&entry_at(
                "2026-08-15T22:14:03.000000002Z",
                Some("feat/beta"),
                "second",
            ))
            .unwrap();
        ledger
            .append(&entry_at(
                "2026-08-15T22:14:03.000000001Z",
                Some("feat/alpha"),
                "first",
            ))
            .unwrap();

        let read = ledger.read().unwrap().entries;
        assert_eq!(read.len(), 2);
        assert_eq!(read[0].text, "first");
        assert_eq!(read[1].text, "second");
        assert_eq!(read[0].subject.as_deref(), Some("feat/alpha"));
        assert_eq!(read[0].kind, Kind::Note);
        assert_eq!(read[0].anchor.as_deref(), Some("6c42fe71"));
    }

    #[test]
    fn each_entry_a_scribe_appends_is_listed_in_order_and_one_can_be_taken_out() {
        let _lock = crate::config::test_support::environment_lock();
        // Given: writers for two forks, appending three entries between them.
        let dir = tempfile::tempdir().unwrap();
        let scribe = |name: &str| {
            Scribe::unanchored(
                Ledger::at(dir.path().join(name)),
                UpstreamName::new(name),
                "ses_fff688".to_owned(),
            )
        };
        let (one, two) = (scribe("acme/one"), scribe("acme/two"));
        let mut wrote = Vec::new();
        for (scribe, text) in [(&one, "first"), (&two, "second"), (&one, "third")] {
            let (_, path) = scribe
                .record_to(&Draft::event(None, text.to_owned(), None))
                .unwrap();
            wrote.push(Appended {
                fork: scribe.repo().clone(),
                path,
            });
        }
        // Other tests in this process may append too: only this one's
        // entries are looked at.
        let mine = || -> Vec<Appended> {
            appended()
                .into_iter()
                .filter(|appended| appended.path.starts_with(dir.path()))
                .collect()
        };

        // Then: the list holds each, with its fork, in the order appended.
        assert_eq!(mine(), wrote);

        // When: the second is taken out.
        assert!(forget_appended(&wrote[1].path));

        // Then: it alone went, and a second removal finds nothing to take.
        assert_eq!(mine(), [wrote[0].clone(), wrote[2].clone()]);
        assert!(!forget_appended(&wrote[1].path));
        assert!(wrote[1].path.is_file(), "the list is not the file");
    }

    #[test]
    fn a_ledger_that_does_not_exist_yet_is_empty_rather_than_an_error() {
        // A repository nobody has notched is the normal case, not a failure.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("never-written"));
        assert_eq!(ledger.read().unwrap().entries, Vec::<Entry>::new());
    }

    #[test]
    fn an_unreadable_ledger_ancestor_is_an_error_not_an_empty_ledger() {
        // `exists` turns the ENOTDIR from a file occupying `blocked` into
        // false; `read_dir` must instead preserve the error, or history reads
        // as never-notched.
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, "not a directory").unwrap();
        let ledger = Ledger::at(blocked.join("a-repo"));

        let error = ledger.read().unwrap_err();
        assert!(
            matches!(&error, LedgerError::Read { path: actual, .. } if actual.as_path() == ledger.path()),
            "was: {error}"
        );
    }

    #[test]
    fn an_absent_subject_pr_and_anchor_survive_as_absent() {
        // A repo-level entry has no subject; an entry about a deleted branch has
        // no anchor. Neither may come back as an empty string, which would read
        // as a branch named "".
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let bare = Entry {
            anchor: None,
            ..entry(None, "the fork needs a release cut before Friday")
        };
        ledger.append(&bare).unwrap();

        let read = ledger.read().unwrap().entries;
        assert_eq!(read[0].subject, None);
        assert_eq!(read[0].anchor, None);
        assert_eq!(read[0].pr, None);
        // And: absent fields are omitted from the frontmatter rather than
        // written as some empty stand-in, so nothing reads back as present.
        let text = std::fs::read_to_string(only_file(ledger.path())).unwrap();
        assert!(!text.contains("subject"), "was: {text}");
        assert!(!text.contains("anchor"), "was: {text}");
    }

    #[test]
    fn a_frontmatter_key_this_version_does_not_know_is_ignored_rather_than_rejected() {
        // Entry files are never rewritten, so a newer binary may add a key and
        // an older one must still read the file. That is the whole evolution
        // story.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("20260815T221403.000000000Z-0000.md"),
            "+++\nts = \"2026-08-15T22:14:03Z\"\nowner = \"x\"\nkind = \"event\"\n\
             from_the_future = \"v\"\n+++\nclaimed\n",
        )
        .unwrap();

        let read = Ledger::at(path).read().unwrap().entries;
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].kind, Kind::Event);
        assert_eq!(read[0].text, "claimed");
    }

    /// What an `adopt` event says that changed `x, y.txt` beyond its
    /// baseline's conflicts: its list joins paths with that separator.
    const ADOPT_TEXT: &str = "edited integration as 0123456789ab (change kkkkkkkkkkkk) with 1 \
        parent(s): adopted: replaces the recorded cut 1123456789ab; measured against the \
        recorded cut 1123456789ab; changed beyond the baseline's conflicts: x, y.txt (why: a \
        fix); parents: feat/x@2123456789ab";

    /// The `fix_files` list of an adopt of `x, y.txt`, as TOML.
    const LISTED: &str = "[[fix_files]]\npath = \"x, y.txt\"\nchange = \"beyond\"\n";

    /// The file of an `adopt` event that says [`ADOPT_TEXT`], with `list`
    /// last in its frontmatter: empty for the event an older knives writes.
    fn adopt_file(list: &str) -> String {
        format!(
            "+++\nts = \"2026-08-15T22:14:03Z\"\nowner = \"x\"\nsubject = \"integration\"\n\
             kind = \"event\"\nevidence = [\"0123456789ab\", \"2123456789ab\"]\n{list}+++\n\
             {ADOPT_TEXT}\n"
        )
    }

    /// The one entry of a ledger whose one file holds `contents`, which
    /// reads with no problem.
    fn read_one(contents: &str) -> Entry {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("20260815T221403.000000000Z-0000.md"), contents).unwrap();
        let read = Ledger::at(path).read().unwrap();
        assert!(read.problems.is_empty(), "{:?}", read.problems);
        assert_eq!(read.entries.len(), 1, "{:?}", read.entries);
        read.entries.into_iter().next().unwrap()
    }

    #[test]
    fn an_adopts_fix_files_round_trip_whole() {
        // Given: an adopt event that lists the files of its fix, each a path
        // that holds a separator its text joins or ends a list with.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let adopt = Entry {
            kind: Kind::Event,
            fix_files: vec![
                FixFile {
                    path: "x, y.txt".to_owned(),
                    change: FixChange::Resolved,
                },
                FixFile {
                    path: "x (why: y.txt; z".to_owned(),
                    change: FixChange::Beyond,
                },
            ],
            ..entry(Some("integration"), ADOPT_TEXT)
        };

        // When: it is written and read back.
        ledger.append(&adopt).unwrap();
        let read = ledger.read().unwrap().entries;

        // Then: each path reads back whole, with how the adopt changed it.
        assert_eq!(read, vec![adopt]);
    }

    #[test]
    fn an_adopt_event_without_its_fix_files_reads_as_an_older_knives_wrote_it() {
        // Given: an adopt event as this knives writes it, with its
        // `fix_files` list, and the same event with the list removed, as a
        // knives from before the list writes it.
        let listed = read_one(&adopt_file(LISTED));

        // When: the event without the list is read.
        let older = read_one(&adopt_file(""));

        // Then: it reads as the same event with no list, and the event with
        // the list reads its path whole.
        assert_eq!(
            older,
            Entry {
                fix_files: Vec::new(),
                ..listed.clone()
            }
        );
        assert_eq!(older.text, ADOPT_TEXT);
        assert_eq!(
            listed.fix_files,
            vec![FixFile {
                path: "x, y.txt".to_owned(),
                change: FixChange::Beyond,
            }]
        );
    }

    #[test]
    fn an_adopt_event_with_keys_this_knives_does_not_know_still_reads() {
        // Given: an adopt event as a newer knives may write it: one more
        // list beside `fix_files`, one more key in a record of it, and a word
        // for how the adopt changed a file that this knives does not know.
        // An older knives sees the list this one writes the same way.
        let newer = adopt_file(
            "[[fix_files]]\npath = \"x, y.txt\"\nchange = \"beyond\"\nfrom_the_future = 1\n\
             [[fix_files]]\npath = \"z.txt\"\nchange = \"renamed\"\n\
             [[later_list]]\npath = \"w.txt\"\n",
        );

        // When: it is read.
        let read = read_one(&newer);

        // Then: it reads, with its text and each path of its fix whole.
        assert_eq!(read.text, ADOPT_TEXT);
        assert_eq!(
            read.fix_files,
            vec![
                FixFile {
                    path: "x, y.txt".to_owned(),
                    change: FixChange::Beyond,
                },
                FixFile {
                    path: "z.txt".to_owned(),
                    change: FixChange::Unknown,
                },
            ]
        );
    }

    #[test]
    fn a_decisions_decided_files_round_trip_whole_and_an_event_without_them_reads_none() {
        // Given: a decision event that binds one file of one cut commit by
        // the SHA-256 of its bytes, at a path that holds a separator.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let decision = Entry {
            kind: Kind::Event,
            evidence: vec!["https://example.com/review/1".to_owned()],
            decided_files: vec![DecidedFile {
                path: "packages/x, y/CHANGELOG.md".to_owned(),
                sha256: "ab".repeat(32),
                cut: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            }],
            ..entry(
                Some("integration"),
                "decided integration at 0123456789abcdef0123456789abcdef01234567",
            )
        };

        // When: it is written and read back, and an event of the same shape
        // with no list, as every other event and an older knives write it,
        // is read.
        ledger.append(&decision).unwrap();
        let text = std::fs::read_to_string(only_file(ledger.path())).unwrap();
        let read = ledger.read().unwrap().entries;
        let older = read_one(&adopt_file(""));

        // Then: the file reads back whole, as its own list beside
        // `fix_files`, and the event without the list decides nothing.
        assert_eq!(read, vec![decision]);
        assert!(text.contains("[[decided_files]]\n"), "{text}");
        assert!(
            text.contains(
                "sha256 = \"abababababababababababababababababababababababababababababababab\""
            ),
            "{text}"
        );
        assert!(older.decided_files.is_empty(), "{older:?}");
    }

    #[test]
    fn a_resolution_files_list_round_trips_whole_and_is_absent_from_other_events() {
        // Given: a decision event that binds one reviewed resolution-only
        // new file of one cut commit by the SHA-256 of its bytes.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let decision = Entry {
            kind: Kind::Event,
            evidence: vec!["https://example.com/review/2".to_owned()],
            resolution_files: vec![DecidedFile {
                path: "packages/catalog/test/guard.test.ts".to_owned(),
                sha256: "cd".repeat(32),
                cut: "89abcdef0123456789abcdef0123456789abcdef".to_owned(),
            }],
            ..entry(
                Some("integration"),
                "decided integration at 89abcdef0123456789abcdef0123456789abcdef",
            )
        };

        // When: it is written and read back, and an event of the same shape
        // with no list, as every other event and an older knives write it,
        // is read.
        ledger.append(&decision).unwrap();
        let text = std::fs::read_to_string(only_file(ledger.path())).unwrap();
        let read = ledger.read().unwrap().entries;
        let older = read_one(&adopt_file(""));

        // Then: the file reads back in its own list, separate from
        // `decided_files` so an older knives never settles a fix by hand
        // with it, and the event without the list carries none.
        assert_eq!(read, vec![decision]);
        assert!(text.contains("[[resolution_files]]\n"), "{text}");
        assert!(!text.contains("[[decided_files]]\n"), "{text}");
        assert!(older.resolution_files.is_empty(), "{older:?}");
    }

    #[test]
    fn a_writes_loss_references_round_trip_and_an_event_without_them_reads_none() {
        // Given: an advance's edit event that keeps a superseded tip as a
        // loss reference, and the adopt event of an older knives, which
        // writes no such field.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let tip = "0123456789abcdef0123456789abcdef01234567";
        let advance = Entry {
            kind: Kind::Event,
            loss_references: vec![tip.to_owned()],
            ..entry(
                Some("release/2026-08-04"),
                "edited release/2026-08-04 as 1123456789ab (change kkkkkkkkkkkk) with 1 \
                 parent(s): advanced feat/x; lost: x.txt (feat/x@0123456789ab: 1 line(s)); why \
                 lost: rewritten; parents: feat/x@2123456789ab",
            )
        };

        // When: the advance is written and read back, and the older event
        // is read.
        ledger.append(&advance).unwrap();
        let read = ledger.read().unwrap().entries;
        let older = read_one(&adopt_file(""));

        // Then: the tip reads back whole, as no evidence, and the older event
        // keeps none.
        assert_eq!(read, vec![advance]);
        assert_eq!(read[0].loss_references, [tip]);
        assert!(!read[0].evidence.iter().any(|sha| sha == tip));
        assert_eq!(older.loss_references, Vec::<String>::new());
    }

    #[test]
    fn a_multi_line_text_round_trips_verbatim() {
        // The body IS the text — no escaping layer to get wrong in either
        // direction — and a fence-looking line inside the text must stay text
        // rather than truncate the body.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let text = "stopped\nby the owner\n+++\nthat line is prose, not a fence";
        ledger.append(&entry(Some("feat/alpha"), text)).unwrap();
        assert_eq!(ledger.read().unwrap().entries[0].text, text);
    }

    #[test]
    fn an_evidence_string_containing_a_fence_line_still_round_trips() {
        // TOML serializes a string with newlines as a multi-line string whose
        // lines land verbatim inside the frontmatter — possibly a bare `+++`.
        // The closing fence is therefore the first `+++` line whose block
        // parses as TOML, not the first `+++` line outright; this is the test
        // that breaks if that rule regresses to a plain split.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let sneaky = Entry {
            evidence: vec!["quoted from the review:\n+++\ndo not merge".to_owned()],
            ..entry(Some("feat/alpha"), "promised a follow-up")
        };
        ledger.append(&sneaky).unwrap();
        assert_eq!(ledger.read().unwrap().entries[0], sneaky);
    }

    #[test]
    fn a_file_that_is_not_an_entry_is_reported_by_name() {
        // A ledger the tool cannot read must not read as a ledger with nothing
        // in it: that is the silent-empty failure this whole record exists to
        // prevent. One bad file fails the read, and the error names the file.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");
        Ledger::at(path.clone())
            .append(&entry(Some("feat/alpha"), "fine"))
            .unwrap();
        std::fs::write(
            path.join("20990101T000000.000000000Z-dead.md"),
            "not a ledger entry at all\n",
        )
        .unwrap();

        let error = Ledger::at(path).read().unwrap_err();
        assert!(
            matches!(
                &error,
                LedgerError::Parse { path, .. }
                    if path.ends_with("20990101T000000.000000000Z-dead.md")
            ),
            "was: {error}"
        );
    }

    #[test]
    fn an_unreadable_timestamp_in_a_file_is_reported_rather_than_rendered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("20260815T221403.000000000Z-0000.md"),
            "+++\nts = \"last tuesday\"\nowner = \"x\"\nkind = \"note\"\n+++\na\n",
        )
        .unwrap();

        let error = Ledger::at(path).read().unwrap_err();
        assert!(
            matches!(&error, LedgerError::Timestamp { ts, .. } if ts == "last tuesday"),
            "was: {error}"
        );
    }

    #[test]
    fn a_statement_whose_value_its_kind_cannot_hold_states_nothing_and_is_named() {
        // A peer's or a hand's entry with a value its kind cannot hold reads,
        // stating nothing, and the read names it: failing the read would make
        // the fork unreadable on every machine for good, since a committed
        // entry is never rewritten. `superseded` and `fork-only` hold prose,
        // so any text is theirs.
        for (kind, value) in [
            ("pull", "12a"),
            ("pull", ""),
            ("pull", "-3"),
            ("depends", "acme/demo#7,acme/demo"),
            ("depends", "acme/demo#seven"),
            ("depends", "acme/demo#7,,sibling#49"),
            ("depends", ""),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a-repo");
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(
                path.join("20260815T221403.000000000Z-0000.md"),
                format!(
                    "+++\nstatement = {{ kind = \"{kind}\", value = \"{value}\" }}\n\
                     ts = \"2026-08-15T22:14:03Z\"\nowner = \"x\"\nsubject = \"feat/alpha\"\n\
                     kind = \"event\"\n+++\nstated\n"
                ),
            )
            .unwrap();

            let read = Ledger::at(path).read().unwrap();
            assert_eq!(read.entries.len(), 1, "{kind} = {value:?}");
            assert_eq!(read.entries[0].statement, None, "{kind} = {value:?}");
            assert!(
                matches!(
                    read.problems.as_slice(),
                    [problem] if problem.contains("20260815T221403.000000000Z-0000.md")
                        && problem.contains(kind)
                ),
                "{kind} = {value:?}: {:?}",
                read.problems
            );
        }
    }

    #[test]
    fn every_statement_value_knives_writes_reads_back() {
        for (kind, value) in [
            ("pull", "1234"),
            ("depends", "acme/demo#7,sibling#49"),
            ("superseded", "feat/alpha-v2"),
            ("superseded", "main@upstream"),
            ("fork-only", "stated with `knives track --fork-only`"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a-repo");
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(
                path.join("20260815T221403.000000000Z-0000.md"),
                format!(
                    "+++\nstatement = {{ kind = \"{kind}\", value = \"{value}\" }}\n\
                     ts = \"2026-08-15T22:14:03Z\"\nowner = \"x\"\nsubject = \"feat/alpha\"\n\
                     kind = \"event\"\n+++\nstated\n"
                ),
            )
            .unwrap();
            let read = Ledger::at(path).read().map(|read| read.entries);
            assert!(read.is_ok(), "{kind} = {value:?}: {read:?}");
        }
    }

    /// An entry file under `dir` stating `statement`, an inline table's body.
    fn stating(dir: &Path, name: &str, ts: &str, statement: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(name),
            format!(
                "+++\nstatement = {{ {statement} }}\nts = \"{ts}\"\nowner = \"x\"\n\
                 subject = \"feat/alpha\"\nkind = \"event\"\n+++\nstated\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn a_statement_kind_a_newer_knives_writes_reads_and_states_nothing_here() {
        // Given: a valid pull statement, and a newer one of a kind this
        // knives does not know, as a peer running a newer knives would send.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");
        stating(
            &path,
            "20260815T221403.000000000Z-0000.md",
            "2026-08-15T22:14:03Z",
            "kind = \"pull\", value = \"1234\"",
        );
        stating(
            &path,
            "20260815T221500.000000000Z-0000.md",
            "2026-08-15T22:15:00Z",
            "kind = \"blocks\", value = \"anything at all\"",
        );

        // Then: the ledger reads, the unknown kind leaves the pull live, and
        // the read names the file whose statement it could not read.
        let read = Ledger::at(path).read().unwrap();
        assert_eq!(read.entries.len(), 2);
        let live = crate::statement::Statements::from_entries(&read.entries);
        assert_eq!(live.pull("feat/alpha"), Some(1234));
        assert!(
            matches!(
                read.problems.as_slice(),
                [problem] if problem.contains("20260815T221500.000000000Z-0000.md")
            ),
            "{:?}",
            read.problems
        );
    }

    #[test]
    fn a_misspelt_statement_field_states_nothing_and_is_named_rather_than_read_as_a_forget() {
        // Given: a valid pull statement, then a newer one whose `value` is
        // misspelt: read as a statement with no value, it would be a forget
        // and win.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");
        stating(
            &path,
            "20260815T221403.000000000Z-0000.md",
            "2026-08-15T22:14:03Z",
            "kind = \"pull\", value = \"1234\"",
        );
        stating(
            &path,
            "20260815T221500.000000000Z-0000.md",
            "2026-08-15T22:15:00Z",
            "kind = \"pull\", vaule = \"99\"",
        );

        // Then: the misspelt statement states nothing, so the earlier pull
        // stays live, and the read names the file and the field.
        let read = Ledger::at(path).read().unwrap();
        let live = crate::statement::Statements::from_entries(&read.entries);
        assert_eq!(live.pull("feat/alpha"), Some(1234));
        assert!(
            matches!(
                read.problems.as_slice(),
                [problem] if problem.contains("20260815T221500.000000000Z-0000.md")
                    && problem.contains("vaule")
            ),
            "{:?}",
            read.problems
        );
    }

    #[test]
    fn an_entry_of_a_kind_a_newer_knives_writes_is_left_out_and_named() {
        // Given: a note, and an entry of a kind this knives does not know.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");
        let ledger = Ledger::at(path.clone());
        ledger.append(&entry(Some("feat/alpha"), "a note")).unwrap();
        std::fs::write(
            path.join("20990101T000000.000000000Z-0000.md"),
            "+++\nts = \"2099-01-01T00:00:00Z\"\nowner = \"x\"\nkind = \"decision\"\n+++\ndecided\n",
        )
        .unwrap();

        // Then: the read gives the note alone, and names the other file.
        let read = ledger.read().unwrap();
        assert_eq!(read.entries.len(), 1);
        assert_eq!(read.entries[0].text, "a note");
        assert!(
            matches!(
                read.problems.as_slice(),
                [problem] if problem.contains("20990101T000000.000000000Z-0000.md")
            ),
            "{:?}",
            read.problems
        );
    }

    #[test]
    fn an_entry_or_statement_of_an_unknown_kind_cannot_be_written() {
        // Either would state nothing on every machine that reads it.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let unknown_entry = Entry {
            kind: Kind::Unknown,
            ..entry(Some("feat/alpha"), "a")
        };
        let unknown_statement = Entry {
            statement: Some(Statement {
                kind: crate::statement::StatementKind::Unknown,
                value: Some("x".to_owned()),
            }),
            ..entry(Some("feat/alpha"), "a")
        };
        for bad in [unknown_entry, unknown_statement] {
            let error = ledger.append(&bad).unwrap_err();
            assert!(matches!(&error, LedgerError::Parse { .. }), "was: {error}");
        }
        assert!(!ledger.path().exists());
    }

    #[test]
    fn an_entry_with_an_unreadable_timestamp_cannot_be_written() {
        // The filename stamp derives from `ts`, so a timestamp nothing can
        // order is refused at the write rather than discovered at some later
        // read of the whole directory.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let bad = Entry {
            ts: "last tuesday".to_owned(),
            ..entry(Some("feat/alpha"), "a")
        };
        let error = ledger.append(&bad).unwrap_err();
        assert!(
            matches!(&error, LedgerError::Timestamp { ts, .. } if ts == "last tuesday"),
            "was: {error}"
        );
    }

    #[test]
    fn a_forks_ledger_is_its_upstream_directory_beside_the_state_file() {
        let _lock = crate::config::test_support::environment_lock();
        let environment =
            crate::config::test_support::EnvironmentGuard::capture(&["KNIVES_CONFIG_HOME"]);
        environment.set("KNIVES_CONFIG_HOME", "/tmp/knives-home");
        let entry = crate::config::RepoEntry::new(
            "https://forge.invalid/Acme/Tool.git",
            "https://forge.invalid/ours/tool.git",
        );
        assert_eq!(
            default_ledger_path(&entry.upstream_name("t")),
            std::path::PathBuf::from("/tmp/knives-home/ledger/acme/tool")
        );
    }

    #[test]
    fn a_file_without_the_md_extension_is_not_an_entry() {
        // An editor's or a sync tool's droppings beside the entries are not
        // entries and not a reason to refuse the whole record.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");
        Ledger::at(path.clone())
            .append(&entry(Some("feat/alpha"), "fine"))
            .unwrap();
        std::fs::write(path.join(".20990101.md.swp"), "junk").unwrap();

        let read = Ledger::at(path).read().unwrap().entries;
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].text, "fine");
    }

    #[test]
    fn a_leftover_temporary_file_is_not_an_entry() {
        // Atomic appends leave only final markdown files behind, but a crash can
        // leave the temporary file: it must not poison the ledger read.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");
        let ledger = Ledger::at(path.clone());
        ledger.append(&entry(Some("feat/alpha"), "fine")).unwrap();
        let _temporary = tempfile::NamedTempFile::new_in(path).unwrap();

        let read = ledger.read().unwrap().entries;
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].text, "fine");
    }

    #[test]
    fn a_symlink_named_like_an_entry_is_not_an_entry() {
        // A sweep commits only regular files, so an entry read through a link
        // would be one this machine reads and no other machine ever gets.
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = Ledger::at(dir.path().join("elsewhere"));
        let linked = elsewhere
            .append(&entry(Some("feat/alpha"), "linked"))
            .unwrap();
        let path = dir.path().join("a-repo");
        let ledger = Ledger::at(path.clone());
        ledger.append(&entry(Some("feat/alpha"), "fine")).unwrap();
        std::os::unix::fs::symlink(&linked, path.join("20990101T000000.000000000Z-0000.md"))
            .unwrap();

        let read = ledger.read().unwrap().entries;
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].text, "fine");
    }

    #[test]
    fn a_markdown_file_not_named_as_knives_names_an_entry_is_named_and_not_read() {
        // Given: an entry, and two Markdown files beside it no knives wrote:
        // one a hand might add, one whose name holds a control sequence.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");
        let ledger = Ledger::at(path.clone());
        ledger.append(&entry(Some("feat/alpha"), "fine")).unwrap();
        let readable =
            "+++\nts = \"2026-08-15T22:14:03Z\"\nowner = \"x\"\nkind = \"note\"\n+++\nstray\n";
        std::fs::write(path.join("notes.md"), readable).unwrap();
        std::fs::write(
            path.join("20990101T000000.000000000Z-\u{1b}[2J.md"),
            readable,
        )
        .unwrap();

        // Then: the read gives the entry alone, and names each other file,
        // with no control character left in what it says.
        let read = ledger.read().unwrap();
        assert_eq!(read.entries.len(), 1, "{:?}", read.entries);
        assert_eq!(read.entries[0].text, "fine");
        assert_eq!(read.problems.len(), 2, "{:?}", read.problems);
        assert!(
            read.problems
                .iter()
                .any(|problem| problem.contains("notes.md")),
            "{:?}",
            read.problems
        );
        assert!(
            read.problems
                .iter()
                .all(|problem| !problem.chars().any(|c| c.is_ascii_control())),
            "{:?}",
            read.problems
        );
    }

    #[test]
    fn an_entry_file_name_is_exactly_what_a_write_names_one() {
        let written = entry_file_name("2026-08-15T22:14:03.000000001Z".parse().unwrap());
        assert!(is_entry_file_name(&written), "{written}");
        for name in [
            "20260815T221403.000000000Z-0000.md",
            "20990101T000000.999999999Z-af09.md",
        ] {
            assert!(is_entry_file_name(name), "{name}");
        }
        for name in [
            "notes.md",
            "20260815T221403.000000000Z-ABCD.md",
            "20260815T221403.000000000Z-000.md",
            "20260815T221403.000000000Z-00000.md",
            "20260815T221403.00000000Z-0000.md",
            "20260815X221403.000000000Z-0000.md",
            "20260815T221403.000000000Z-0000.MD",
            "20260815T221403.000000000Z-0000.md.swp",
            "2026081\u{1b}T221403.000000000Z-0000.md",
            "20260815T221403.000000000Z-\u{1b}[2J.md",
            "",
        ] {
            assert!(!is_entry_file_name(name), "{name:?}");
        }
    }

    #[test]
    fn filenames_carry_the_stamp_so_lexicographic_order_is_chronological() {
        // `entries` sorts by name and nothing else; the fixed-width stamp is
        // the property that makes that sort a chronology. A second boundary is
        // the trap: 22:14:04 with no subsecond digits must still sort after
        // 22:14:03.999999999, so the stamp always carries nine digits.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        ledger
            .append(&entry_at(
                "2026-08-15T22:14:03.999999999Z",
                Some("feat/alpha"),
                "earlier",
            ))
            .unwrap();
        ledger
            .append(&entry_at(
                "2026-08-15T22:14:04Z",
                Some("feat/alpha"),
                "later",
            ))
            .unwrap();

        let read = ledger.read().unwrap().entries;
        assert_eq!(read[0].text, "earlier");
        assert_eq!(read[1].text, "later");

        let mut names: Vec<String> = std::fs::read_dir(ledger.path())
            .unwrap()
            .map(|dirent| dirent.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert!(
            names[0].starts_with("20260815T221403.999999999Z-"),
            "was: {}",
            names[0]
        );
        assert!(
            names[1].starts_with("20260815T221404.000000000Z-"),
            "was: {}",
            names[1]
        );
        assert_eq!(
            Path::new(&names[0]).extension(),
            Some(OsStr::new("md")),
            "was: {}",
            names[0]
        );
    }

    #[test]
    fn persisting_over_an_existing_entry_is_a_collision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing.md");
        std::fs::write(&path, "already here").unwrap();
        let temporary = tempfile::NamedTempFile::new_in(dir.path()).unwrap();

        let error = persist_entry(temporary, path.clone()).unwrap_err();
        assert!(
            matches!(&error, LedgerError::Collision { path: actual } if actual.as_path() == path.as_path()),
            "was: {error}"
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), "already here");
    }

    #[test]
    fn concurrent_writers_produce_distinct_files_that_all_parse() {
        // JSONL needed a lockfile so two agents could not interleave one shared
        // file. A file per entry needs none: `create_new` either wins a fresh
        // name or errors, so the assertions left worth making are that nothing
        // is lost, nothing collides and everything parses when several agents
        // notch at once — the ordinary case on a machine running many.
        const WRITERS: usize = 4;
        const EACH: usize = 25;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-repo");

        std::thread::scope(|scope| {
            for writer in 0..WRITERS {
                let path = path.clone();
                let _ = scope.spawn(move || {
                    let ledger = Ledger::at(path);
                    for index in 0..EACH {
                        // Real writers draw from the monotonic scribe clock; these
                        // do too, so stamps are process-unique and a collision cannot happen.
                        let mut record = entry(Some("feat/alpha"), &format!("{writer}:{index}"));
                        record.ts = monotonic_after(None).to_string();
                        ledger.append(&record).unwrap();
                    }
                });
            }
        });

        let files = std::fs::read_dir(&path).unwrap().count();
        assert_eq!(files, WRITERS * EACH, "every append is its own file");
        let entries = Ledger::at(path).read().unwrap().entries;
        assert_eq!(entries.len(), WRITERS * EACH, "every file parses");
        for writer in 0..WRITERS {
            for index in 0..EACH {
                let wanted = format!("{writer}:{index}");
                assert!(
                    entries.iter().any(|entry| entry.text == wanted),
                    "missing: {wanted}"
                );
            }
        }
    }
    fn stamped(subject: Option<&str>, pr: Option<u64>, text: &str) -> Entry {
        Entry {
            pr,
            ..entry(subject, text)
        }
    }

    #[test]
    fn a_subject_filter_keeps_only_that_refs_chronology() {
        let entries = vec![
            stamped(Some("feat/alpha"), None, "one"),
            stamped(Some("feat/beta"), None, "two"),
            stamped(Some("feat/alpha"), None, "three"),
            stamped(None, None, "repo-level"),
        ];
        let (selected, matched) = select(
            &entries,
            &Filter {
                subject: Some("feat/alpha"),
                ..Filter::default()
            },
        );
        assert_eq!(matched, 2);
        let texts: Vec<&str> = selected.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["one", "three"], "oldest first, nothing else");
    }

    #[test]
    fn a_release_ref_is_a_subject_like_any_branch() {
        // Releases are first-class subjects: the audit of what a cut contained is
        // filed under the cut's own name.
        let entries = vec![stamped(
            Some("release/2026-08-15"),
            None,
            "cut with 3 parents",
        )];
        let (selected, _) = select(
            &entries,
            &Filter {
                subject: Some("release/2026-08-15"),
                ..Filter::default()
            },
        );
        assert_eq!(selected.len(), 1);
    }

    #[test]
    fn a_pull_request_filter_reads_the_stamped_field_only() {
        let entries = vec![
            stamped(Some("feat/alpha"), Some(1157), "one"),
            stamped(Some("feat/alpha"), None, "mentions #1157 in its text only"),
        ];
        let (selected, matched) = select(
            &entries,
            &Filter {
                pr: Some(1157),
                ..Filter::default()
            },
        );
        assert_eq!(matched, 1);
        assert_eq!(selected[0].text, "one");
    }

    #[test]
    fn a_limit_keeps_the_newest_and_reports_how_many_it_did_not_show() {
        // A window that silently drops the older half is how a reader concludes a
        // branch has no history.
        let entries: Vec<Entry> = (0..25)
            .map(|index| stamped(Some("feat/alpha"), None, &format!("entry {index}")))
            .collect();
        let (selected, matched) = select(
            &entries,
            &Filter {
                limit: Some(20),
                ..Filter::default()
            },
        );
        assert_eq!(matched, 25);
        assert_eq!(selected.len(), 20);
        assert_eq!(selected[0].text, "entry 5");
        assert_eq!(selected[19].text, "entry 24");
    }

    #[test]
    fn the_newest_entry_for_a_subject_is_the_last_one_given() {
        // Last in the order given, which on disk is stamp order: the helper
        // itself never reorders, so a hand-built slice keeps its own order.
        let entries = vec![
            Entry {
                ts: "2026-08-15T23:00:00Z".to_owned(),
                ..stamped(Some("feat/alpha"), None, "given first, clock ahead")
            },
            Entry {
                ts: "2026-08-15T22:00:00Z".to_owned(),
                ..stamped(Some("feat/alpha"), None, "given second, clock behind")
            },
            stamped(Some("feat/beta"), None, "another branch"),
        ];
        assert_eq!(
            newest_for(&entries, "feat/alpha").map(|e| e.text.as_str()),
            Some("given second, clock behind")
        );
        assert_eq!(newest_for(&entries, "feat/never-notched"), None);
    }

    #[test]
    fn an_age_is_the_shortest_form_that_is_still_true() {
        let now: jiff::Timestamp = "2026-08-15T12:00:00Z".parse().unwrap();
        assert_eq!(age("2026-08-15T11:59:31Z", now).as_deref(), Some("now"));
        assert_eq!(age("2026-08-15T11:48:00Z", now).as_deref(), Some("12m"));
        assert_eq!(age("2026-08-15T08:00:00Z", now).as_deref(), Some("4h"));
        assert_eq!(age("2026-08-12T12:00:00Z", now).as_deref(), Some("3d"));
        // A clock that ran backwards is not a negative age.
        assert_eq!(age("2026-08-15T12:00:30Z", now).as_deref(), Some("now"));
        // Only reachable for an entry assembled by hand: `entries` rejects these.
        assert_eq!(age("last tuesday", now), None);
    }

    #[test]
    fn a_sentence_says_an_age_under_a_minute_as_just_now_and_never_now_ago() {
        let now: jiff::Timestamp = "2026-08-15T12:00:00Z".parse().unwrap();
        assert_eq!(
            ago("2026-08-15T11:59:31Z", now).as_deref(),
            Some("just now")
        );
        assert_eq!(ago("2026-08-15T11:59:00Z", now).as_deref(), Some("1m ago"));
        assert_eq!(ago("2026-08-15T11:48:00Z", now).as_deref(), Some("12m ago"));
        assert_eq!(ago("2026-08-15T08:00:00Z", now).as_deref(), Some("4h ago"));
        assert_eq!(ago("2026-08-12T12:00:00Z", now).as_deref(), Some("3d ago"));
        // A clock that ran backwards is not a negative age.
        assert_eq!(
            ago("2026-08-15T12:00:30Z", now).as_deref(),
            Some("just now")
        );
        assert_eq!(ago("last tuesday", now), None);
    }

    #[test]
    fn every_control_character_is_escaped_and_only_a_body_keeps_its_line_feeds() {
        // A C1 control is a control character a terminal reading UTF-8 as
        // ISO 2022 acts on: U+009B is CSI and U+009D is OSC, so an escaper
        // that asked only `is_ascii_control` let an introducer through.
        assert_eq!(
            inline_human_text("a\u{1b}[2Jb\u{7f}c\u{9b}31md\u{9d}0;xe\u{85}f"),
            "a\u{fffd}[2Jb\u{fffd}c\u{fffd}31md\u{fffd}0;xe\u{fffd}f"
        );
        // The line feed a caller indents by survives in a body and nowhere
        // else; every other control, C1 included, goes either way.
        assert_eq!(inline_human_text("one\ntwo"), "one\u{fffd}two");
        assert_eq!(body_human_text("one\ntwo\u{9b}0m"), "one\ntwo\u{fffd}0m");
        assert_eq!(body_human_text("one\rtwo"), "one\u{fffd}two");
        // A problem joins its lines, so a line feed never reads as U+FFFD,
        // and what it joins is escaped the same way.
        assert_eq!(
            problem_human_text("fatal: a\u{9b}31m\nhint: b"),
            "fatal: a\u{fffd}31m; hint: b"
        );
        // Text with no control character is handed back as it is.
        assert_eq!(inline_human_text("plain — text"), "plain — text");
    }

    #[test]
    fn stamps_drawn_back_to_back_strictly_advance() {
        // A tight loop outpaces the clock's real granularity somewhere; the
        // bump keeps every stamp strictly later than the one before anyway.
        let mut previous = monotonic_after(None);
        for _ in 0..1000 {
            let next = monotonic_after(None);
            assert!(next > previous, "stamps must advance: {next} <= {previous}");
            previous = next;
        }
    }

    #[test]
    fn a_stamp_is_later_than_the_statement_it_replaces_whatever_the_clock_says() {
        // Given: this clock, and a live statement stamped five minutes past
        // it, as a machine whose clock runs ahead stamps one.
        let now: jiff::Timestamp = "2026-10-11T12:00:00Z".parse().unwrap();
        let ahead = now + jiff::SignedDuration::from_mins(5);

        // When / Then: what replaces it is stamped one nanosecond after it,
        // and what replaces a statement from the past is stamped now.
        assert_eq!(
            stamp_after(now, Some(ahead)),
            ahead + jiff::SignedDuration::from_nanos(1)
        );
        assert_eq!(stamp_after(now, Some(jiff::Timestamp::UNIX_EPOCH)), now);
        assert_eq!(stamp_after(now, None), now);
    }

    #[test]
    fn entries_written_back_to_back_read_back_in_write_order() {
        let _lock = crate::config::test_support::environment_lock();
        // One hundred writes as fast as the machine can make them: equal
        // wall-clock stamps would hand the order to the random suffix, and the
        // monotonic bump is what forbids equal stamps within a process.
        let dir = tempfile::tempdir().unwrap();
        let scribe = scribe(dir.path());
        for index in 0..100 {
            scribe
                .event(Some("feat/alpha"), format!("entry {index}"), None)
                .unwrap();
        }
        let texts: Vec<String> = scribe
            .ledger
            .read()
            .unwrap()
            .entries
            .into_iter()
            .map(|entry| entry.text)
            .collect();
        let wanted: Vec<String> = (0..100).map(|index| format!("entry {index}")).collect();
        assert_eq!(texts, wanted);
    }

    /// A scribe for a checkout that is no repository; its writes run git for the writer's email.
    fn scribe(dir: &std::path::Path) -> Scribe {
        Scribe::new(
            Ledger::at(dir.join("ledger").join("a-repo")),
            UpstreamName::new("a-repo"),
            dir.join("not-a-repository"),
            "ses_fff688".to_owned(),
        )
    }

    #[test]
    fn an_event_stamps_the_fields_no_caller_supplies() {
        let _lock = crate::config::test_support::environment_lock();
        let dir = tempfile::tempdir().unwrap();
        let scribe = scribe(dir.path());

        let written = scribe
            .event(
                Some("feat/alpha"),
                "claimed: fixing the parser".to_owned(),
                Some(4545),
            )
            .unwrap();

        assert_eq!(written.kind, Kind::Event);
        assert_eq!(written.owner, "ses_fff688");
        assert_eq!(written.subject.as_deref(), Some("feat/alpha"));
        assert_eq!(written.pr, Some(4545));
        assert!(
            written.ts.parse::<jiff::Timestamp>().is_ok(),
            "was: {}",
            written.ts
        );
        // And: it is on disk, not just returned.
        assert_eq!(scribe.ledger.read().unwrap().entries, vec![written]);
    }

    /// A `depends` statement of `value` about `feat/alpha`, as a draft.
    fn depends_draft(value: Option<&str>) -> Draft<'static> {
        Draft {
            statement: Some(Stated {
                statement: Statement {
                    kind: crate::statement::StatementKind::Depends,
                    value: value.map(str::to_owned),
                },
                replaces: None,
            }),
            ..Draft::event(Some("feat/alpha"), "depends".to_owned(), None)
        }
    }

    #[test]
    fn entries_recorded_in_order_are_stamped_in_that_order() {
        let _lock = crate::config::test_support::environment_lock();
        let dir = tempfile::tempdir().unwrap();
        let scribe = scribe(dir.path());

        let written = scribe
            .record_in_order(&[depends_draft(None), depends_draft(Some("a-repo#2"))])
            .unwrap();

        let stamps: Vec<jiff::Timestamp> = written
            .iter()
            .map(|entry| entry.ts.parse().unwrap())
            .collect();
        assert!(stamps[0] < stamps[1], "{stamps:?}");
        assert_eq!(scribe.ledger.read().unwrap().entries, written);
        assert_eq!(
            crate::statement::Statements::from_entries(&written).depends("feat/alpha"),
            ["a-repo#2"]
        );
    }

    #[test]
    fn a_write_that_fails_in_an_ordered_record_leaves_the_later_entries_alone() {
        let _lock = crate::config::test_support::environment_lock();
        // Given: a forget the ledger refuses to write, as a full disk or a
        // killed run would leave it unwritten, followed by the list it leaves.
        let dir = tempfile::tempdir().unwrap();
        let scribe = scribe(dir.path());
        let refused = Draft {
            statement: Some(Stated {
                statement: Statement {
                    kind: crate::statement::StatementKind::Unknown,
                    value: None,
                },
                replaces: None,
            }),
            ..Draft::event(Some("feat/alpha"), "refused".to_owned(), None)
        };

        // When: both are recorded in order.
        let recorded = scribe.record_in_order(&[refused, depends_draft(Some("a-repo#2"))]);

        // Then: the record fails, and only the later entry is on disk: never
        // a forget without the list after it.
        assert!(recorded.is_err());
        let texts: Vec<String> = scribe
            .ledger
            .read()
            .unwrap()
            .entries
            .into_iter()
            .map(|entry| entry.text)
            .collect();
        assert_eq!(texts, ["depends"]);
    }

    #[test]
    fn an_entry_carries_the_writers_git_email_and_none_when_git_has_none() {
        let _lock = crate::config::test_support::environment_lock();
        // Given: a checkout whose own config names its committer.
        let dir = tempfile::tempdir().unwrap();
        let checkout = dir.path().join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        for args in [
            &["init", "--quiet"][..],
            &["config", "user.email", "writer@example.test"][..],
        ] {
            let status = crate::bind::git(&checkout).args(args).status().unwrap();
            assert!(status.success(), "git {args:?}");
        }
        let scribe = Scribe::new(
            Ledger::at(dir.path().join("ledger").join("a-repo")),
            UpstreamName::new("a-repo"),
            checkout,
            "ses_fff688".to_owned(),
        );

        // When: it writes an entry.
        let written = scribe.event(None, "noted".to_owned(), None).unwrap();

        // Then: the entry carries that address, on disk as in the report.
        assert_eq!(written.email.as_deref(), Some("writer@example.test"));
        let text = std::fs::read_to_string(only_file(scribe.ledger.path())).unwrap();
        assert!(
            text.contains("email = \"writer@example.test\""),
            "was: {text}"
        );
        assert_eq!(scribe.ledger.read().unwrap().entries, vec![written]);

        // And: an entry with no address writes no email field, and reads
        // back as none, as every entry written before the field does.
        let plain_dir = tempfile::tempdir().unwrap();
        let plain = Ledger::at(plain_dir.path().join("a-repo"));
        let bare = entry(None, "no address");
        plain.append(&bare).unwrap();
        let text = std::fs::read_to_string(only_file(plain.path())).unwrap();
        assert!(!text.contains("email"), "was: {text}");
        assert_eq!(plain.read().unwrap().entries, vec![bare]);
    }

    #[test]
    fn an_anchor_is_omitted_when_the_subject_does_not_resolve() {
        let _lock = crate::config::test_support::environment_lock();
        // A branch deleted since, a reaped release ref, or a path that is not a
        // repository. None of them invalidates the entry, so none of them may
        // fail the write.
        let dir = tempfile::tempdir().unwrap();
        let written = scribe(dir.path())
            .event(Some("feat/long-gone"), "claim released".to_owned(), None)
            .unwrap();
        assert_eq!(written.anchor, None);
    }

    #[test]
    fn a_note_carries_its_evidence_and_a_repo_level_entry_has_no_subject() {
        let _lock = crate::config::test_support::environment_lock();
        let dir = tempfile::tempdir().unwrap();
        let written = scribe(dir.path())
            .record(&Draft {
                kind: Kind::Note,
                evidence: vec!["06d778b9".to_owned(), "a-repo#1157".to_owned()],
                ..Draft::event(None, "the release remote is out of date".to_owned(), None)
            })
            .unwrap();

        assert_eq!(written.kind, Kind::Note);
        assert_eq!(written.subject, None);
        assert_eq!(written.evidence, ["06d778b9", "a-repo#1157"]);
    }

    #[test]
    fn an_append_that_cannot_be_written_is_an_error_rather_than_a_shrug() {
        let _lock = crate::config::test_support::environment_lock();
        // A ledger append failure fails its command loudly: the ledger and the
        // state file live in one config home, and a write that can fail one
        // can fail the other. Here a stray file squats on the directory name.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger").join("a-repo");
        std::fs::create_dir_all(dir.path().join("ledger")).unwrap();
        std::fs::write(&path, "a file where the ledger directory should be").unwrap();
        let blocked = Scribe::new(
            Ledger::at(path),
            UpstreamName::new("a-repo"),
            dir.path().to_owned(),
            "ses_fff688".to_owned(),
        )
        .event(Some("feat/alpha"), "claimed".to_owned(), None);
        assert!(
            matches!(blocked, Err(LedgerError::Write { .. })),
            "was: {blocked:?}"
        );
    }

    #[test]
    fn a_disposition_round_trips_and_an_entry_without_one_stays_clean() {
        // Removing the frontmatter mirror would lose a ruling on disk; emitting
        // None would turn ordinary notes into an invented disposition field.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let disposition = Entry {
            disposition: Some("ruled-out".to_owned()),
            ..entry(Some("feat/alpha"), "split into a plugin")
        };
        ledger.append(&disposition).unwrap();
        assert_eq!(ledger.read().unwrap().entries, vec![disposition]);

        let plain_dir = tempfile::tempdir().unwrap();
        let plain = Ledger::at(plain_dir.path().join("a-repo"));
        plain
            .append(&entry(Some("feat/beta"), "still investigating"))
            .unwrap();
        let text = std::fs::read_to_string(only_file(plain.path())).unwrap();
        assert!(!text.contains("disposition"), "was: {text}");
    }

    #[test]
    fn a_statement_round_trips_as_an_inline_table_and_an_entry_without_one_stays_clean() {
        // The statement is one machine-readable line in the file, and a forget
        // (no value) must come back as a forget rather than as no statement.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let stated = Entry {
            kind: Kind::Event,
            statement: Some(Statement {
                kind: crate::statement::StatementKind::Pull,
                value: Some("1234".to_owned()),
            }),
            ..entry(Some("feat/alpha"), "stated as #1234")
        };
        ledger.append(&stated).unwrap();
        assert_eq!(ledger.read().unwrap().entries, vec![stated]);
        let text = std::fs::read_to_string(only_file(ledger.path())).unwrap();
        assert!(
            text.contains("\nstatement = { kind = \"pull\", value = \"1234\" }\n"),
            "was: {text}"
        );

        let forget_dir = tempfile::tempdir().unwrap();
        let forget_ledger = Ledger::at(forget_dir.path().join("a-repo"));
        let forget = Entry {
            kind: Kind::Event,
            statement: Some(Statement {
                kind: crate::statement::StatementKind::Pull,
                value: None,
            }),
            ..entry(Some("feat/alpha"), "pull request statement forgotten")
        };
        forget_ledger.append(&forget).unwrap();
        assert_eq!(forget_ledger.read().unwrap().entries, vec![forget]);
        let text = std::fs::read_to_string(only_file(forget_ledger.path())).unwrap();
        assert!(
            text.contains("\nstatement = { kind = \"pull\" }\n"),
            "was: {text}"
        );

        // And: beside a field toml writes as a section, the statement still
        // reads back as the entry's own rather than as part of the section.
        let sectioned_dir = tempfile::tempdir().unwrap();
        let sectioned_ledger = Ledger::at(sectioned_dir.path().join("a-repo"));
        let sectioned = Entry {
            kind: Kind::Event,
            statement: Some(Statement {
                kind: crate::statement::StatementKind::Superseded,
                value: Some("feat/alpha-v2".to_owned()),
            }),
            parents: vec![RecordedParent {
                commit: "a".repeat(40),
                branches: vec!["feat/alpha".to_owned()],
            }],
            ..entry(Some("feat/alpha"), "superseded by feat/alpha-v2")
        };
        sectioned_ledger.append(&sectioned).unwrap();
        assert_eq!(sectioned_ledger.read().unwrap().entries, vec![sectioned]);

        let plain_dir = tempfile::tempdir().unwrap();
        let plain = Ledger::at(plain_dir.path().join("a-repo"));
        plain
            .append(&entry(Some("feat/beta"), "still investigating"))
            .unwrap();
        let text = std::fs::read_to_string(only_file(plain.path())).unwrap();
        assert!(!text.contains("statement"), "was: {text}");
    }

    #[test]
    fn a_recorded_parent_set_round_trips_with_every_branch_name() {
        // The parent set is the one record of which branch a released parent
        // was that survives the bookmark moving; a file that kept the commit
        // but lost a name would let `include` carry that branch twice.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let cut = Entry {
            kind: Kind::Event,
            parents: vec![
                RecordedParent {
                    commit: "a".repeat(40),
                    branches: vec!["anchor/alpha".to_owned(), "feat/alpha".to_owned()],
                },
                RecordedParent {
                    commit: "b".repeat(40),
                    branches: Vec::new(),
                },
            ],
            ..entry(Some("release/2026-08-04"), "cut release/2026-08-04")
        };
        ledger.append(&cut).unwrap();
        assert_eq!(ledger.read().unwrap().entries, vec![cut]);

        let plain_dir = tempfile::tempdir().unwrap();
        let plain = Ledger::at(plain_dir.path().join("a-repo"));
        plain
            .append(&entry(Some("feat/beta"), "still investigating"))
            .unwrap();
        let text = std::fs::read_to_string(only_file(plain.path())).unwrap();
        assert!(!text.contains("parents"), "was: {text}");
    }

    #[test]
    fn a_claim_change_round_trips_through_every_field_it_names() {
        // Seven fields on three hand-written mirrors: one dropped from any of
        // them reads back as nothing, and the ledger would say a branch
        // changed hands without saying whose it was.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let taken = Entry {
            kind: Kind::Event,
            claim_change: Some(ClaimChange::Taken.as_str().to_owned()),
            claim_change_why: Some("rescue stalled work".to_owned()),
            previous_owner: Some("ses_older".to_owned()),
            previous_kind: Some("harness-session".to_owned()),
            previous_started: Some("2026-08-14T09:00:00Z".to_owned()),
            previous_last_seen: Some("2026-08-15T21:00:00Z".to_owned()),
            previous_why: Some("port it".to_owned()),
            ..entry(Some("feat/alpha"), "seized from ses_older")
        };
        ledger.append(&taken).unwrap();

        let read = ledger.read().unwrap().entries;
        assert_eq!(read, vec![taken]);
        assert_eq!(read[0].claim_change(), Some(ClaimChange::Taken));
        // Flat keys, never a table: toml writes a nested value as a
        // `[section]`, and every key after it would land inside it.
        let text = std::fs::read_to_string(only_file(ledger.path())).unwrap();
        assert!(
            text.contains("\nprevious_owner = \"ses_older\"\n"),
            "was: {text}"
        );
        assert!(!text.contains('['), "was: {text}");

        let plain_dir = tempfile::tempdir().unwrap();
        let plain = Ledger::at(plain_dir.path().join("a-repo"));
        plain
            .append(&entry(Some("feat/beta"), "still investigating"))
            .unwrap();
        let plain_text = std::fs::read_to_string(only_file(plain.path())).unwrap();
        assert!(!plain_text.contains("claim_change"), "was: {plain_text}");
        assert!(!plain_text.contains("previous_"), "was: {plain_text}");
    }

    #[test]
    fn an_entry_written_without_the_claim_fields_reads_as_no_claim_change() {
        // Every entry written before this knives: it must read, and it must
        // not read as a change of holder nobody recorded.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        std::fs::create_dir_all(ledger.path()).unwrap();
        std::fs::write(
            ledger.path().join("20260815T221403.000000000Z-4f2a.md"),
            "+++\nts = \"2026-08-15T22:14:03Z\"\nowner = \"ses_fff688\"\n\
             subject = \"feat/alpha\"\nkind = \"event\"\n+++\nclaim released\n",
        )
        .unwrap();

        let read = ledger.read().unwrap().entries;
        assert_eq!(read.len(), 1, "was: {read:?}");
        assert_eq!(read[0].claim_change, None);
        assert_eq!(read[0].claim_change_why, None);
        assert_eq!(read[0].previous_owner, None);
        assert_eq!(read[0].previous_kind, None);
        assert_eq!(read[0].previous_started, None);
        assert_eq!(read[0].previous_last_seen, None);
        assert_eq!(read[0].previous_why, None);
        assert_eq!(read[0].claim_change(), None);
    }

    #[test]
    fn a_claim_change_word_this_knives_does_not_know_reads_as_no_change() {
        // A later knives may record a change this one has no word for. The
        // entry stays readable, keeps the word for whoever does know it, and
        // answers no change here rather than the nearest one it does know.
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(dir.path().join("a-repo"));
        let later = Entry {
            kind: Kind::Event,
            claim_change: Some("archived".to_owned()),
            ..entry(Some("feat/alpha"), "archived the claim")
        };
        ledger.append(&later).unwrap();

        let read = ledger.read().unwrap().entries;
        assert_eq!(read, vec![later]);
        assert_eq!(read[0].claim_change(), None);
    }

    #[test]
    fn filters_select_by_class() {
        // Class filtering must retain dispositions as notes while still letting a
        // discovery read isolate terminal rulings.
        let entries = vec![
            Entry {
                kind: Kind::Event,
                ..entry(Some("feat/alpha"), "synced")
            },
            entry(Some("feat/alpha"), "still investigating"),
            Entry {
                disposition: Some("ruled-out".to_owned()),
                ..entry(Some("feat/alpha"), "split into a plugin")
            },
        ];

        for (class, expected) in [
            (Some(EntryClass::Disposition), 1),
            (Some(EntryClass::Note), 2),
            (Some(EntryClass::Event), 1),
            (None, 3),
        ] {
            let (selected, _) = select(
                &entries,
                &Filter {
                    only: class,
                    ..Filter::default()
                },
            );
            assert_eq!(selected.len(), expected, "class: {class:?}");
        }
    }

    #[test]
    fn a_pr_subject_matches_the_pr_filter() {
        // Removing the #number subject fallback would strand cross-repository
        // rulings from the PR history that gives them their meaning.
        let entry = Entry {
            subject: Some("#4545".to_owned()),
            pr: None,
            ..entry(None, "split into a plugin")
        };
        let by_pr = select(
            std::slice::from_ref(&entry),
            &Filter {
                pr: Some(4545),
                ..Filter::default()
            },
        );
        let by_subject = select(
            std::slice::from_ref(&entry),
            &Filter {
                subject: Some("#4545"),
                ..Filter::default()
            },
        );

        assert_eq!(by_pr.1, 1);
        assert_eq!(by_subject.1, 1);
    }

    #[test]
    fn verify_flags_vanished_evidence_and_moved_anchors() {
        // Removing the membership check lets a vanished cited SHA look valid;
        // ignoring a changed subject tip lets an inherited conclusion look current.
        let entries = vec![
            Entry {
                evidence: vec!["aaaaaaaaaaaa".to_owned()],
                anchor: None,
                ..entry(Some("feat/present"), "still present")
            },
            Entry {
                ts: "2026-08-15T22:14:04Z".to_owned(),
                evidence: vec!["deadbeefdead".to_owned()],
                anchor: None,
                ..entry(Some("feat/missing"), "the cited change vanished")
            },
            Entry {
                ts: "2026-08-15T22:14:05Z".to_owned(),
                anchor: Some("bbbbbbbbbbbb".to_owned()),
                ..entry(Some("feat/moved"), "the branch changed")
            },
        ];
        let visible = BTreeSet::from([
            "aaaaaaaaaaaa9999".to_owned(),
            "bbbbbbbbbbbb9999".to_owned(),
            "cccccccccccc9999".to_owned(),
        ]);
        let tips = [(
            BookmarkRef::Local(crate::ids::BranchName::new("feat/moved")),
            CommitId::new("cccccccccccc9999"),
        )];

        assert_eq!(
            verify_entries(&entries, &visible, |_| tips.as_slice()),
            vec![
                VerifyFlag {
                    ts: "2026-08-15T22:14:04Z".to_owned(),
                    subject: Some("feat/missing".to_owned()),
                    what: "evidence deadbeefdead not found in this repository".to_owned(),
                },
                VerifyFlag {
                    ts: "2026-08-15T22:14:05Z".to_owned(),
                    subject: Some("feat/moved".to_owned()),
                    what: "anchor moved: bbbbbbbbbbbb -> cccccccccccc9999 (feat/moved)".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn an_anchor_moved_only_where_the_ref_it_was_read_from_moved() {
        // Given: one anchor, b, and the subject standing each way it can.
        let anchored = Entry {
            anchor: Some("bbbbbbbbbbbb".to_owned()),
            ..entry(Some("feat/x"), "noted")
        };
        let visible =
            BTreeSet::from(["bbbbbbbbbbbb9999".to_owned(), "cccccccccccc9999".to_owned()]);
        let branch = crate::ids::BranchName::new("feat/x");
        let here = |commit: &str| (BookmarkRef::Local(branch.clone()), CommitId::new(commit));
        let origin = |commit: &str| {
            let remote = crate::ids::RemoteName::new("origin");
            let reference = BookmarkRef::Remote {
                branch: branch.clone(),
                remote,
            };
            (reference, CommitId::new(commit))
        };
        let flags = |anchor_ref: Option<&str>, tips: &[(BookmarkRef, CommitId)]| {
            let entry = Entry {
                anchor_ref: anchor_ref.map(str::to_owned),
                ..anchored.clone()
            };
            verify_entries(std::slice::from_ref(&entry), &visible, |_| tips)
                .into_iter()
                .map(|found| found.what)
                .collect::<Vec<_>>()
        };
        let both = [here("cccccccccccc9999"), origin("bbbbbbbbbbbb9999")];
        let pushed_on = [here("bbbbbbbbbbbb9999"), origin("cccccccccccc9999")];
        let local_only = [here("cccccccccccc9999")];
        let origin_only = [origin("cccccccccccc9999")];
        let held = Vec::<String>::new();
        let moved_here = "anchor moved: bbbbbbbbbbbb -> cccccccccccc9999 (feat/x)";
        let moved_origin = "anchor moved: bbbbbbbbbbbb -> cccccccccccc9999 (feat/x@origin)";

        // Then: read from origin's tip, which stayed: held, whatever the
        // local bookmark holds.
        assert_eq!(flags(Some("feat/x@origin"), &both), held);
        // And: read from the local bookmark, which moved, whether its evidence
        // chose it or not: flagged, though origin still holds the anchor.
        assert_eq!(flags(None, &both), [moved_here]);
        assert_eq!(flags(Some("feat/x"), &both), [moved_here]);
        // And: read from origin's tip, which moved: flagged, though the local
        // bookmark holds the anchor.
        assert_eq!(flags(Some("feat/x@origin"), &pushed_on), [moved_origin]);
        // And: the ref it was read from is gone (a deleted branch): held.
        assert_eq!(flags(Some("feat/x@origin"), &local_only), held);
        assert_eq!(flags(None, &origin_only), held);
        assert_eq!(flags(None, &[]), held);
    }
}
