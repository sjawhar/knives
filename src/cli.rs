//! The command surface.
//!
//! Argument shapes are enforced by the parser rather than checked at runtime,
//! so a command cannot start work and then discover it lacks something it
//! needed. `--force` on a claim requires `--why` here for exactly that reason:
//! a claim taken from another agent, or released under one, is legible to the
//! next reader only with the reason that explains it. A plain `start` takes
//! `--why` too, and falls back to a default reason.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

fn disposition_token(value: &str) -> Result<String, String> {
    match value {
        "merged-elsewhere" | "withdrawn" | "ruled-out" => Ok(value.to_owned()),
        _ => Err("a disposition must be one of: merged-elsewhere, withdrawn, ruled-out".to_owned()),
    }
}

fn evidence_token(value: &str) -> Result<String, String> {
    (!value.trim().is_empty())
        .then(|| value.to_owned())
        .ok_or_else(|| "evidence must not be blank".to_owned())
}

/// A `--why` that holds a reason. The record keeps it for the person who
/// reads it later, and an empty or whitespace-only one tells them nothing.
fn reason_text(value: &str) -> Result<String, String> {
    (!value.trim().is_empty())
        .then(|| value.to_owned())
        .ok_or_else(|| "a why must hold a reason, not be empty or only whitespace".to_owned())
}

/// A `--new-base` reason or `--new-base-proof` link. It is a reason's text
/// ([`reason_text`]) that also holds no semicolon, the mark a cut event's
/// text joins its parts with: an operator's words are kept raw in that
/// text, and a reader of a later cut asks whether the text holds
/// `; not held against `, `; union: `, `; unchecked: ` or `; recorded:
/// composed outside knives` (`release_model::not_held_against`,
/// `CompositionBaseline::stand_in`, `native_cut`). Without a semicolon in
/// the words, none of those can read what the operator wrote as a part of
/// the record.
fn new_base_text(value: &str) -> Result<String, String> {
    let text = reason_text(value)?;
    if text.contains(';') {
        return Err(
            "a new base's reason and its proof must hold no `;`, which marks off the parts of a \
             record's text; write the words without it"
                .to_owned(),
        );
    }
    Ok(text)
}

/// A notch's `-m` that holds text. A note is read later by someone who was
/// not there, and an empty or whitespace-only one tells them nothing: its
/// evidence and anchor say what it is about, never what happened. A shell
/// that substitutes a message it could not read, as `-m "$(cat file)"`
/// after a `cat` that failed, passes an empty one.
fn note_text(value: &str) -> Result<String, String> {
    (!value.trim().is_empty())
        .then(|| value.to_owned())
        .ok_or_else(|| "a note must hold text, not be empty or only whitespace".to_owned())
}

/// Process exit codes, as a type so a command cannot invent one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Ran, and found nothing the caller must act on.
    Ok,
    /// Ran, and found something worth acting on.
    Findings,
    /// Invoked wrongly, or asked about something unknown.
    Usage,
    /// Could not answer. Never conflated with `Ok`: a command that reports a
    /// problem in its text while returning success lets a script see green.
    Incomplete,
}

impl Exit {
    /// The more serious of two outcomes, so aggregating over several repos
    /// cannot drop the worse one. An earlier version kept only `Findings` and
    /// silently discarded `Incomplete`.
    #[must_use]
    pub const fn worst(self, other: Self) -> Self {
        match (self, other) {
            (Self::Incomplete, _) | (_, Self::Incomplete) => Self::Incomplete,
            (Self::Usage, _) | (_, Self::Usage) => Self::Usage,
            (Self::Findings, _) | (_, Self::Findings) => Self::Findings,
            (Self::Ok, Self::Ok) => Self::Ok,
        }
    }

    pub const fn code(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Findings => 1,
            Self::Usage => 2,
            Self::Incomplete => 3,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "knives",
    about = "Query and coordinate several forks worked by several agents.",
    version
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
    /// Emit JSON instead of the machine default (TOON).
    ///
    /// The default is decided rather than fixed: an agent reading this output should
    /// not have to parse prose, and a human should not have to read a machine
    /// format. A report is TOON when the environment says an agent runs the command
    /// (`KNIVES_OWNER`, `CLAUDECODE`, `CLAUDE_CODE`, `OPENCODE`, `AGENT` or `CI` is
    /// set) or when stdout is not a terminal, and prose otherwise. TOON and JSON
    /// carry the same structure.
    #[arg(long, global = true)]
    pub json: bool,
    /// Force text even where a machine format would be chosen automatically.
    #[arg(long, global = true, conflicts_with = "json")]
    pub text: bool,
}

/// What a report is rendered as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// The machine default: the same structure as JSON at fewer tokens, for
    /// the agents that read almost all of this tool's output.
    Toon,
    /// On explicit request, for anything that wants JSON exactly.
    Json,
    /// Prose for a human at a terminal.
    Text,
}

/// Which format to emit.
///
/// Explicit flags win. Otherwise a machine format when the output is not going to a
/// terminal, or when the environment says an agent is running this: agents were
/// grepping human output to count findings by detector, which is both fragile and
/// unnecessary. The machine default is TOON — measured on real reports it carries
/// the same structure at fewer tokens — and `--json` stays as the stable opt-in.
/// `KNIVES_OWNER` is set by this tool's own `OpenCode` plugin, so it is a direct harness
/// signal rather than a guess; OMP sets `CLAUDECODE=1` in its bash shells for the same
/// reason, and either way that stdout is not a terminal.
pub fn output_format(json: bool, text: bool) -> Output {
    if json {
        return Output::Json;
    }
    if text {
        return Output::Text;
    }
    if agent_environment() || !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        return Output::Toon;
    }
    Output::Text
}

/// A report in its machine encoding, or `None` when prose was chosen.
pub fn machine_payload<T: serde::Serialize>(
    output: Output,
    report: &T,
) -> anyhow::Result<Option<String>> {
    Ok(match output {
        Output::Json => Some(serde_json::to_string_pretty(report)?),
        Output::Toon => Some(toon_format::encode_default(report)?),
        Output::Text => None,
    })
}

/// Print one or several reports as one document.
///
/// An array under `--all`, the lone object otherwise, or the prose `render`
/// makes of them all. One document per invocation is what lets a JSON reader
/// read the whole output.
pub fn emit_reports<T: serde::Serialize>(
    output: Output,
    all: bool,
    reports: &[T],
    render: impl Fn(&[T]) -> String,
) -> anyhow::Result<()> {
    let payload = match (all, reports) {
        (false, [only]) => machine_payload(output, only)?,
        _ => machine_payload(output, &reports)?,
    };
    match payload {
        Some(payload) => println!("{payload}"),
        None => println!("{}", render(reports)),
    }
    Ok(())
}

/// Each report's prose, one after another.
pub fn joined<T>(reports: &[T], separator: &str, render: impl Fn(&T) -> String) -> String {
    reports
        .iter()
        .map(render)
        .collect::<Vec<_>>()
        .join(separator)
}

fn agent_environment() -> bool {
    for name in [
        "KNIVES_OWNER",
        "CLAUDECODE",
        "CLAUDE_CODE",
        "OPENCODE",
        "AGENT",
        "CI",
    ] {
        if std::env::var_os(name).is_some() {
            return true;
        }
    }
    false
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Receive a hook event from an agent harness. Always exits successfully.
    Hook {
        #[arg(value_enum)]
        harness: HookHarness,
    },
    /// Add this checkout's entry to the registry, and print the entry it added.
    /// Output is TOML regardless of `--json`.
    ///
    /// The checkout must be a colocated jj repository (`.jj` beside `.git`) with
    /// remotes named `upstream` and `origin`: a plain git clone, a `.jj` with no
    /// `.git`, and a checkout missing either remote are refused. A checkout whose
    /// `upstream` an entry already names prints `already registered as <name>`
    /// and writes nothing.
    ///
    /// The entry goes into `repos.toml`, and takes effect on the next tool call.
    /// Where `repos.toml.source-sha256` beside it says a render makes
    /// `repos.toml` from one other file, the entry goes into that file instead,
    /// since a render replaces `repos.toml`: commit that file where it lives, by
    /// that repository's rules, and knives reads the entry after the next
    /// render. A record that names no one existing file gets no write: the
    /// entry is printed for the file the render reads, and the exit is 3.
    ///
    /// The file keeps its text, and the entry is added at its end, under a lock
    /// on the file's directory, so two registers of one file never lose an
    /// entry. The file as it is then decides: an entry with this checkout's
    /// `origin` under another `upstream` is refused with both spellings and the
    /// fix for each, and a name another entry has is refused (exit 2 for both;
    /// `--name` gives another name). The whole file must load as a registry
    /// with the entry before it is written, by a rename.
    Register {
        /// Repo directory. Defaults to the current directory.
        repo: Option<PathBuf>,
        /// The entry's name, its `[repos.<name>]` key. Defaults to the
        /// checkout's directory name, or its parent's for a checkout named
        /// `default`.
        #[arg(long)]
        name: Option<String>,
    },
    /// List the repos knives manages, with their release state.
    Repos,
    /// Which registered forge consumers and ad-hoc local scans resolve this fork
    /// at which commit against the newest published release. Reports; never edits a consumer.
    Consumers {
        /// Registry name. Defaults to the repo you are standing in.
        fork: Option<String>,
        /// Extra ad-hoc local consumer scans, beyond the registry's forge slugs.
        #[arg(long)]
        consumer: Vec<PathBuf>,
    },
    /// Reconcile local branches against the live remote refs that own them.
    Pushed {
        /// Branches to verify. Defaults to every local bookmark.
        branches: Vec<String>,
        /// Registry name. Defaults to the repo you are standing in.
        #[arg(long)]
        repo: Option<String>,
    },
    /// Reconcile remote refs, open pull heads, recorded cuts, and anonymous heads.
    Audit {
        /// Registry name. Defaults to the repo you are standing in.
        repo: Option<String>,
        /// Every managed repository.
        #[arg(long)]
        all: bool,
        /// Skip the bounded live pull-request-head check.
        #[arg(long)]
        no_github: bool,
    },
    /// Fetch every remote, retained release writes, and tracked pull refs.
    /// Classify each pull request.
    ///
    /// Each recording command pushes `refs/knives/{cuts,edits,adopts}/*` to
    /// its series' publish remote. Sync fetches these refs from all series'
    /// publish remotes into `refs/knives-fetched/<remote>/`. It creates
    /// missing local roots and indexes each root's commit as a hidden commit.
    /// A later release command can read a write another clone recorded with
    /// no new visible commit or bookmark. Sync keeps a conflicting local root
    /// and reports the ref, both commits and the remote.
    ///
    /// Each tracked pull request gets one transition since the last sync: `new`
    /// (nothing recorded about it yet, in any forge state, so a `new` pull request
    /// can be merged), `unchanged` (nothing moved, also for one the last sync
    /// recorded merged, or closed, and still so), `advanced` (its head moved while
    /// the forge says it is open, or with no forge asked), `merged` or `closed`
    /// (the forge says so, and the last sync did not record it so), or `reopened`
    /// (recorded merged or closed, open now). Only `advanced`, `merged`, `closed`
    /// and `reopened` write a ledger event, and not when the fork's ledger already
    /// holds it as that pull request's newest. A row's `forge_state` (`open`,
    /// `merged` or `closed`) is where the pull request stands now; the transition
    /// is not. Under `--no-github` a row has no `forge_state`, and the transition
    /// reads head movement alone.
    ///
    /// For an open pull request whose newest comment or review is newer than the
    /// one the last sync recorded, a note says
    /// `#<n> has comment activity newer than the last sync`. It is information and
    /// leaves the exit at 0. It reads when a comment was made or a review was
    /// submitted, so an edit to an older comment does not show. When the forge
    /// cannot answer for the tracked pull requests, their comments included,
    /// nothing is classified and the exit is 3.
    Sync {
        /// Registry name. Defaults to the repo you are standing in.
        repo: Option<String>,
        /// Every managed repo, whichever one you are standing in.
        #[arg(long)]
        all: bool,
        /// Skip pull request lookups. Pull request state reads as unknown.
        #[arg(long)]
        no_github: bool,
    },
    /// Pre-contribution facts for a repo. Reports; does not judge.
    ///
    /// It reads each convention file (`AGENTS.md`, `CONTRIBUTING.md`, and the
    /// pull request template under `.github/`) at upstream's trunk,
    /// `<trunk>@upstream`, the tree a pull request is opened against, never in
    /// the checkout's working copy. It records each file's digest in the state
    /// file, so a later run says whether the file changed since it was last
    /// seen. A trunk it cannot read is a problem (exit 3), not an absent file.
    Preflight {
        /// Registry name. Defaults to the repo you are standing in.
        repo: Option<String>,
    },
    /// Per-branch state and the detectors.
    ///
    /// A branch's state is the first of these that holds: `fork-only` (stated to
    /// have no upstream pull request), `divergent` (its bookmark has no single tip),
    /// `landed` (its landed cell reads `in-trunk`), `conflicted` (the forge says its
    /// open pull request conflicts), `checks-failing` (its checks failed or wait for
    /// a maintainer's approval), `changes-requested`, `draft`, `approved`,
    /// `awaiting-review` (an open pull request with none of these), `merged`,
    /// `closed`, `no-pr` (the forge answered, and no pull request is associated)
    /// and `unknown`. An open pull request whose forge answer lacks its merge
    /// fields reads `unknown` before any of them. So approval never hides held
    /// checks, and the state does not show every observation.
    ///
    /// In the text table a `-` is a missing value, never zero. `push`: `pushed`
    /// (absent in JSON), `unpushed` (origin has no such branch), `unpushed-commits`
    /// (the local tip is ahead of origin's), or `origin=<id>` with `behind`,
    /// `diverged` or `unresolved`. `pr`: `#<n>`, then a state other than open,
    /// `draft`, `(stated)`, `(activity <age>)` (the newest review or comment of an
    /// open pull request) and each `prior #<n> <state>`. `review`: the forge's
    /// decision, or `no-review` for an open pull request with none, a comment-only
    /// review included. `checks`: `failing`, `action-required` (held for a
    /// maintainer's approval, so nothing ran, even beside a green check),
    /// `none-ran`, `pending` or `ok`. `landed`: `in-trunk`, `conflicts-with-trunk`,
    /// `not-in-trunk`, or `landed?` where the local tip differs from origin's and
    /// nothing was judged. `claim`: the owner, cut to 12 characters, and its kind
    /// (`harness-session`, `workspace-derived` or `os-user`). `notch`: the newest
    /// human note, else the newest event, as its text cut to 32 characters, its
    /// age, the tip it was written against, and `+<n>` for the entries it hides.
    ///
    /// `seen`: the age of the claim's newest sighting, which is a move of its
    /// workspace's working copy in the jj operation log, or a knives command run
    /// under its owner name or inside its workspace (`seen.json`).
    /// `none-since-claim`: what was read covers the whole claim and holds no
    /// sighting. `none-within-window`: what was read does not reach back to when
    /// the claim was taken, so it means neither "never" nor "stopped". A sighting
    /// does not prove that work is live.
    Status {
        /// Registry name. Defaults to the repo you are standing in.
        repo: Option<String>,
        /// Every managed repo.
        #[arg(long)]
        all: bool,
        /// One line per finding rather than one line per kind.
        #[arg(long)]
        verbose: bool,
        /// Skip the landed probe, which replays every branch onto the trunk. A
        /// required member branch not shown to have landed then stays an unmet
        /// dependency: a merge alone does not show it.
        #[arg(long)]
        no_landed: bool,
        /// Skip pull request lookups. Branch pull request state reads as unknown.
        #[arg(long)]
        no_github: bool,
    },
    /// One pull request's present state, any number in any state.
    ///
    /// Exists because half of the audit's wrong premises were stale dispatch
    /// context: a closed pull request cited as open, a bare number nobody could
    /// map to a branch. One line answers both, from a live read.
    Pr {
        /// The pull request number.
        number: u64,
        /// Registry name. Defaults to the repo you are standing in.
        #[arg(long)]
        repo: Option<String>,
        /// Also read the head-ref event log: force pushes with before/after
        /// commit and tree ids, deletes, restores, closes, reopens, and merges.
        #[arg(long)]
        timeline: bool,
    },
    /// Take a branch and open your own workspace for it.
    ///
    /// Claiming a branch and opening a workspace for it were two commands for no
    /// reason: starting work on a branch is one act. `finish` is its inverse.
    ///
    /// The start of a release name takes the release claim, the write lease
    /// for the release's refs. Its new workspace rests on a new empty commit
    /// off the root commit, not on a release commit, and its line says so.
    ///
    /// A `--why` from the claim's own holder replaces the reason on the claim,
    /// from inside the workspace or outside it. An ordinary resume keeps the
    /// time it was taken. Without `--why`, it keeps the reason too.
    ///
    /// An ordinary start whose non-anonymous owner name and kind match the
    /// shared claim rebuilds a genuinely missing workspace on the member's
    /// intended source. It records a resume, not a takeover, and updates the
    /// claim's place, boot and machine.
    /// Existing-workspace and local-only resumes keep their original location,
    /// except a claim this machine took in a boot of this host that has ended:
    /// any resume of it that finds its workspace moves it to this place and
    /// boot.
    /// An occupied or unreadable destination is not a missing workspace.
    ///
    /// The claim's owner is the first of `KNIVES_OWNER`, `CLAUDE_CODE_SESSION_ID`,
    /// `OMP_SESSION_ID` and `PI_SESSION_ID` that is set and not blank, of kind
    /// `harness-session`. With none, inside a managed fork, it is the agent the
    /// state file records as current, else the one owner that is no OS user among
    /// that fork's claims, of kind `workspace-derived`. Else it is the OS user
    /// (`$USER`), of kind `os-user`: an anonymous name, which resumes a claim only
    /// from inside its workspace.
    ///
    /// A claim held under the caller's owner name and kind is resumed. So is any
    /// claim whose workspace the caller stands in, but on a fork that shares its
    /// ledger only on the machine that took it. `finish` hands a claim back only
    /// for a caller whose owner name is the claim's, unless `--force`.
    ///
    /// Any other claim refuses the start (exit 2). The refusal names the holder,
    /// how it was named, when and why it took the claim and its last sighting, the
    /// claim's workspace, each process this machine sees in it, where the claim
    /// was taken, and what those facts prove. For a claim on a shared ledger whose
    /// activity this machine cannot read, it names the machine that took it in
    /// place of the workspace and process lines. `--force --why` takes the claim
    /// over.
    ///
    /// On a fork whose `repos.toml` entry names a `ledger`, the claim is a ref on
    /// that ledger's remote, so it holds on every machine that shares the ledger.
    /// `start` reads it before it decides, and leases a claim write on that exact
    /// read before creating a workspace. A failed transport read or unsuccessful
    /// claim publication creates no workspace or successful state copy. An
    /// unreadable held record or a lease lost to another owner exits 2; other
    /// read/publication failures, including unknown push outcomes, exit 3.
    ///
    /// After an owned rebuild's resume write is confirmed, a creation or state
    /// save failure exits 3 without this start releasing the claim or removing
    /// a created workspace. Another writer may have changed the claim again.
    ///
    /// Also states the fork's `immutable_heads()` — jj's trunk and tags, the
    /// trunk by name on every knives remote, the release branch where it is
    /// published, and every tag fetched from upstream — in the repository's jj
    /// config when that config states none or an earlier `start` wrote another,
    /// and says so on stdout. So a hand command cannot rewrite a published
    /// release. Untracked remote refs, which jj's default pins, are left out: in
    /// a fork they are a superseded release cut or another fork's pull request
    /// head walling `jj rebase`. A rule a person stated is left alone.
    Start {
        branch: String,
        /// Registry name. Defaults to the repo you are standing in.
        #[arg(long)]
        repo: Option<String>,
        /// What you are doing and why. A claim nobody can read is noise.
        /// Defaults to `started work` for a new claim. Replaces the reason on
        /// a claim you hold; omit it to keep that claim's reason on resume.
        #[arg(long)]
        why: Option<String>,
        /// Replace an existing claim. Requires a new reason for the ledger.
        #[arg(long, requires = "why")]
        force: bool,
    },
    /// Hand a branch back and remove its workspace. The inverse of `start`.
    ///
    /// Only the claim is released: the branch, its bookmark, and any open pull request
    /// all survive, so hand a branch back as soon as your active work on it stops.
    ///
    /// Removing the directory loses no work: `finish` first snapshots the working copy
    /// into its commit and names it, so every change made in that workspace is in the
    /// repository and reachable by change id. An empty working copy with no description
    /// holds no work, and jj abandons it when `finish` forgets the workspace, so `finish`
    /// names it only where something else keeps it visible. When jj cannot snapshot all
    /// of the working copy (a stale working copy, a file over `snapshot.max-new-file-size`),
    /// the claim comes back all the same, the workspace is kept exactly as it is, and the
    /// next `start` of this branch adopts that directory; what jj could snapshot stays in
    /// its commit. What does not survive is anything jj never tracks — build output, an
    /// ignored `.env` — so `--no-cleanup` leaves the directory alone.
    ///
    /// `finish` also refuses while another process on this machine has its working
    /// directory or an open file in the workspace, when the claim was taken on
    /// another host or agent box, whose processes it cannot see, and when another
    /// identity holds the claim. A claim this machine took on this host in a
    /// boot that has ended, which it records, is not refused for its place:
    /// every process of that boot ended with it, so a pod made again after its
    /// node's kernel booted again finishes the claims it took before. A pod
    /// made again on the same running kernel is still refused, as is a claim
    /// another machine of this host name took. A caller whose own claim another owner
    /// took or released is told who did it and sent to `start`, never to
    /// `finish --force`, which would release the live claim of whoever holds the
    /// branch now. A forced release over another owner's claim leaves that
    /// workspace as it is.
    ///
    /// On a fork whose `repos.toml` entry names a `ledger`, the claim `finish` hands
    /// back is the one on that ledger's remote, read before `finish` decides. When
    /// it cannot read that claim, it changes nothing and exits 3. It pushes the
    /// release once the workspace is disposed of; when that push fails, the claim
    /// and the state file stay as they were, it exits 3, and the next `finish`
    /// releases the claim.
    ///
    /// The finish of a release name releases the release claim. Once jj holds
    /// no workspace of the claim (it forgot it, or there was none), `finish`
    /// abandons the earlier commits of the release that nothing holds, in one
    /// jj operation, also when it runs from inside the claim's workspace: it
    /// moves its current directory to the checkout before it removes that
    /// workspace. It names each earlier commit that something other than
    /// the release holds, with what holds it. While the release holds
    /// conflicts, it abandons none and says so. The sweep does not change the
    /// exit.
    Finish {
        branch: String,
        /// Registry name. Defaults to the repo you are standing in.
        #[arg(long)]
        repo: Option<String>,
        /// Forget the workspace but leave its directory on disk.
        #[arg(long)]
        no_cleanup: bool,
        /// Release a claim held by another identity, finish a workspace another
        /// process still uses, or finish a claim taken on another host or agent
        /// box (one taken on this host in a boot that has ended needs none).
        /// Requires a durable reason.
        #[arg(long, requires = "why")]
        force: bool,
        /// Why you are finishing. The ledger records it every time: as the
        /// released claim's reason, or, where no claim was held, in the text
        /// of the entry this finish writes. `--force` requires it.
        #[arg(long)]
        why: Option<String>,
        /// Record that this branch was superseded by another.
        #[arg(long)]
        superseded_by: Option<String>,
    },
    /// State which pull request a branch belongs to, overriding inference.
    ///
    /// Inference finds an open pull request from our own copy of the repository, which
    /// is a sensible default and a bad rule. This accepts any upstream pull request in
    /// any state from any author: one opened before this tool existed, one the
    /// maintainer closed because they wanted a different approach, or somebody else's
    /// that we are carrying because ours was superseded. When the upstream and
    /// the fork's own repository are two forge repositories, the number is
    /// asked of the upstream, and refused when it has no pull request of that
    /// number.
    Track {
        branch: String,
        /// The upstream pull request's number.
        #[arg(long = "pr")]
        pr: Option<u64>,
        /// This branch deliberately has no upstream pull request. Recorded so it does
        /// not read as an unanswered question in every report, forever.
        #[arg(long, conflicts_with = "pr")]
        fork_only: bool,
        /// Forget the stated pull request and go back to inference.
        #[arg(long, conflicts_with = "pr")]
        forget: bool,
        /// Registry name. Defaults to the repo you are standing in.
        #[arg(long)]
        repo: Option<String>,
    },
    /// Record that a branch cannot land before something else does, or take a
    /// requirement back.
    ///
    /// Dependencies cross forks: a branch here can require a pull request in another
    /// managed repo. Dropping the thing it needs from a release, without dropping
    /// this too, ships something that cannot work.
    ///
    /// A requirement is a pull request or a member branch, and the record says
    /// which: `<upstream>#<n>` is a pull request on the fork's upstream,
    /// `origin:<owner>/<name>:<branch>` a member branch of this fork. A pull
    /// request on a fork's own repository is refused: pull requests go
    /// upstream. A record of one, `origin:<owner>/<name>#<n>`, that an older
    /// knives wrote is read, and `--forget` takes it back as it is spelled.
    ///
    /// `--forget` takes a requirement back; with `--on` it corrects one. The
    /// removal is a ledger entry, so every machine running this knives that
    /// shares the ledger reads the same list. A knives from before fork
    /// requirements cannot read a list holding a member branch, and reads a
    /// forget whose list holds one as requiring nothing.
    Depends {
        branch: String,
        /// What it needs, repeatable. `<repo>#<number>`: with `<repo>` a
        /// registry name, a pull request on that fork's upstream; with `<repo>`
        /// an upstream's `<owner>/<name>`, a pull request on it. No forge is
        /// asked. A fork whose upstream is a path is named by its registry key
        /// exactly, and its key in another letter case is refused (exit 2);
        /// this fork's own path upstream is taken in any letter case. A pull
        /// request on a fork's own repository is refused (exit 2): one named by
        /// this fork's own `<owner>/<name>`, by another fork's, or by the key
        /// of a fork whose upstream is this fork's own repository. A spelling
        /// of this fork's own repository is read so first: an `origin` that
        /// spells this fork's upstream is a configuration error. A branch name:
        /// a member branch of this fork.
        #[arg(long = "on", required_unless_present = "forget")]
        on: Vec<String>,
        /// A requirement to take back, repeatable: as its record spells it, or
        /// as `--on` would. Every record of a member is taken back, whatever
        /// spelling of the fork's repository each carries; a record on another
        /// fork's repository is never one of this fork's. A fork pull request
        /// record is taken back as it is spelled. The texts are weighed
        /// together: when the forge cannot say whether a member record is
        /// named (it is down, or cannot see a repository), and counting it
        /// would take back more, nothing is taken back (exit 3), and the
        /// refusal prints a command no forge answer changes: one that names
        /// every record of that member on a repository that is not another
        /// fork's.
        #[arg(long)]
        forget: Vec<String>,
        /// Registry name. Defaults to the repo you are standing in.
        #[arg(long)]
        repo: Option<String>,
    },
    /// Read what agents did and decided here, or add to it.
    ///
    /// One command, two moods: bare it reads, `-m` writes. Reading is
    /// intentional — nothing injects notches into a session — so the bare form
    /// answers the question an agent actually has, which is what happened here
    /// lately. A subject is a ref name: a branch, or a release, which is a
    /// subject like any other.
    Notch {
        /// The branch or release ref this is about. Omit it to read the whole
        /// repository, or to write an entry about the repository itself.
        subject: Option<String>,
        /// Record this text as a note. Without it, `notch` reads. It must hold
        /// text: an empty or whitespace-only one is a usage error (exit 2), and
        /// nothing is written.
        #[arg(short = 'm', long = "message", value_parser = note_text)]
        message: Option<String>,
        /// A commit id, `file:line`, `<repo>#<number>` or URL backing the note.
        /// Repeatable, and it may name another repo. An item that resolves to
        /// one of the subject's tips here, its local bookmark or the same name
        /// on a remote, anchors the note there; without one, the note is
        /// anchored at the local bookmark.
        #[arg(long, requires = "message", value_parser = evidence_token)]
        evidence: Vec<String>,
        /// Record a terminal ruling with this entry: merged-elsewhere,
        /// withdrawn, ruled-out — one lowercase token. Requires -m and at
        /// least one --evidence, because a ruling without provenance is an
        /// unsupported claim.
        #[arg(long, requires = "message", requires = "evidence", value_parser = disposition_token)]
        disposition: Option<String>,
        /// Read only entries that carry a disposition.
        #[arg(long, conflicts_with_all = ["message", "disposition"])]
        dispositions: bool,
        #[arg(long, conflicts_with_all = ["message", "disposition", "dispositions"])]
        events: bool,
        /// Re-check selected commit evidence and anchors against the repository
        /// as it stands. A vanished SHA is a finding.
        #[arg(long, conflicts_with = "message")]
        verify: bool,
        /// Read only entries stamped with this pull request number, or stamp a
        /// written entry with it.
        #[arg(long = "pr")]
        pr: Option<u64>,
        /// Registry name. Defaults to the repo you are standing in.
        #[arg(long)]
        repo: Option<String>,
    },
    /// Plan, curate and cut releases.
    ///
    /// A release is a flat octopus merge of member branches.
    ///
    /// With no subcommand, plans: what a cut would contain, whether every parent is
    /// still its branch tip, and who pins the current release.
    Release {
        #[command(subcommand)]
        action: Option<ReleaseAction>,
        /// Registry name. Defaults to the repo you are standing in.
        #[arg(long)]
        repo: Option<String>,
        /// An extra checkout that pins this repo's releases, scanned alongside the
        /// consumers recorded in the registry. Repeatable, because a fork can be consumed
        /// by several things sitting on different releases.
        #[arg(long)]
        consumer: Vec<PathBuf>,
        /// The release series to act on, one of the entry's `[repos.<name>.series]`.
        /// Omitted, the default series: the entry's own `base` and its
        /// `release/YYYY-MM-DD[.N|-<label>]` cuts. Every subcommand sees only
        /// that series' cuts and the branches that fork from its base. Each
        /// series has one order: by date, then by the rest of the name in
        /// version order, so a later name on a date supersedes an earlier one.
        #[arg(long, global = true)]
        series: Option<String>,
    },
    /// Carry this machine's ledger to the machines that share it, or move what
    /// an older knives kept in `state.json` onto it.
    Ledger {
        #[command(subcommand)]
        action: LedgerAction,
    },
    /// Run the real gh with fork-aware fixes applied. Plumbing for the gh shim.
    ///
    /// Three fixes, in order: export a GitHub-App token for the repo the
    /// invocation targets (when git's credential config routes it to
    /// `gh-app-token`), compensate for jj's detached HEAD on `gh pr`
    /// subcommands that need a current branch, then run the real gh. Output
    /// bytes and exit code are gh's own. In an agent context each call also
    /// appends one JSON line naming the session, the box, the command, the
    /// token's profile, the exit code and any refusal evidence. For a failed
    /// single-response `gh api` call, Knives can retain the HTTP status,
    /// selected JSON error fields and the rate-limit headers. Other commands
    /// can retain gh's scrubbed refusal diagnostic. In an agent context gh's
    /// stderr reaches ours through a pipe, so it is no terminal, can land after stdout gh
    /// wrote later, and holds knives until every process sharing it, such as
    /// a browser `--web` started, closes it. `gh auth` keeps our stderr, so
    /// its line names no status or refusal. The line goes to
    /// `KNIVES_GH_CALL_LOG_DIR`, else `$AGENTBOX_DURABLE/knives/gh-calls`,
    /// else on the host `/mnt/durable/$USER/knives/gh-calls` when it exists,
    /// else `$XDG_STATE_HOME/knives/gh-calls`. The `--` is required so gh's
    /// flags (its own --json among them) are never parsed as ours.
    Gh {
        /// Arguments to gh.
        #[arg(last = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum HookHarness {
    ClaudeCode,
    Opencode,
}

#[derive(Debug, Subcommand)]
pub enum LedgerAction {
    /// Keep locally available cut, edit and adopt anchors reachable through Git refs.
    ///
    /// Each local root is `refs/knives/{cuts,edits,adopts}/<full commit id>`,
    /// made create-only; nothing is pushed or fetched.
    Retain {
        /// A registered repository; defaults to the current checkout.
        #[arg(long)]
        repo: Option<String>,
    },
    /// Commit new entries, pull every peer's, and push this machine's.
    ///
    /// Every command that writes an entry sends it before it exits, and exits
    /// 3 naming the ledger when it could not, so this is typed to send what a
    /// write could not, or to pull. One sweep or send runs at a time: a sweep
    /// that finds another running says so on stderr (best effort) and waits
    /// for it, up to fifteen minutes (`KNIVES_LEDGER_LOCK_WAIT`, in whole
    /// seconds, replaces that), then runs its own pass and reports that,
    /// with the pid of the process it waited for where the lock file names
    /// one. Where a pass finds new entries written meanwhile, the sweep lets
    /// the lock go for a second, so a command already waiting for it can
    /// take it first, then takes it again for another pass.
    /// A fork's ledger travels when its `repos.toml` entry names, as
    /// `ledger`, the repository its ledger belongs to. It goes through a git
    /// directory over the ledger root whose `origin` is that repository and
    /// whose `knives.machine` is this machine's name: the root's own `.git`,
    /// or one in `ledger-repositories` beside it. Where no git directory has
    /// that `origin`, knives makes one there and says so on stderr. With no
    /// fork's `ledger` set, the ledger is not shared and this does nothing.
    Sweep,
    /// Move what an older knives left onto what this one reads: each fork
    /// kept under its registry key moves to its upstream's lowercase
    /// `<owner>/<name>`, and the branch statements kept in `state.json` move
    /// onto the ledger, one statement entry each, then leave `state.json`.
    ///
    /// A fork's ledger directory moves file by file, contents untouched, and
    /// every `state.json` key naming it is renamed; each old path and key is
    /// reported. Existing entries are left as they are: an event's prose
    /// states nothing, so nothing is read back out of it. A statement some
    /// entry about that branch already makes, kind and value alike, is
    /// skipped, so a second run writes nothing. `state.json` keeps every
    /// statement until all of them reach the ledger.
    ///
    /// Each fork's ledger is pulled first, and a fork whose pull fails has
    /// none of its statements written. A statement the ledger already makes
    /// otherwise for that branch is reported and not written: the ledger's is
    /// what every machine reads.
    Migrate {
        /// Report what it would move, rename and write, and change nothing:
        /// no lock, no pull, no write.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ReleaseAction {
    /// Name a new cut of the composition in hand, verbatim. Never pushes the release branch.
    ///
    /// Before the cut's ledger event is appended, and before its name is
    /// made, the cut's commit is kept as `refs/knives/cuts/<full commit id>`
    /// and pushed to the selected series' publish remote without force, so
    /// every clone of the fork can fetch it. A remote that already holds the
    /// ref at that commit is a success. If the push is refused, no event is
    /// appended and no bookmark is made or moved. The error names the commit,
    /// the remote, the ref and git's answer. Run the same command once the
    /// remote accepts the push.
    /// A `cut --at` record and a fixed branch's record of its publish
    /// remote's commit publish that commit the same way; `--corrects`
    /// publishes it before it records any withdrawal. The push runs with the
    /// fork's lock let go; the cut then takes the lock again and runs every
    /// check again, and where the fork changed during the push it exits 3,
    /// names what changed, makes or moves no bookmark and appends no event,
    /// and the same command can run again.
    /// A `cut --at` whose same name and commit another writer already
    /// recorded returns the normal already-recorded result, without a
    /// duplicate event or changed-fork refusal.
    ///
    /// On a fork that shares its ledger, the cut's ledger event is pushed
    /// there before the command exits.
    ///
    /// On a dated or series release, a recorded member of the previous cut
    /// or of the newest recorded write that a member of the cut holds in its
    /// history, such as a member's old tip under its new one, and that lacks
    /// lines against the newest recorded write that lists it, has lost those
    /// lines, as on a fixed release branch: it is no drop, the cut is refused
    /// naming each line, and `--allow-loss` records them. The event keeps
    /// such a member, which no member parent of the cut is, as a loss
    /// reference (`loss_references`), not as a member, so a later cut is not
    /// charged for those lines again.
    ///
    /// On a fixed release branch with a previous release, the cut records the
    /// publish remote's commit and never makes another of a composition no
    /// knives write measured: one that is neither that commit nor a write the
    /// ledger records is refused: push it, then cut. `--at REV`
    /// records REV, a commit the publish remote's commit is or holds, so that
    /// releases published one on the other are recorded in order. A REV that
    /// a newer recorded write descends from is a release the ledger missed,
    /// and so is one whose own record is the newest recorded write, an edit
    /// or an `adopt` (no cut event), such as the fast-forward recipe's adopt
    /// before a later release was published on it: it is recorded where a
    /// tag or a `record: published` note names it and no cut records it (else
    /// it is already recorded), read against the newest recorded write in its
    /// history before it, never its own edit or adopt nor a later write, with
    /// each drop read from its own members and from the writes recorded
    /// before it, and every reader then takes it as older than the
    /// writes that descend from it. A parent that is an earlier
    /// write of the branch (the ledger records it, or it is the publish
    /// remote's commit made on top of such writes, or of a branch the ledger
    /// records no write of) is a carrier, and every other parent a member.
    /// Where no parent is such a write and a parent holds one, the cut refuses and
    /// names that parent: it may be a release published on that write and
    /// never recorded (record it first with `--at`), or a member. A release
    /// of plain commits is the exception: a commit of one parent that a tag
    /// or a `record: published` note names, whose history reaches a recorded
    /// write through commits that no event records, of one parent each or
    /// with merges among them, is recorded as one cut whose carrier is that
    /// write (the one in its history whose own history holds every other)
    /// and whose members are that write's, with the change of those commits
    /// over that write, file by file, as a fix by hand that every later cut
    /// holds as it holds an `adopt`'s; no merge among them is recorded as a
    /// release of its own, and the event says `commits, merges among them,
    /// on <write>` where it says `plain commit(s) on <write>` for commits of
    /// one parent each. Every edit
    /// reads its members as that write's: `include` composes on it, and
    /// `drop`, `advance` and `rebase` compose those members afresh with the
    /// change of those commits kept, no plain commit a parent or a member,
    /// so their push takes the fast-forward recipe. One of those commits
    /// that is a release published and never recorded (a `record:
    /// published` note names it, or a tag names it and its history holds a
    /// recorded write) refuses it and names the oldest such commit's
    /// `--at`, and a history that holds recorded writes none of which holds
    /// the others refuses it and names them. The same commits that nothing
    /// publishes are no release: one commit on the write stays `adopt`'s to
    /// record.
    /// Each member is read against the newest recorded write that lists it,
    /// whichever write the commit follows, never against the commit itself:
    /// a line that write already lacked is carried forward, and a line it
    /// held that the commit lacks is the member's. Where this repository
    /// does not hold that write, the cut is refused and names its fetch,
    /// unless the dated or series cut's ledger evidence proves a held
    /// stand-in with the same composition, or the same-name published
    /// supersession rule skips that write: a later recorded write of the
    /// same release name, held here, is published, and nothing publishes
    /// the absent write itself. The member is then read against the next
    /// older write that lists it, by these same rules, or with no line
    /// carried forward where none does (releases.md, "An absent listing
    /// cut"). A descendant-only listing never stands in. A
    /// member of the previous cut or of the newest recorded write (a member
    /// parent of that write, or a member that its record keeps through its
    /// carrier: one its carrier holds and the release's base does not, as
    /// every reader of the release in hand reads its members; one a member
    /// parent rewrites is read as that parent) that no member of the commit
    /// is, stands for as a rewrite, or holds in its history, such as a
    /// branch built on it, read in this repository, is a drop, which
    /// `--allow-drop` names, where the write that left it out is an edit that
    /// composes the release afresh (`include`, `drop`, `advance` or
    /// `rebase`): the first write after the newest that lists it that has
    /// no member parent, read from its own event, that holds it. Where no
    /// write left it out, or a cut or an `adopt` did, it is no drop, and
    /// each line it lacks is a loss. Where this repository does not hold a
    /// member parent of a later write whose history that answer needs,
    /// nothing proves the drop: the cut is refused, names that write and
    /// the fetch of that commit, and `--allow-drop` does not waive it. A
    /// drop is not read against a write that lists it, nor lost because a
    /// carrier's history holds it. A carrier is no member of the commit and
    /// ends no drop that an edit made, and a member that only another
    /// earlier write listed
    /// is not asked about: a drop, an `include` of a branch built on the
    /// member and a `drop` of that branch leave a drop. The commit being
    /// recorded, which no event records yet, has as members its member
    /// parents and those its carrier's write lists that the release's base
    /// does not hold, that are not still removed (the newest recorded write
    /// is that carrier's, or lists them too), and that no member parent of it
    /// rewrites; a release of plain commits has its carrier's. A member
    /// brought back is read again line by line against the newest recorded
    /// write that lists it, so a carrier's history alone ends no drop. Any
    /// other member the commit merges,
    /// as a parent or through a carrier or another member, has lost lines,
    /// not been dropped: the refusal names each line with the release that
    /// lost it, the oldest published release in the commit's history after
    /// the write that lists the member whose tree lacks the line, else the
    /// commit; `--allow-loss` records them. A member the commit's history
    /// does not hold is a drop too. The event keeps each recorded member the
    /// commit does not merge as a parent, a waived or lost one too, but a
    /// drop. Drift is
    /// measured from the commit's carrier, except for a release of plain
    /// commits, whose change over it is its fix by hand. Where the cut
    /// records the publish remote's commit, a false parent line of its
    /// message is named on stderr, as under `--at`, and changes neither the
    /// record nor the exit.
    ///
    /// With `--at`, record a release cut outside knives instead: the commit
    /// REV becomes NAME's recorded cut, and no commit is made. NAME must sort
    /// after every other release of the series, so record the older name
    /// first. REV must have no conflict and be no workspace's working copy,
    /// every ref of NAME here or on the publish remote must name it, and a
    /// published NAME must be one the publish remote holds: the refusal
    /// gives the push that records it. A NAME no ref names gets a local
    /// bookmark at REV. The commit is audited as a cut is, and it must carry
    /// each member of the previous cut and of the newest write of the newest
    /// release the ledger records in the series, and each fix by hand an
    /// `adopt` of any release of the series recorded, file by file: at each
    /// file where the file's reference, the newest recorded write that holds
    /// it with no conflict, still holds the adopt's content, REV's own tree
    /// must carry the adopt's change there, by a replay. A write that leaves
    /// the file conflicted is no reference and does not end the hold. A
    /// deletion is content: a REV that holds a file the fix deleted lacks
    /// the fix. An adopt whose commit this repository does not hold holds
    /// nothing: the command names it and goes on. A repository that does not
    /// hold the newest write is refused and told to fetch it with `knives sync`. No reap runs,
    /// and the release is not signed or pushed; its commit is published
    /// under `refs/knives/cuts/` and its ledger event pushed as a cut's are.
    Cut {
        /// The dated release name, `release/[<series>/]YYYY-MM-DD[.N|-<label>]`.
        /// It must sort after the newest release of the series. Omit it for a
        /// configured fixed release branch.
        name: Option<String>,
        /// Proceed without one drop the refusal names, and only that one;
        /// repeat it for each. DROP is a member's commit (one the gate names
        /// as a drop: on a fixed release branch, as above; on a dated or
        /// series release, each recorded member the cut does not carry that
        /// no member of the cut holds in its history, or that the drop rule
        /// above makes a drop), a commit
        /// the orphan gate names, or the newest recorded write's commit where
        /// this repository does not hold it (on a fixed release branch's
        /// plain cut, also where it holds it only as another clone's write
        /// that it never kept visible and the publish remote does not hold),
        /// each by at least its first 12
        /// characters; or a file of a fix by hand by its path, or
        /// `ADOPT:PATH` for one adopt's fix alone. On a Historical record
        /// (`--predecessor`), the fix by hand of a write older than P1 that
        /// this repository does not hold is dropped by `WRITE` (the whole
        /// fix) or `WRITE:PATH` (one file, only where its event lists its
        /// files). The refusal lists each drop
        /// and gives its `--allow-drop`. A drop that no DROP names still
        /// refuses, and so does a DROP that names no drop, such as a member
        /// whose lines the cut lost, which `--allow-loss` records.
        #[arg(long, value_name = "DROP")]
        allow_drop: Vec<String>,
        /// Cut even though the cut lacks lines of a member that it merges,
        /// other than a drop (`--allow-drop`): on a fixed release branch, a
        /// parent of the commit it records, or one held through a carrier or
        /// another member; on a dated or series release, a recorded member
        /// that a member of the cut holds in its history, or under `--at`
        /// that REV's history holds. The member stays a
        /// member, never named dropped: a fixed release branch's event keeps
        /// it in its evidence, a dated or series cut's as a loss reference.
        /// Without it the cut is refused, and its one refusal names every
        /// such line. The cut event names each lost line as
        /// `; lost: <path>:<line> (<member>, <member>: <n> line(s), lost in
        /// <release>)` for each path and release, naming together the
        /// members that lost exactly those lines there, then
        /// `; why lost: <reason>`, as `include --allow-loss` records a loss.
        /// A line of a fix by hand that the cut lacks and that a member's own
        /// commits remove or replace is lost the same way, charged to that
        /// member: `(<member>: <n> line(s) of the fix by hand of <release>'s
        /// adopt <commit>, lost in <release>)`; a line of the fix that no
        /// member's commits change leaves the fix lacked, which only
        /// `--allow-drop` states. Give the review that judged the loss. The
        /// reason must not be empty or only whitespace. Where the cut loses
        /// no line, the flag changes nothing.
        #[arg(long, value_name = "REASON", value_parser = reason_text)]
        allow_loss: Option<String>,
        /// With `--allow-loss`, cut only where the losses and the composition
        /// that the cut finds are exactly those of FILE, the approved packet:
        /// the approving review's own record of the losses it waived. The
        /// cut reads FILE once, at its start, and compares inside the
        /// command, in its first pass before it makes its root ref and in
        /// its second pass again. A difference in the first pass refuses
        /// with exit 3, naming the first difference, and writes nothing; in
        /// the second, it is the change of the fork every recording command
        /// refuses. Every other refusal stays.
        ///
        /// FILE is one JSON object, UTF-8: `release` (`name`, `commit`, null
        /// only for a cut that builds its commit), `composition` (`members`,
        /// each `name` and `commit`; `carriers`, each `commit`;
        /// `read_against`, a write or null), `losses` (at least one record:
        /// `member`, `listing_write`, `path`, `kind`, `line`, `text`,
        /// `lost_in`, `fix`, `multiplicity`) and `approved_by` (`approver`,
        /// `approval`). A write is `release`, `kind` (`cut` or `edit`) and
        /// `commit`. Each value is knives' own: a line's text with its tabs,
        /// and for `added-file-changed` the digest of the release file's
        /// non-blank lines. Every field is required, every commit a full id,
        /// every integer 1 to 4294967295; an unknown or repeated field, or
        /// two records of one identity (every field but `multiplicity`),
        /// makes FILE unreadable, which refuses the cut. Members and
        /// carriers compare as sets; a record matches `multiplicity`
        /// findings equal in every field. A FILE whose `approved_by` is null
        /// is a findings report, not a packet, and is unreadable: with the
        /// global `--json` and no `--allow-loss`, a cut refused over lost
        /// lines prints that report as the only object on stdout, for the
        /// reviewer to approve and fill in.
        #[arg(long, value_name = "FILE", requires = "allow_loss")]
        expect: Option<PathBuf>,
        /// Record a release cut outside knives: the commit becomes NAME's
        /// recorded cut; no commit is made. On a fixed release branch, omit
        /// NAME: REV must be the publish remote's commit of the branch or in
        /// its history, and is recorded as a plain `cut` records that commit,
        /// a release of plain commits on a recorded write included.
        /// A REV in the history of a newer recorded write, or whose own
        /// record is the newest recorded write, an edit or an `adopt` (no cut
        /// event), is a release the ledger missed: it must be published (a tag
        /// or a `record: published` note names it) and recorded by no cut,
        /// else it is already recorded; it is read against the newest recorded
        /// write in its own history before it, never its own edit or adopt,
        /// and a newer write this repository lacks does not stop it. Where
        /// REV's own record was the newest write, the next plain cut of a
        /// later release published on REV records that release with REV as
        /// the previous recorded cut. Record such releases in the order of
        /// their history, the oldest first.
        /// REV's message is read, never written. Each false line of its
        /// parent block is named on stderr: a line after `release: <name>`
        /// and an empty line, before the next empty line, that starts with
        /// the word `parent` and names none of REV's parents as `parent
        /// <full commit id> from <source>`. That changes neither the record
        /// nor the exit.
        #[arg(long, value_name = "REV")]
        at: Option<String>,
        /// The recorded, published predecessor inherited by the historical
        /// composition at REV. Requires --member and --tree on a fixed branch.
        ///
        /// Use: `knives release cut --at P2 --predecessor P1 --member M1
        /// --member M2 --tree TREE`. Both releases must be published, at least
        /// one member must be built on P1, P1 must be the newest active
        /// recorded write in the history of each member built on it, a member
        /// built below P1 may hold only recorded writes P1 holds, and TREE and
        /// the complete real-parent set must match P2. A member built on P1 is
        /// read from P1, one built below it from the commit where its history
        /// meets P1's. Inherited
        /// members and hand fixes remain separate obligations.
        ///
        /// This writes Historical. Clients without Historical support, including
        /// the published v6.1.21 and v6.1.24 binaries, refuse release recording
        /// across that fork's ledger. Each machine sharing it must update knives.
        /// This is not a universal ref-write fence. An entry arriving between
        /// recording passes can leave an already-pushed, unrecorded retention
        /// ref, but no successful composition event or named-bookmark move.
        #[arg(long, value_name = "COMMIT", requires_all = ["at", "member", "tree"])]
        predecessor: Option<String>,
        /// One real Git parent of the historical composition. Repeat for every
        /// parent. No parent is a carrier or an inferred release.
        #[arg(long, value_name = "COMMIT", requires_all = ["at", "predecessor", "tree"])]
        member: Vec<String>,
        /// The full Git tree id of the historical published commit.
        #[arg(long, value_name = "TREE", requires_all = ["at", "predecessor", "member"])]
        tree: Option<String>,
        /// On a fixed release branch, withdraw WRITE, the branch's newest
        /// recorded write, which the publish remote never held, and record
        /// the published commit (or `--at`'s) in its place, by the same rule
        /// as a plain `cut` where it is a release of plain commits. With
        /// `--at` below a newer published head, that older release is
        /// recorded in place of the chain; record the later ones after it,
        /// the oldest first. The composition in hand must be that commit,
        /// and the publish remote must not hold WRITE, nor may a tag or a
        /// `record: published` note name it. This repository's
        /// operation history must show WRITE visible before it became hidden.
        /// A fetched hidden write alone is not abandoned here. An incomplete
        /// history refuses the correction. With WRITE it withdraws each
        /// earlier write that WRITE replaces, directly or through the writes
        /// below it, and that the publish remote never held. An `adopt`
        /// names the write it replaces, which is withdrawn also where this
        /// repository does not hold that write's commit. Below an edit by
        /// `include`, `drop`, `advance` or `rebase`, the chain steps to the
        /// next older recorded write, which may not be the write the edit was
        /// made on: it is withdrawn only where this repository holds it and
        /// its operation history shows it abandoned here, or where a later
        /// recorded write of the branch that this repository holds is
        /// published without holding the stepped write, and this clone does
        /// not keep the stepped write visible, which needs neither its object
        /// nor its operation history. Any other write there ends the chain
        /// and stays recorded, and the cut is held against it. A write the
        /// publish remote holds, or that a tag or a `record: published` note
        /// names, ends the chain and stays recorded, and the chain ends after
        /// a write that is neither such an edit nor an `adopt` that names a
        /// write, such as a cut. The ledger keeps every event: no reader takes
        /// a withdrawn write for a write of the branch again.
        #[arg(long, value_name = "WRITE")]
        corrects: Option<String>,
        /// On a fixed release branch, record the published commit as the
        /// start of a new upstream base, with REASON for why the chain of
        /// records starts afresh. Requires `--new-base-proof`.
        ///
        /// Use it where the fork moved onto a newer upstream commit and its
        /// line was rebuilt there, so the recorded members of the old chain
        /// are no longer what the release is made of. The record holds the
        /// release to none of them: none of its members is compared with
        /// one of theirs, and no line of one is named lost. Its own member
        /// parents are read as any cut reads them, and the next ordinary
        /// cut is held to those.
        ///
        /// It is refused unless every member parent of the release stands
        /// on a newer upstream commit than the branch's newest recorded
        /// write: the one upstream commit that they all stand on must be
        /// above that write's own, and the two must differ. A member still
        /// on the old base is named and refused, and so is a member that
        /// the upstream trunk already holds, which stands where the trunk
        /// stands and of which this repository reads no line of its own.
        /// A release that merges no earlier write of the branch is refused
        /// too: without the write it leaves, there is nothing to read it
        /// against. That write is an earlier recorded write, or a release
        /// of the old chain published after the newest one that no event
        /// records: a parent that holds the newest recorded write (a
        /// descendant, the same change, a descendant of a standing rewrite
        /// of it, or a descendant of a commit of its change apart from the
        /// upstream trunk, as a release made on a rewrite of it in another
        /// clone is, but never by way of a commit that write replaced with
        /// another tree, such as the cut an `adopt` rewrote, which lacks the
        /// adopt's fix: a recorded write in every clone, and a fix by hand
        /// no event records in the clone whose operations replaced it), that
        /// the upstream trunk does not hold, and that a
        /// `record: published` note of the branch names by its full commit
        /// id (`knives notch <branch> -m "record: published ..." --evidence
        /// <full commit id>`). A tag is not enough: it names no branch. Nor
        /// is a prefix of the id, which may name another commit, or a note
        /// whose word after `record:` is not `published`, or one that asks
        /// a question (`record: published?`, `record: published?no`,
        /// `record: published ? no` and `record: published v1? no` state
        /// nothing). The
        /// record reads such a parent as the old chain's end, a carrier and
        /// no member, and names it, so no release published after the last
        /// record needs a record of its own first. Where the release merges
        /// other earlier writes too, the drift is read from the end that
        /// holds every one of them: each is a Git ancestor of that end, or
        /// a rewrite of it that changed only its metadata is. Where no end
        /// holds them all, the record is refused, naming the ends and the
        /// earlier writes. A parent that holds the newest recorded write
        /// apart from the upstream trunk's history and that no such note
        /// names is refused, naming it; one that holds it only through the
        /// trunk's history, as a branch made on a trunk that merged the
        /// release does, is a member, as on every cut. A
        /// carrier is no member, so a release whose own members all stand
        /// on the new base, merged onto the old record, passes: knives
        /// cannot tell that from a line rebuilt on the new base, and the
        /// reason and the proof link stand in the record for whoever reads
        /// it. It records the publish remote's commit of the branch, so
        /// push the release first.
        ///
        /// What stays: the refusals above, and every refusal that reads the
        /// release's own members (a line of one of them that the release
        /// lost, a file that neither they nor the trunk explain). What ends
        /// is the hold on the old chain. The record says nothing of a fix
        /// by hand of the old chain that the release drops, keeps in part
        /// or rewrites to text no parent holds, and at such a file the next
        /// cut does not hold the fix either; at a file where the release
        /// keeps it whole, the next cut holds it. The proof answers for
        /// those changes. Neither REASON nor LINK may hold a semicolon.
        ///
        /// The event says `; starts a new upstream base at <commit>; why
        /// the new base: <REASON>; proof of the earlier changes: <LINK>;
        /// the old chain's last record is <name> <commit>, which stood on
        /// <commit>`, then `; the old chain ends at <commit>, which no event
        /// records` where the release merges such an end. The old chain's
        /// entries are left as they are.
        #[arg(
            long,
            value_name = "REASON",
            value_parser = new_base_text,
            requires = "new_base_proof",
            conflicts_with_all = ["at", "corrects", "predecessor", "member", "tree"]
        )]
        new_base: Option<String>,
        /// Where the proof lives that names every change of the old base and
        /// what became of it. knives stores the link and judges no proof.
        /// Requires `--new-base`.
        #[arg(long, value_name = "LINK", value_parser = new_base_text, requires = "new_base")]
        new_base_proof: Option<String>,
    },
    /// Rebase the composition onto an upstream commit, as `jj rebase -b <release> -d <target>`.
    ///
    /// Each member branch's commits that the target's history does not hold
    /// move onto the target, and the release merge moves with them, member
    /// bookmarks and workspaces following; recorded conflict resolutions
    /// replay as ordinary rebase semantics. A member that the target's
    /// history holds does not move. The members are those `include` names:
    /// the member parents and each member the release's record keeps through
    /// its carrier, which moves with them. A published release in hand (a
    /// tag, or a `record: published` note, names its commit) is refused: cut
    /// a new dated release first. Every other release name that is pushed or
    /// published stays on its commit, and one never pushed follows its
    /// rewrite. Pushed or published earlier releases keep their names and
    /// commit ids, and every tag stays; the copies the rebase makes of them
    /// are abandoned, except one something rests on, which is kept and named.
    /// A stale rule an earlier `knives start` wrote refuses first, naming
    /// `start` as the refresh. The base is never a release parent — this is
    /// how the members change theirs. Bare, it targets the first upstream
    /// trunk commit that contains every merged pull request, then drops the
    /// members whose landed branches carry nothing more. A flat release has
    /// no base parent, so the target reaches it only through a parent on the
    /// target: a member, or a carrier (an earlier write of the release). The
    /// drop does not keep the carriers, so a carrier on the target does not
    /// count. Where no member that stays is on the target, the drop keeps the
    /// landed members that are, and says why. Where none is, it drops nothing
    /// and exits 3. With nothing merged there is no default, and which commit
    /// to move onto is a decision — a cut does not make it for you.
    ///
    /// When the move leaves the rebased tip of a member conflicted, the
    /// report names that member, by its branch or by its short commit id,
    /// with its conflicted files, and the command exits 1. The member stays
    /// in the release: resolve it on its branch. The report says "no
    /// conflicts in this release" only when neither the release nor a moved
    /// member holds a conflict. A conflicted release with no conflicted
    /// member still exits 0. A landed drop that refuses exits 3, also when a
    /// moved member is conflicted.
    ///
    /// The move is made in process, under the `immutable_heads()` rule
    /// `knives start` writes for rebases, or under the rule the checkout
    /// states: a root of the move that rule pins refuses it, and nothing is
    /// written. The rebased release, written again with its new provenance,
    /// is the write the rebase records, and the drop of landed members after
    /// it is another. Every write is made under the fork's lock but moves
    /// nothing yet; each recorded one is pushed to the publish remote as
    /// `refs/knives/edits/<full commit id>`, never forced, with the lock let
    /// go; then the rebase takes the lock again, checks everything again, and
    /// only then moves the bookmarks and appends the two ledger events, in
    /// that order. Where a push is refused, no bookmark moved, its members'
    /// among them, no event is appended, and the same command rebases again
    /// once the remote takes the push. Where the fork changed during the push
    /// (another writer moved or tagged the release, made a commit the move
    /// takes immutable, or tagged one it copies), it exits 3, names what
    /// changed, moves nothing, and the same command can run again. An
    /// operation another process made meanwhile is kept.
    Rebase {
        /// The rebase target. Bare, the first upstream trunk commit containing
        /// every merged pull request; required when nothing has merged.
        reference: Option<String>,
        /// Keep members whose pull requests landed instead of dropping them.
        #[arg(long)]
        no_drop: bool,
    },
    /// Add a branch (or commit) to the release in hand as one new parent.
    ///
    /// Nothing else changes: every other member stays at the commit the
    /// release already has. A member whose branch has advanced is not moved —
    /// that is a content change beyond including it, and `advance` is how it
    /// is asked for. Like `drop` and `advance`, the write is checked before it
    /// is made. An edit that would lose a line of a remaining member, away
    /// from any conflict that it leaves, writes nothing, names each such line
    /// with its path and member, and exits 3. A line at a conflict that the
    /// edit leaves is not counted. The edit's conflict report names the file
    /// of that conflict.
    ///
    /// Each edit (`include`, `drop`, `advance`) pushes its commit to the
    /// publish remote as `refs/knives/edits/<full commit id>`, never forced,
    /// before it moves the release and before its ledger event is appended.
    /// Where the push is refused, the release stays where it was, no event is
    /// appended, and the error names the commit, the remote, the ref and
    /// git's answer; the same command runs again once the remote takes it.
    ///
    /// The members of the release in hand, which `include`, `drop`, `advance`
    /// and `rebase` read alike, are its member parents and each member that
    /// the newest recorded write at the release's commit keeps without
    /// merging it, as the record of a release that merges one member onto
    /// its carrier keeps the carrier's members. Over such a release, every
    /// edit composes the members afresh, the kept ones among its new parents,
    /// and keeps what the release resolved over them. The branch's history
    /// past the trunk is measured against every member. A merge whose side
    /// lines those members already carry brings only the branch's own
    /// commits, and the edit names it. A merge that brings in a line none of
    /// them holds, or a release cut they do not carry, is refused (exit 3,
    /// nothing written); for such a merge the refusal lists each commit the
    /// branch brings that the release does not carry, and says to rebase the
    /// branch off the trunk.
    Include {
        /// A branch name, or any revision when no bookmark fits.
        branch: String,
        /// Why it belongs. Recorded on the release itself.
        #[arg(long)]
        why: Option<String>,
        /// Write the edit even though it loses the named lines of a
        /// remaining member. The edit names the lost lines. Its ledger event
        /// records the loss as `; lost: <path> (<member>: <n> line(s))` for
        /// each path and member, then `; why lost: <reason>`. Put the lines
        /// back by hand, then record that with `knives release adopt <name>
        /// --why <reason>`. The reason must not be empty or only whitespace.
        /// Where the edit loses no line, the flag changes nothing.
        #[arg(long, value_name = "REASON", value_parser = reason_text)]
        allow_loss: Option<String>,
    },
    /// Remove a branch's member from the release in hand.
    ///
    /// The branch and its bookmark are untouched — only the release changes. When
    /// the branch has advanced past its released parent, ancestry finds the
    /// parent; a commit id works when no bookmark does. A member the
    /// release's record keeps through its carrier is dropped as a member
    /// parent is (see `include`). The write is checked as `include`'s is.
    Drop {
        /// A branch name, or the parent's commit id when no bookmark fits.
        branch: String,
        /// Why it was dropped. Required, and recorded on the release itself:
        /// dropping shipped content without a reason is how a release becomes
        /// unexplainable later. It must hold a reason: an empty or
        /// whitespace-only value is refused.
        #[arg(long, value_parser = reason_text)]
        why: String,
        /// Write the drop even though it loses the named lines of a
        /// remaining member, as `include --allow-loss` does.
        #[arg(long, value_name = "REASON", value_parser = reason_text)]
        allow_loss: Option<String>,
    },
    /// Advance members to their branches' current tips.
    ///
    /// Moving a member is a content change, so it happens only when asked for:
    /// named branches move, and a bare `advance` moves every member whose branch
    /// has advanced. The members are those `include` names: a member the
    /// release's record keeps through its carrier moves as a member parent
    /// does. The trunk parent is `rebase`'s job.
    ///
    /// Matching a branch to its released parent is ancestry-based, which a `jj
    /// duplicate` rebuild breaks: the rebuilt tip shares no history with the
    /// commit it replaces. `--from` names that old commit directly, for exactly
    /// one branch, so the caller asserts the mapping instead of losing the
    /// release's recorded conflict resolution to a `drop` + `include`. The
    /// write is checked as `include`'s is. Each line of a member's old tip
    /// that the advance replaces with a tip built on it, which the written
    /// release lacks, is lost too: the old tip is read from its own base
    /// against the newest recorded write that lists it, so a line that write
    /// already lacked is not lost again. Where this repository does not
    /// hold that write, and neither the cut's seven-condition stand-in rule
    /// nor its same-name published supersession rule resolves it, the
    /// advance is refused, names its fetch and writes nothing, whatever
    /// `--allow-loss` gives.
    /// The event keeps every old tip this pass reads as a loss reference,
    /// whether or not it records a lost line. A conflicted path is left for
    /// a person; `adopt` reads those tips against the resolution. A tip the
    /// pass does not read, as under `--from` with a new tip that does not
    /// hold it, gets no loss reference.
    Advance {
        /// Branches to advance. Empty means every member that has advanced.
        branches: Vec<String>,
        /// The old parent commit a `jj duplicate`-rebuilt branch replaces.
        /// Requires exactly one branch; bypasses the ancestry search.
        #[arg(long)]
        from: Option<String>,
        /// Write the advance even though it loses the named lines of a
        /// remaining member, or of a member's old tip that it replaces, as
        /// `include --allow-loss` does. The event's loss references are not
        /// members; a later cut reads their lines against that write.
        #[arg(long, value_name = "REASON", value_parser = reason_text)]
        allow_loss: Option<String>,
    },
    /// Record the commit a release name holds now as its newest knives write.
    ///
    /// For a release finished by hand: its conflicts resolved, a release log
    /// renumbered, a repair made on the release commit itself. Until it is
    /// recorded, audit reads that commit as drift from the write knives
    /// recorded, and `cut`, `include`, `drop`, `advance` and `rebase` refuse
    /// to write over a hand change it carries. The commit must have the
    /// parents of the write it replaces, plus any earlier write of the same
    /// name a fast-forward push added. It must be no workspace's working copy:
    /// run `jj new 'trunk()'` in that workspace first, so an edit there cannot
    /// change the recorded commit. A commit finished by hand must also have no
    /// conflicts. It is measured against that write rebuilt on the
    /// commit's member parents (the write itself when the commit is an older
    /// recorded write), or, where this repository lacks that write or the
    /// write's own record is marked unchecked, against a fresh merge of its
    /// member parents with the release-log union: the files it resolved are
    /// reported, with the lines each member added that it no longer holds,
    /// and a file changed outside the conflicts needs `--why`. The record is
    /// a ledger event, and earlier writes of the name that nothing rests on
    /// are abandoned. It writes no commit and moves no bookmark, unless the
    /// commit's parent lines are to be written again (below). Before anything
    /// is written, the commit it records is pushed to the publish remote as
    /// `refs/knives/adopts/<full commit id>`, never forced, with the fork's
    /// lock let go; where the push is refused, nothing is written or recorded
    /// and the same command runs again once the remote takes it. After the
    /// push, adopt takes the lock again and checks everything again: where
    /// the fork changed during the push, it exits 3, names what changed,
    /// moves no bookmark and records nothing, and the same command can run
    /// again. A name the
    /// ledger records no cut of, a release cut outside knives, is recorded
    /// first with `knives release cut NAME --at <commit>`. On a fixed release
    /// branch, so is a publish remote's commit that no event records: until
    /// `knives release cut --at <commit>` records it, `adopt` and every edit
    /// refuse.
    ///
    /// For each superseded tip the replaced write keeps as a loss reference,
    /// adopt also reads its own lines from its base against the adopted
    /// tree. It reads each loss reference exactly once: a member parent of
    /// the commit by its measure of that member, a member kept through an
    /// inherited predecessor against its listing reference, and every other
    /// one as a tip, one whose rewrite the commit merges and one with no
    /// base included. Over an unchecked or absent write, the measure counts
    /// a member parent's lines against the automerge and charges none. A
    /// tip that the trunk contains and the commit's parents reach has no
    /// change of its own to read, and adopt says so (for a member parent,
    /// in the base lines it prints when it records). A tip this repository
    /// does not hold refuses the adopt.
    /// A line that write already lacks is not charged again. At a path
    /// it leaves conflicted, carry a line forward only where the tip's held
    /// reference before that write lacks it too (its newest listing write
    /// before that write, held here, or the held write that the cut's
    /// same-name published supersession rule reaches from it), and neither
    /// its merged content outside the conflict regions nor any side a region
    /// adds holds it. A region's bases do not count. Where the regions or
    /// that reference cannot be read, carry nothing forward there.
    /// Without `--allow-loss`, each remaining lost line refuses the adopt
    /// (exit 3, nothing written), naming the line. With the flag, its event
    /// records the loss as `include --allow-loss` does. The event keeps each
    /// such tip as a loss reference, not a member, also through a chain of
    /// adopts, so the next cut reads it against the adopt.
    ///
    /// A knives write that `jj describe`, `jj sign`, `jj metaedit` or a push
    /// that signs rewrote has a new commit id, with the same change, parents
    /// and tree. Run `adopt` on the machine that rewrote it, while the write
    /// is unpublished, so that another machine can read the release. It
    /// records the new commit in one event that holds no fix by hand. A
    /// conflict that the write left does not refuse it. The write is
    /// published when the publish remote holds its old commit, a tag is on
    /// that commit, or a `record: published` note names that commit. A copy
    /// of a published write is nothing to adopt. Where the write's record is
    /// marked unchecked, `adopt` measures the new commit as it measures any
    /// release that knives could not check.
    ///
    /// The commit's parent block is the lines of its message after the first
    /// line `release: <name>` and one empty line, up to the next empty line.
    /// A line of it that starts with the word `parent` is true where it reads
    /// `parent <full commit id> from <source>` and the id is one of the
    /// commit's parents, compared whole; the source is not read. jj keeps a
    /// message when it writes a commit again, so a member rewritten in
    /// place under a release leaves a line that names no parent. Where the
    /// block has a false line, or a parent has no true line, and nothing
    /// keeps the commit as it is (below), `adopt` writes the message again:
    /// the old first line as it was where it starts `release: `, whatever
    /// release it names, else `release: <name>`; an empty line; the block in
    /// parent order (each parent's true lines, else one line `parent <full
    /// commit id> from <source>`, its source a branch that holds it, else the
    /// trunk ref that reaches it, else its own 12-character id, or, for a
    /// parent that is an earlier write of the name, `<name> earlier write
    /// (carrier, not a member)`), each block line that is no parent line;
    /// then, where an empty line ended the old block, a plain empty line, also
    /// where nothing follows it, and every later paragraph of the old message
    /// byte for byte; or, with no block, an empty line and what follows a
    /// `release: ` first line, else the whole old message, where that is not
    /// empty. A false line is dropped, and every other line is kept as
    /// written; the empty line after the first line is written as a plain
    /// empty line; lines are joined with `\n`, so in a message with `\r\n`
    /// line ends each kept line keeps its `\r` and each added line has none.
    /// Where the old block ran to the end of the message, or the old message
    /// had no block and nothing after it to keep, the new message ends in `\n`
    /// where the old one did. The new commit has the old one's tree, conflicts
    /// included, its parents and its change. The bookmark moves to it, and
    /// each descendant of the old commit is written again on it, under a new
    /// commit id, as under `jj describe`. `adopt` records the new commit and
    /// names each line dropped, added and kept, the `release: <name>` line it
    /// writes first among those added. The newest recorded write itself is
    /// adopted this way too, where it would otherwise be nothing to adopt.
    /// While a workspace's working copy rests on a descendant of the commit,
    /// `adopt` refuses the rewrite, writes nothing and exits 3: run `jj new
    /// 'trunk()'` there first. A published commit (the publish remote holds
    /// it, a tag is on it, or a `record: published` note names it), and one
    /// that jj's default rule holds immutable (a tag on a commit above it,
    /// say), keeps its message: `adopt` names each false line on stderr with
    /// the reason, and records the commit as it is or, for the newest recorded
    /// write itself, finds nothing to adopt. The exit does not change.
    Adopt {
        /// The release name. Defaults to the release in hand.
        reference: Option<String>,
        /// Why the commit changes files the conflicts did not touch. Recorded
        /// in adopt's ledger event. It must hold a reason: an empty or
        /// whitespace-only value is refused.
        #[arg(long, value_parser = reason_text)]
        why: Option<String>,
        /// Record the named lines lost from superseded tips that the replaced
        /// write keeps as loss references, as `include --allow-loss` records
        /// a loss: `; lost: <path> (<member>: <n> line(s))` for each path
        /// and member, then `; why lost: <reason>`. The reason must not be
        /// empty or only whitespace. Where none are lost, the flag changes
        /// nothing. It is separate from `--why`, which explains changes
        /// beyond the baseline's conflicts.
        #[arg(long, value_name = "REASON", value_parser = reason_text)]
        allow_loss: Option<String>,
    },
    /// Record the release-claim holder's decision that one file of one cut
    /// commit carries the fixes by hand that the cut leaves undecided there.
    ///
    /// A cut that cannot read whether it carries a fix by hand at a file
    /// leaves the file undecided and refuses, and no flag lets it go ahead
    /// (`--allow-drop` and `--allow-loss` do not). Once a review rules the
    /// file correct, the release-claim holder records that here: one ledger event
    /// of RELEASE, with the owner and email as every event records them, the
    /// review as its evidence, and the file bound by its path, whole, the
    /// full commit id of COMMIT and the SHA-256 of the file's exact bytes at
    /// COMMIT, which knives reads from the commit itself (the event's
    /// `decided_files`; an older knives ignores it). Where COMMIT cannot be
    /// read, or PATH is not one resolved regular file there (absent, a
    /// directory, a symlink or a conflict), it refuses (exit 3) and writes
    /// nothing; a RELEASE that is no release of the fork is a usage error
    /// (exit 2).
    ///
    /// A cut of RELEASE at exactly COMMIT that leaves the file undecided,
    /// for any cause, then reads it as carried, and only while the file's
    /// bytes there have that SHA-256: a record whose SHA-256 is not the
    /// file's decides nothing, and the refusal says so. Nothing else
    /// changes: a file the cut lacks stays lacked, and a record decides no
    /// other file, no other commit and no other release, and nothing for an
    /// `adopt` or an edit. The undecided refusal of a cut that records a
    /// commit gives this command with its commit and file filled in, where
    /// the commit holds the file as one regular file. It writes no commit and
    /// moves no bookmark; like every release write, it pulls the ledger first
    /// and writes under the fork's lock.
    Decide {
        /// The release the cut records: its dated release name, or the
        /// configured fixed release branch.
        release: String,
        /// The cut's commit; the record keeps its full commit id.
        #[arg(long, value_name = "COMMIT")]
        at: String,
        /// The file, a repository path, `/`-separated.
        #[arg(long, value_name = "PATH")]
        path: String,
        /// A link to the review that rules the file correct: the record's
        /// evidence. It must not be blank.
        #[arg(long, value_name = "LINK", value_parser = evidence_token)]
        evidence: String,
        /// Decide a new file created only in this cut's merge resolution.
        /// It does not decide any fix by hand.
        #[arg(long)]
        resolution_only: bool,
    },
    /// The release's parents, or whether a revision's content is carried.
    ///
    /// Bare: count, commits, and who still holds each parent — the repository's
    /// own parent list, never `^parent` lines in prose. `--verify` reads each
    /// member's own lines in the release and names each line the release
    /// lacks, with its path. A member's own lines are the lines that its
    /// change adds and removes, from its fork point with the upstream trunk
    /// to its tip. A revision that the upstream trunk contains is read from
    /// where the trunk took it in. Where a merge commit took it in, that is
    /// its fork point with the first parent of that merge. Where it is on
    /// the trunk's first-parent line, that is the newest commit of that line
    /// below it that the release holds. A release that reaches the revision
    /// carries it. A member reads inconclusive only where the release, or the
    /// member's tip, holds an unresolved conflict in one of its paths and the
    /// release lacks nothing else of it. `--verify` also reads the release
    /// commit's parent block: the lines of its message after `release:
    /// <name>` and an empty line, up to the next empty line. It names each
    /// line there that starts with the word `parent` and names none of the
    /// commit's parents as `parent <full commit id> from <source>`. Where it
    /// reads a one-parent release's members from the merge below it, it
    /// reads that merge's block too. A false line exits 1, and a problem
    /// still exits 3.
    /// The JSON field `false_parent_lines` is always present, and empty
    /// without `--verify`. `--carries REV` asks the other
    /// direction: is REV's content carried — by REF when one is given,
    /// otherwise by every live release and the upstream trunk before any
    /// superseded cut (the rigorous "is this safe to delete"; grep answers a
    /// different question). A release that reaches REV carries it where the
    /// release holds every line of REV's own change, read as `--verify`
    /// reads it; where the release lacks a line, or holds one only by its
    /// words, or either holds an unresolved conflict there, a person judges.
    /// Where a release does not reach REV, and against the upstream trunk,
    /// ancestry and a replay of REV decide.
    /// `--census` asks that of every maintained branch at once.
    Members {
        /// The release ref to inspect. Defaults to the release in hand. With
        /// `--carries`, the one target to check instead of every target.
        reference: Option<String>,
        /// Read each member's own lines in the release, from the member's fork
        /// point with the upstream trunk. Name each line the release lacks and
        /// each line it holds only by its words. Name each false parent line
        /// in the message of the release commit, and of the merge below a
        /// one-parent release; a false parent line exits 1.
        #[arg(long, conflicts_with = "carries")]
        verify: bool,
        /// A branch name, or any revision when no bookmark fits.
        #[arg(long, value_name = "REV")]
        carries: Option<String>,
        /// Every maintained branch against the live releases and upstream trunk;
        /// superseded releases only after a complete, everywhere-not-carried
        /// primary matrix. Answers "what would deleting this lose".
        #[arg(long, conflicts_with_all = ["reference", "verify", "carries"])]
        census: bool,
        /// Skip pull request lookups during a census; the orphan test then reports unknown.
        // `requires` alone does not keep this beside `--census`: clap waives a
        // required argument when a present one conflicts with it, so
        // `--carries x --no-github` would parse. The conflicts state the rule
        // in the direction clap enforces.
        #[arg(long, requires = "census", conflicts_with_all = ["reference", "verify", "carries"])]
        no_github: bool,
    },
    /// Reap superseded dated cuts: forget their bookmarks everywhere, abandon their commits
    /// unless a rule below keeps them. The remote is never touched.
    ///
    /// Runs automatically after every cut; exists standalone for pre-knives repos carrying
    /// years of historical refs. A later fetch re-materializes forgotten refs as untracked;
    /// re-run to clear them. Under the fork's `immutable_heads()` (which `knives start` writes)
    /// untracked refs pin nothing for `jj rebase`, so reaping is tidiness, never an unlock.
    ///
    /// Keeps every superseded cut while the live one still carries conflicts: the previous
    /// cut is the only record of how they were last resolved.
    ///
    /// Keeps a superseded cut, refs and all, while something rests on it: a workspace's
    /// working copy on it or above it, empty or not, or any other descendant, on the cut, on
    /// a commit an edit wrote under its name, or on a rewrite of either. Exits 1 and names
    /// what rests on it; the next reap after that moves on retires it. A cut a tag, an
    /// untracked remote bookmark or a local bookmark of another name (`keep/…`) still names
    /// has its refs forgotten and its commit kept, exit 0. `--json` prints one document.
    ///
    /// Keeps a superseded name that a live release claim holds (`knives start <name>`),
    /// exit 1. Its line names the holder and `knives finish <name>`, which releases the
    /// claim. When it cannot read the claims, it keeps every superseded name and says so.
    Reap,
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::*;
    use crate::config::test_support::{EnvironmentGuard, environment_lock};
    use clap::CommandFactory as _;

    #[test]
    fn a_machine_format_is_chosen_for_an_agent_and_text_for_a_person() {
        let _lock = environment_lock();
        let environment = EnvironmentGuard::capture(&["KNIVES_OWNER"]);
        // Agents were grepping human output to count findings by detector. Explicit
        // flags win; otherwise the environment decides.
        assert_eq!(
            output_format(true, false),
            Output::Json,
            "--json is explicit"
        );
        assert_eq!(
            output_format(false, true),
            Output::Text,
            "--text is explicit"
        );
        // Neither flag: the environment decides, and this tool's own plugin exports
        // `KNIVES_OWNER` into every agent shell, so it is a direct signal rather than a
        // guess about terminals.
        environment.set("KNIVES_OWNER", "someone");
        assert_eq!(
            output_format(false, false),
            Output::Toon,
            "an agent shell gets the machine default"
        );
        assert_eq!(
            output_format(false, true),
            Output::Text,
            "--text still wins there"
        );
    }

    #[test]
    fn the_parser_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn gh_passthrough_keeps_ghs_own_flags_after_the_separator() {
        // Given: a gh invocation whose flags collide with our globals (--json).
        let cli = Cli::try_parse_from([
            "knives",
            "gh",
            "--",
            "pr",
            "list",
            "--json",
            "state",
            "-R",
            "acme/work",
        ])
        .expect("parse");
        // Then: everything after -- arrives verbatim, and OUR json flag is unset.
        let Command::Gh { args } = cli.command else {
            panic!("parsed into the wrong command");
        };
        assert_eq!(
            args,
            vec!["pr", "list", "--json", "state", "-R", "acme/work"]
        );
        assert!(!cli.json, "gh's --json leaked into the global flag");
    }

    #[test]
    fn gh_without_the_separator_takes_no_arguments() {
        // Given: a gh invocation without its required separator.
        // When / Then: clap refuses to guess where its arguments begin.
        assert!(Cli::try_parse_from(["knives", "gh", "pr", "list"]).is_err());
    }

    #[test]
    fn every_designed_command_is_reachable() {
        // Given: the command surface from the design, with minimum arguments
        let invocations: Vec<Vec<&str>> = vec![
            vec!["knives", "register"],
            vec!["knives", "hook", "claude-code"],
            vec!["knives", "repos"],
            vec!["knives", "sync", "--all"],
            vec!["knives", "preflight"],
            vec!["knives", "status"],
            vec!["knives", "pushed"],
            vec!["knives", "pushed", "feat/alpha", "--repo", "demo"],
            vec!["knives", "audit"],
            vec!["knives", "audit", "demo", "--no-github"],
            vec!["knives", "audit", "--all"],
            vec!["knives", "start", "a-branch"],
            vec!["knives", "finish", "a-branch"],
            vec!["knives", "release"],
            vec!["knives", "release", "cut"],
            vec!["knives", "release", "cut", "2026-08-01"],
            vec!["knives", "release", "rebase"],
            vec!["knives", "release", "reap"],
            vec!["knives", "release", "include", "feat/x"],
            vec!["knives", "release", "drop", "feat/y", "--why", "because"],
            vec!["knives", "release", "advance"],
            vec!["knives", "release", "advance", "feat/x"],
            vec!["knives", "release", "adopt"],
            vec![
                "knives",
                "release",
                "adopt",
                "release/2026-08-01",
                "--why",
                "renumbered",
            ],
            vec!["knives", "release", "members"],
            vec!["knives", "release", "members", "--carries", "x"],
            vec!["knives", "release", "members", "r", "--carries", "x"],
            vec!["knives", "release", "members", "--census"],
            vec!["knives", "depends", "a-branch", "--on", "other#1"],
            vec!["knives", "depends", "a-branch", "--forget", "other#1"],
            vec![
                "knives", "depends", "a-branch", "--forget", "other#1", "--on", "o/r#1",
            ],
            vec!["knives", "track", "a-branch", "--pr", "7"],
            vec!["knives", "notch"],
            vec!["knives", "notch", "feat/alpha"],
            vec!["knives", "notch", "feat/alpha", "-m", "superseded"],
            vec!["knives", "notch", "--pr", "1157"],
            vec!["knives", "notch", "release/2026-08-15", "--repo", "a-repo"],
            vec!["knives", "ledger", "sweep"],
            vec!["knives", "ledger", "migrate"],
            vec!["knives", "gh", "--", "pr", "list"],
        ];
        // When / Then: each parses
        for argv in invocations {
            assert!(
                Cli::try_parse_from(&argv).is_ok(),
                "failed to parse {argv:?}"
            );
        }
    }

    #[test]
    fn members_keeps_the_census_apart_from_a_target_a_replay_and_a_revision() {
        // Given: the parser is asked for two of the `members` questions at once,
        // or for `--no-github` beside anything but `--census`.
        let rejected: Vec<Vec<&str>> = vec![
            vec!["knives", "release", "members", "--verify", "--carries", "x"],
            vec!["knives", "release", "members", "--verify", "--census"],
            vec!["knives", "release", "members", "r", "--census"],
            vec!["knives", "release", "members", "--carries", "x", "--census"],
            vec!["knives", "release", "members", "--no-github"],
            vec![
                "knives",
                "release",
                "members",
                "--carries",
                "x",
                "--no-github",
            ],
            vec!["knives", "release", "members", "--verify", "--no-github"],
            vec!["knives", "release", "members", "r", "--no-github"],
        ];
        for argv in rejected {
            // Then: clap refuses rather than letting the dispatcher pick one.
            assert!(
                Cli::try_parse_from(&argv).is_err(),
                "parsed an incompatible members invocation: {argv:?}"
            );
        }
        assert!(
            Cli::try_parse_from(["knives", "release", "members", "--census", "--no-github"])
                .is_ok()
        );
    }

    #[test]
    fn sync_can_skip_forge_lookups() {
        assert!(Cli::try_parse_from(["knives", "sync", "--no-github"]).is_ok());
    }

    #[test]
    fn notch_rejects_evidence_without_a_message_or_nonblank_content() {
        assert!(
            Cli::try_parse_from(["knives", "notch", "feat/a", "-m", "x", "--pr", "7"]).is_ok(),
            "a write with an explicit pull-request stamp did not parse"
        );
        assert!(
            Cli::try_parse_from(["knives", "notch", "feat/a", "--evidence", "06d778b9"]).is_err(),
            "evidence with nothing to attach it to parsed"
        );
        assert!(
            Cli::try_parse_from([
                "knives",
                "notch",
                "feat/a",
                "-m",
                "x",
                "--disposition",
                "ruled-out",
                "--evidence",
                "   ",
            ])
            .is_err(),
            "blank disposition evidence parsed"
        );
        // And: a repo-level note needs no subject, so the model's absent subject
        // is reachable.
        assert!(Cli::try_parse_from(["knives", "notch", "-m", "the fork needs a cut"]).is_ok());
    }

    #[test]
    fn adopt_and_drop_refuse_a_why_that_holds_no_reason() {
        // Given: each verb with an empty and a whitespace-only `--why`.
        for blank in ["", "   ", " \t\n"] {
            for argv in [
                vec!["knives", "release", "adopt", "--why", blank],
                vec!["knives", "release", "drop", "feat/y", "--why", blank],
            ] {
                // When / Then: the parser refuses it, naming the flag.
                let error = Cli::try_parse_from(&argv)
                    .map(|_| ())
                    .expect_err("a blank why parsed");
                assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
                assert!(error.to_string().contains("--why"), "{argv:?}: {error}");
            }
        }
        // And: a real reason parses, padded or not.
        assert!(
            Cli::try_parse_from(["knives", "release", "adopt", "--why", " renumbered "]).is_ok()
        );
        assert!(
            Cli::try_parse_from(["knives", "release", "drop", "feat/y", "--why", "not ready"])
                .is_ok()
        );
    }

    #[test]
    fn notch_accepts_only_the_terminal_disposition_vocabulary() {
        for disposition in ["merged-elsewhere", "withdrawn", "ruled-out"] {
            assert!(
                Cli::try_parse_from([
                    "knives",
                    "notch",
                    "feat/a",
                    "-m",
                    "x",
                    "--evidence",
                    "aabbccddeeff",
                    "--disposition",
                    disposition,
                ])
                .is_ok(),
                "{disposition} did not parse"
            );
        }
        assert!(
            Cli::try_parse_from([
                "knives",
                "notch",
                "feat/a",
                "-m",
                "x",
                "--evidence",
                "aabbccddeeff",
                "--disposition",
                "needs-review",
            ])
            .is_err(),
            "an unrecognized disposition parsed"
        );
    }

    #[test]
    fn notch_events_and_dispositions_are_mutually_exclusive_read_modes() {
        assert!(
            Cli::try_parse_from(["knives", "notch", "--events", "--dispositions"]).is_err(),
            "the parser accepted incompatible chronology selectors"
        );
    }

    #[test]
    fn track_fork_only_parses_without_a_pull_request_number() {
        // Marking a branch as deliberately having no upstream pull request must
        // not demand one.
        assert!(Cli::try_parse_from(["knives", "track", "a-branch", "--fork-only"]).is_ok());
    }

    #[test]
    fn an_unknown_command_is_rejected() {
        assert!(Cli::try_parse_from(["knives", "definitely-not-a-command"]).is_err());
    }

    #[test]
    fn exit_codes_are_distinct_and_success_is_zero() {
        assert_eq!(Exit::Ok.code(), 0);
        let codes = [Exit::Ok, Exit::Findings, Exit::Usage, Exit::Incomplete].map(Exit::code);
        let mut unique = codes.to_vec();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 4);
    }
}
