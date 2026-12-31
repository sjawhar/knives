//! `knives release decide`: record the release-claim holder's decision that one
//! file of one cut commit carries the fixes by hand that the cut leaves
//! undecided there.
//!
//! A cut reads whether it carries each fix by hand file by file, and a file
//! whose carriage nothing there reads is undecided: the cut refuses, and no
//! flag lets it go ahead ([`release::CompositionCheck::undecided_fixes`]). A
//! person who reviews that file and rules it correct records the ruling
//! here, as one ledger event of the release: its owner and email as every
//! event records them, the review as its evidence, and the file bound by its
//! path, the cut's full commit id and the SHA-256 of the file's exact bytes
//! at that commit, which this command reads from the commit itself
//! ([`knives::ledger::DecidedFile`]). A cut of that release at that commit
//! then reads that file as carried where it finds it undecided, and only
//! while the file there holds those bytes
//! ([`release::apply_decision_records`]).
//!
//! The record is no release write: it writes no commit, moves no bookmark
//! and publishes nothing, and no reader of a release's writes reads it as
//! one, since its text starts with neither `cut ` nor `edited `. Like every
//! release write, it pulls the ledger first and refuses on what the pull or
//! the read could not bring ([`release::pulled_ledger`]), and it reads the
//! commit and appends its event under the fork's lock.

use knives::{say as println, say_err as eprintln};

use knives::bind::Fork;
use knives::cli::Exit;
use knives::commands::claim::Bound;
use knives::commands::release;
use knives::ids::{CommitId, RepoName};
use knives::jj::Repo;
use knives::ledger::{DecidedFile, Draft, inline_human_text, problem_human_text};
use knives::store::ForkLock;

use super::scribe_for;

/// Record that `path` at the commit `at` names carries the fixes by hand
/// that a cut of `release` at that commit leaves undecided there, with
/// `evidence`, the review that rules it correct.
///
/// A `release` that is no release of the fork is a usage error. A commit
/// this repository cannot read, and a path that is not one resolved regular
/// file at it, are refused (exit 3), and nothing is written.
pub(crate) fn run_release_decide(
    fork: &Fork<'_>,
    (release, at, path, evidence): (&str, &str, &str, &str),
    resolution_only: bool,
    bound: Bound<'_>,
) -> anyhow::Result<Exit> {
    let repo = &fork.name;
    if let Some(exit) = refuse_foreign_release(fork, release) {
        return Ok(exit);
    }
    let (_, problems) = release::pulled_ledger(fork, bound.registry)?;
    if !problems.is_empty() {
        let shown: Vec<String> = problems
            .iter()
            .map(|problem| problem_human_text(problem))
            .collect();
        println!(
            "{repo}: decide not recorded; the ledger could not be read whole: {}",
            shown.join("; ")
        );
        return Ok(Exit::Incomplete);
    }
    let _lock = ForkLock::acquire(&fork.upstream)?;
    let opened = Repo::open(&fork.checkout.path)?;
    let refusing = |at: &str| {
        format!(
            "{repo}: refusing to decide {} at {}",
            inline_human_text(path),
            inline_human_text(at)
        )
    };
    let Ok(commit) = opened.resolve_commit(at) else {
        println!(
            "{}: this repository cannot read that commit; nothing was recorded",
            refusing(at)
        );
        return Ok(Exit::Incomplete);
    };
    let bytes = match opened.file_bytes(&commit, path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            println!(
                "{}: it is not one regular file there (absent, a directory, a symlink or a \
                 conflict), so it has no bytes to bind; nothing was recorded",
                refusing(commit.short())
            );
            return Ok(Exit::Incomplete);
        }
        Err(error) => {
            println!(
                "{}: its bytes there cannot be read ({}); nothing was recorded",
                refusing(commit.short()),
                problem_human_text(&error.to_string())
            );
            return Ok(Exit::Incomplete);
        }
    };
    let sha256 = release::sha256_hex(&bytes);
    let file = DecidedFile {
        path: path.to_owned(),
        sha256: sha256.clone(),
        cut: commit.as_str().to_owned(),
    };
    let (decided_files, resolution_files, text) = if resolution_only {
        (
            Vec::new(),
            vec![file],
            format!(
                "decided {release} at {}: {path} (sha256 {sha256}) is a reviewed new file of the \
                 cut's resolution",
                commit.as_str()
            ),
        )
    } else {
        (
            vec![file],
            Vec::new(),
            decision_text((release, &commit), (path, &sha256)),
        )
    };
    let draft = Draft {
        evidence: vec![evidence.to_owned()],
        decided_files,
        resolution_files,
        ..Draft::event(Some(release), text, None)
    };
    scribe_for(fork, bound)?.record(&draft)?;
    report_recorded(
        repo,
        (release, path, evidence),
        (&commit, &sha256),
        resolution_only,
    );
    Ok(Exit::Ok)
}

/// Confirm on stdout that `knives release decide` recorded its decision of
/// `path` at `commit`, whose bytes have `sha256`, for `release` with
/// `evidence`: a reviewed resolution-only new file, or a fix-by-hand
/// decision.
fn report_recorded(
    repo: &RepoName,
    (release, path, evidence): (&str, &str, &str),
    (commit, sha256): (&CommitId, &str),
    resolution_only: bool,
) {
    let (release, path) = (inline_human_text(release), inline_human_text(path));
    if resolution_only {
        println!(
            "{repo}: recorded the decision that {path} at {} is a reviewed new file of the cut's \
             resolution: sha256 {sha256}, evidence {}; it decides only that file at that commit \
             while it holds these bytes; nothing was committed",
            commit.short(),
            inline_human_text(evidence),
        );
    } else {
        println!(
            "{repo}: recorded the decision that {path} at {} carries the fixes by hand a cut of \
             {release} there leaves undecided: sha256 {sha256}, evidence {}; a cut of {release} at \
             {} reads that file so while it holds these bytes; nothing was committed",
            commit.short(),
            inline_human_text(evidence),
            commit.short()
        );
    }
}

/// The text of the decision event that binds `path`, whose bytes at
/// `commit` have `sha256`, for `release`: `decided <release> at <commit>:
/// <path> (sha256 <hex>) carries each fix by hand that a cut of it at that
/// commit leaves undecided there`. The release, the commit and the path are
/// kept raw, as an event keeps them.
fn decision_text((release, commit): (&str, &CommitId), (path, sha256): (&str, &str)) -> String {
    format!(
        "decided {release} at {}: {path} (sha256 {sha256}) carries each fix by hand that a cut of \
         it at that commit leaves undecided there",
        commit.as_str()
    )
}

/// Refuse, as a usage error, a `name` that is no release of any series of
/// the fork: `Some(Usage)` after refusing, naming the shape of the releases
/// of each series, the default one first. A decision record is of one
/// release, and one of another name would decide nothing.
fn refuse_foreign_release(fork: &Fork<'_>, name: &str) -> Option<Exit> {
    let series = fork.entry.all_series();
    if series
        .iter()
        .any(|series| series.release_scheme().owns(name))
    {
        return None;
    }
    let shapes: Vec<String> = series
        .iter()
        .map(|series| series.release_scheme().cut_shape())
        .collect();
    eprintln!(
        "{}: {} is no release of any series of this fork, whose releases are named {}; a \
         decision record is of one release",
        fork.name,
        inline_human_text(name),
        shapes.join(" or ")
    );
    Some(Exit::Usage)
}
