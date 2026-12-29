//! `knives notch`: read what happened here, or add to it.
//!
//! Two moods on one command, split by `-m`, because reading and writing the same
//! record are the same act from opposite ends. Reading is intentional: nothing
//! injects notches into a session, so the bare form has to answer the question an
//! agent actually has — what happened in this fork lately — rather than making
//! them name a subject they do not know yet.

use crate::bind::Fork;
use crate::cli::Exit;
use crate::commands::claim::{Bound, current_identity};
use crate::ids::{BookmarkRef, BranchName, BranchTarget, RepoName, short_id};
use crate::ledger::{
    Anchoring, Draft, Entry, EntryClass, Filter, Kind, Ledger, LedgerError, Scribe, VerifyFlag,
    body_human_text, inline_human_text, select, verify_entries,
};
use crate::store::{Store, default_state_path};

/// How many entries a bare read shows.
///
/// A cap on the unfiltered view only: a reader who named a subject or a pull
/// request asked for that chronology and gets all of it.
const RECENT: usize = 20;

/// Machine-event summary appended to a bare human discovery read.
#[derive(Debug, serde::Serialize)]
pub struct EventsFold {
    pub count: usize,
    pub newest_ts: String,
    pub newest_text: String,
}

#[derive(Debug, serde::Serialize)]
#[serde(untagged)]
pub enum Report {
    Read {
        repo: String,
        entries: Vec<Entry>,
        matched: usize,
        /// `"commit"` where the selector was read as a commit id rather than
        /// as a subject ([`commit_selector`]), so a reader can tell which
        /// question was answered. Absent for a subject read.
        #[serde(skip_serializing_if = "Option::is_none")]
        read_by: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        events: Option<EventsFold>,
        /// Each entry or statement this knives reads only in part
        /// ([`crate::ledger::Ledger::read`]), and each directory of entries
        /// no fork is kept under ([`crate::ledger::unclaimed_problems`]):
        /// this fork's ledger may be read without entries that belong to it.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        problems: Vec<String>,
    },
    Written {
        #[serde(skip)]
        repo: String,
        /// Boxed: an [`Entry`] is far larger than this enum's other variants,
        /// and an unboxed one would make every `Report` that size.
        wrote: Box<Entry>,
    },
    Verified {
        repo: String,
        checked: usize,
        flags: Vec<VerifyFlag>,
        /// Each entry or statement the read under the check could read only
        /// in part ([`crate::ledger::Ledger::read`]): an entry left out is
        /// one whose evidence went unchecked.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        problems: Vec<String>,
    },
}

/// What one invocation asks for.
#[derive(Debug)]
pub struct Request<'a> {
    pub fork: &'a Fork<'a>,
    /// The registry the fork was resolved from, and the fork the current
    /// directory is inside, by the name its claims are kept under: a read
    /// checks the ledger root for entries none of the registry's forks is
    /// kept under; a write derives its author from both.
    pub bound: Bound<'a>,
    pub subject: Option<&'a str>,
    /// Present for a write, absent for a read.
    pub message: Option<&'a str>,
    pub evidence: &'a [String],
    pub pr: Option<u64>,
    pub disposition: Option<&'a str>,
    pub dispositions: bool,
    pub events: bool,
    pub verify: bool,
}

pub fn render(report: &Report) -> String {
    match report {
        Report::Written { repo, wrote } => wrote_line(repo, wrote),
        Report::Verified {
            repo,
            flags,
            problems,
            ..
        } => {
            let mut lines: Vec<String> = if flags.is_empty() {
                vec![format!("{repo}  no evidence flags")]
            } else {
                flags
                    .iter()
                    .map(|flag| {
                        let subject = flag
                            .subject
                            .as_deref()
                            .map_or_else(|| "(this repo)".to_owned(), inline_human_text);
                        format!(
                            "{repo}  {}  {subject}  {}",
                            inline_human_text(&flag.ts),
                            inline_human_text(&flag.what)
                        )
                    })
                    .collect()
            };
            lines.extend(
                problems
                    .iter()
                    .map(|problem| format!("!! {}", crate::ledger::problem_human_text(problem))),
            );
            lines.join("\n")
        }
        Report::Read {
            repo,
            entries,
            matched,
            read_by,
            events,
            problems,
        } => {
            // A problem names a file from disk or another machine's ref.
            let flagged = problems
                .iter()
                .map(|problem| format!("!! {}", crate::ledger::problem_human_text(problem)));
            let asked = read_by.map_or(String::new(), |how| format!(" read by {how}"));
            if entries.is_empty() && events.is_none() {
                return std::iter::once(format!("{repo}  no notches yet{asked}"))
                    .chain(flagged)
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            let mut lines = vec![format!("{repo}  {matched} notch(es){asked}")];
            if *matched > entries.len() {
                lines.push(format!(
                    "  showing the newest {} of {}",
                    entries.len(),
                    matched
                ));
            }
            for entry in entries {
                lines.push(format!(
                    "  {}  {:<5}  {}",
                    inline_human_text(&entry.ts),
                    entry.kind,
                    heading(entry)
                ));
                lines.push(format!(
                    "    {}",
                    body_human_text(&entry.text).replace('\n', "\n    ")
                ));
                if !entry.evidence.is_empty() {
                    let evidence: Vec<String> = entry
                        .evidence
                        .iter()
                        .map(|item| inline_human_text(item))
                        .collect();
                    lines.push(format!("    evidence  {}", evidence.join(", ")));
                }
            }
            if let Some(events) = events {
                lines.push(format!(
                    "  + {} machine event(s), newest: {} {}",
                    events.count,
                    inline_human_text(&events.newest_ts),
                    inline_human_text(&events.newest_text)
                ));
            }
            lines.extend(flagged);
            lines.join("\n")
        }
    }
}

/// Subject, anchor and stated pull request on one line, each omitted when absent.
fn heading(entry: &Entry) -> String {
    let subject = entry
        .subject
        .as_deref()
        .map_or_else(|| "(this repo)".to_owned(), inline_human_text);
    let mut parts = vec![subject];
    if let Some(anchor) = &entry.anchor {
        parts.push(format!("@{}", short_id(&inline_human_text(anchor))));
    }
    if let Some(number) = entry.pr {
        parts.push(format!("#{number}"));
    }
    if let Some(disposition) = &entry.disposition {
        parts.push(format!("[{}]", inline_human_text(disposition)));
    }
    parts.join("  ")
}

fn wrote_line(repo: &str, entry: &Entry) -> String {
    let subject = entry
        .subject
        .as_deref()
        .map_or_else(|| format!("{repo} itself"), inline_human_text);
    entry.anchor.as_deref().map_or_else(
        || format!("notched {subject}"),
        |anchor| {
            format!(
                "notched {subject} at {}",
                short_id(&inline_human_text(anchor))
            )
        },
    )
}

/// What `entry`'s anchor misses, for its writer: the subject resolves to no
/// commit here, or a remote holds it at another commit than the one the
/// anchor took. `None` when the entry's evidence named the anchor, when every
/// ref of the subject holds the anchor, and for an entry about the repository
/// or a pull request, which no ref anchors.
///
/// A warning, never a refusal: the entry is written either way, as every
/// other unresolvable anchor leaves an entry valid ([`Entry::anchor`]). Where
/// a remote holds the subject, the line says to name the head with
/// `--evidence`, which anchors the next note there.
fn anchor_warning(entry: &Entry, anchoring: &Anchoring) -> Option<String> {
    let subject = entry
        .subject
        .as_deref()
        .filter(|subject| !subject.starts_with('#'))?;
    if entry.anchor_ref.is_some() {
        return None;
    }
    if let Some(lock) = &anchoring.ref_lock {
        return Some(format!(
            "Knives could not resolve {}, so this note has no anchor. {}",
            inline_human_text(subject),
            crate::ref_lock::Advice(lock)
        ));
    }
    // A remote's name is read from the checkout's configuration.
    let elsewhere: Vec<String> = anchoring
        .tips
        .iter()
        .filter_map(|(reference, tip)| match reference {
            BookmarkRef::Remote { remote, .. } if entry.anchor.as_deref() != Some(tip.as_str()) => {
                Some(format!(
                    "on {} at {}",
                    inline_human_text(remote.as_str()),
                    tip.short()
                ))
            }
            _ => None,
        })
        .collect();
    let shown = inline_human_text(subject);
    let hint = "name the head it is about with --evidence to anchor it there";
    match (entry.anchor.as_deref(), elsewhere.is_empty()) {
        (Some(_), true) => None,
        (Some(anchor), false) => {
            let anchor = short_id(anchor);
            Some(format!(
                "{shown} is at {anchor} here but {}, so this note is anchored at {anchor}; {hint}",
                elsewhere.join(" and ")
            ))
        }
        (None, false) => Some(format!(
            "{shown} resolves to no commit here but is {}, so this note has no anchor; {hint}",
            elsewhere.join(" and ")
        )),
        (None, true) => Some(format!(
            "{shown} resolves to no commit here, so this note has no anchor"
        )),
    }
}

fn pr_subject(subject: Option<&str>) -> Option<u64> {
    subject?.strip_prefix('#')?.parse().ok()
}

/// The selector read as a commit id: hexadecimal, and long enough that a
/// branch of that name would be a strange one.
///
/// A ledger keeps entries under a subject, so a commit id given as the
/// selector matched nothing and the read printed `matched: 0`. A reader
/// cannot tell that from a commit nobody has written about, which is why
/// this exists rather than a hint in the prose.
fn commit_selector(subject: Option<&str>) -> Option<&str> {
    const SHORTEST: usize = 7;
    const LONGEST: usize = 40;
    let selector = subject?;
    (selector.len() >= SHORTEST
        && selector.len() <= LONGEST
        && selector.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then_some(selector)
}

/// Whether `entry` names `commit`: as its anchor, in its evidence, or as the
/// subject itself. The match runs BOTH ways, because the reader's selector
/// and the recorded value are each as long as whoever wrote them chose: a
/// log prints 7 or 12 characters, a ledger entry often holds all 40. A
/// one-directional test answers "no entry names it" when the entry holds the
/// shorter form of the very commit asked about. The shorter of the two must
/// still be 12 characters, or as long as the selector when that is shorter,
/// so a short value cannot name half the repository; this is the floor
/// `release_cut::names_commit` already uses. Case is ignored, because a
/// person may type either.
fn names_commit(entry: &Entry, commit: &str) -> bool {
    let named = |candidate: &str| {
        // Both sides must read as a commit id. Without this, the two-way
        // prefix compare below answers yes for any recorded value that
        // merely BEGINS with the id: a note whose subject is
        // `<id>-release` is about a release, not about that commit, and
        // reporting it as a match tells the reader the ledger holds an
        // entry for a commit nobody wrote about.
        if candidate.is_empty()
            || commit.is_empty()
            || !candidate.bytes().all(|byte| byte.is_ascii_hexdigit())
            || candidate.len() < commit.len().min(12)
        {
            return false;
        }
        // No slicing. A recorded value is whatever the writer put there,
        // and a byte index into text that is not ASCII cuts a character in
        // half and stops the process. `starts_with` both ways gives the
        // same answer for every hexadecimal id and cannot panic, which is
        // what `release_cut::names_commit` does.
        let lower_candidate = candidate.to_ascii_lowercase();
        let lower_commit = commit.to_ascii_lowercase();
        lower_candidate.starts_with(&lower_commit) || lower_commit.starts_with(&lower_candidate)
    };
    entry.anchor.as_deref().is_some_and(named)
        || entry.subject.as_deref().is_some_and(named)
        || entry.evidence.iter().any(|item| named(item))
}

/// Which entry class a request asks for, shared by the read and by
/// `--verify` so that both answer about the same entries. A verify that
/// checks entries the read does not show reports a count the reader cannot
/// account for.
const fn requested_class(request: &Request<'_>) -> Option<EntryClass> {
    if request.events {
        Some(EntryClass::Event)
    } else if request.dispositions {
        Some(EntryClass::Disposition)
    } else {
        None
    }
}

/// The entries that name `commit`, in `class` when one is asked for and
/// under `pr` when one is given. Shared by the read and by `--verify`, so a
/// verify of a commit checks the entries a read of that commit shows.
fn entries_naming_commit<'a>(
    entries: &[&'a Entry],
    commit: &str,
    class: Option<EntryClass>,
    pr: Option<u64>,
) -> Vec<&'a Entry> {
    entries
        .iter()
        .copied()
        .filter(|entry| names_commit(entry, commit))
        // The same test the ordinary read uses, through the one predicate
        // in `ledger`: a note written as `#14` carries the number in its
        // SUBJECT and has no stamp, so `entry.pr == Some(14)` alone hid it
        // from the commit read while `notch --pr 14` showed it. One
        // ledger, two answers to the same question about the same entry.
        .filter(|entry| pr.is_none_or(|number| crate::ledger::names_pr(entry, number)))
        .filter(|entry| {
            class.is_none_or(|class| match class {
                EntryClass::Event => entry.kind.is_event(),
                EntryClass::Note => entry.kind == crate::ledger::Kind::Note,
                EntryClass::Disposition => entry.disposition.is_some(),
            })
        })
        .collect()
}

fn events_fold(entries: &[&Entry]) -> Option<EventsFold> {
    let newest = entries.last()?;
    Some(EventsFold {
        count: entries.len(),
        newest_ts: newest.ts.clone(),
        newest_text: newest.text.clone(),
    })
}

fn read_filtered(
    ledger: &Ledger,
    repo: &RepoName,
    request: &Request<'_>,
) -> Result<Report, LedgerError> {
    let read = ledger.read()?;
    let (entries, problems) = (read.entries, read.problems);
    let bare = request.subject.is_none()
        && request.pr.is_none()
        && !request.events
        && !request.dispositions;
    if bare {
        let (notes, matched) = select(
            &entries,
            &Filter {
                only: Some(EntryClass::Note),
                limit: Some(RECENT),
                ..Filter::default()
            },
        );
        let (events, _) = select(
            &entries,
            &Filter {
                only: Some(EntryClass::Event),
                ..Filter::default()
            },
        );
        return Ok(Report::Read {
            repo: repo.to_string(),
            entries: notes.into_iter().cloned().collect(),
            matched,
            read_by: None,
            events: events_fold(&events),
            problems,
        });
    }

    let entry_class = requested_class(request);
    let (selected, matched) = select(
        &entries,
        &Filter {
            subject: request.subject,
            pr: request.pr,
            only: entry_class,
            limit: (!request.events
                && !request.dispositions
                && request.subject.is_none()
                && request.pr.is_none())
            .then_some(RECENT),
        },
    );
    // A commit id is nobody's subject, so an exact-subject read of one is
    // always empty. Read it as a commit instead, and say which question was
    // answered, rather than report a zero the reader would take for an
    // answer about that commit.
    if let Some(commit) = commit_selector(request.subject).filter(|_| selected.is_empty()) {
        let borrowed: Vec<&Entry> = entries.iter().collect();
        let named: Vec<Entry> = entries_naming_commit(&borrowed, commit, entry_class, request.pr)
            .into_iter()
            .cloned()
            .collect();
        return Ok(Report::Read {
            repo: repo.to_string(),
            matched: named.len(),
            entries: named,
            read_by: Some("commit"),
            events: None,
            problems,
        });
    }
    Ok(Report::Read {
        repo: repo.to_string(),
        entries: selected.into_iter().cloned().collect(),
        matched,
        read_by: None,
        events: None,
        problems,
    })
}

fn verify(
    ledger: &Ledger,
    path: &std::path::Path,
    repo: &RepoName,
    request: &Request<'_>,
) -> anyhow::Result<Report> {
    let read = ledger.read()?;
    let entries = read.entries;
    // The read's own class, not a narrower one. `--events --verify` took
    // only `--dispositions` into account here, so a verify of a commit
    // under `--events` checked the notes as well and printed a count the
    // reader could not account for: 1 entry shown, 2 checked.
    let entry_class = requested_class(request);
    let (selected, _) = select(
        &entries,
        &Filter {
            subject: request.subject,
            pr: request.pr,
            only: entry_class,
            limit: None,
        },
    );
    // A commit id is nobody's subject, so an exact-subject verify of one
    // selected nothing and reported `checked: 0` with no flags, which reads
    // as a clean verify of that commit. Check the entries a read of the same
    // selector shows instead.
    let selected = commit_selector(request.subject)
        .filter(|_| selected.is_empty())
        .map_or(selected, |commit| {
            let borrowed: Vec<&Entry> = entries.iter().collect();
            entries_naming_commit(&borrowed, commit, entry_class, request.pr)
        });
    let selected: Vec<Entry> = selected.into_iter().cloned().collect();
    // One reading of the repository for both checks: the visible commits and
    // the subject's tips from separate reads mix two states when a rewrite
    // lands between them, and flag an anchor as moved that neither shows.
    let opened = crate::jj::Repo::open(path)?;
    let visible = opened
        .commits_matching("all()")?
        .into_iter()
        .map(|commit| commit.as_str().to_owned())
        .collect();
    // Each entry's anchor is checked against the ref it was read from, among
    // its subject's tips here, local and on each remote: an entry its
    // evidence anchored at origin's head holds while that head does.
    let subjects: std::collections::BTreeSet<&str> = selected
        .iter()
        .filter_map(|entry| entry.subject.as_deref())
        .collect();
    let tips = opened.tips_of_each(&subjects);
    let flags = verify_entries(&selected, &visible, |subject| {
        tips.get(subject).map_or(&[][..], Vec::as_slice)
    });
    Ok(Report::Verified {
        repo: repo.to_string(),
        checked: selected.len(),
        flags,
        problems: read.problems,
    })
}

pub fn run(request: &Request<'_>, output: crate::cli::Output) -> anyhow::Result<Exit> {
    let repo = &request.fork.name;
    let upstream = &request.fork.upstream;
    let path = &request.fork.checkout.path;
    let ledger = Ledger::for_fork(request.fork);
    let report = match request.message {
        Some(text) => {
            // The store is read, never written: a notch changes no intent, and a
            // ledger append needs no store lock. Only a note about a branch, with
            // no number given, asks it for the branch's stated pull request, so
            // only that note reads the fork's ledger.
            let asks_stated_pull = request.pr.is_none()
                && request
                    .subject
                    .is_some_and(|subject| !subject.starts_with('#'));
            let fork = [upstream];
            let store = Store::open(
                default_state_path(),
                &request.bound.registry.former_names(),
                if asks_stated_pull { &fork } else { &[] },
            )?;
            let pr = request
                .pr
                .or_else(|| pr_subject(request.subject))
                .or_else(|| {
                    request
                        .subject
                        .filter(|subject| !subject.starts_with('#'))
                        .and_then(|subject| {
                            store.tracked_pull(&BranchTarget::new(
                                upstream.clone(),
                                BranchName::new(subject),
                            ))
                        })
                });
            let owner = current_identity(request.bound)?.owner;
            let scribe = Scribe::new(ledger, upstream.clone(), path.clone(), owner);
            let (written, anchoring) = scribe.record_reading(&Draft {
                kind: Kind::Note,
                disposition: request.disposition.map(str::to_owned),
                evidence: request.evidence.to_vec(),
                ..Draft::event(request.subject, text.to_owned(), pr)
            })?;
            if let Some(warning) = anchor_warning(&written, &anchoring) {
                eprintln!("warning: {warning}");
            }
            Report::Written {
                repo: repo.to_string(),
                wrote: Box::new(written),
            }
        }
        None if request.verify => verify(&ledger, path, repo, request)?,
        None => {
            let mut report = read_filtered(&ledger, repo, request)?;
            if let Report::Read { problems, .. } = &mut report {
                problems.extend(crate::ledger::unclaimed_problems(
                    &crate::ledger::default_ledger_root(),
                    request.bound.registry,
                ));
            }
            report
        }
    };
    if let Some(payload) = crate::cli::machine_payload(output, &report)? {
        println!("{payload}");
    } else {
        println!("{}", render(&report));
    }
    // A verify that left an entry out did not check it: incomplete, which
    // outranks what it found, as [`Exit::worst`] ranks them.
    Ok(match &report {
        Report::Read { problems, .. } | Report::Verified { problems, .. }
            if !problems.is_empty() =>
        {
            Exit::Incomplete
        }
        Report::Verified { flags, .. } if !flags.is_empty() => Exit::Findings,
        _ => Exit::Ok,
    })
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::*;

    fn entry(subject: Option<&str>, kind: Kind, text: &str) -> Entry {
        Entry {
            ts: "2026-08-15T22:14:03Z".to_owned(),
            owner: "ses_fff688".to_owned(),
            email: None,
            subject: subject.map(str::to_owned),
            kind,
            disposition: None,
            statement: None,
            text: text.to_owned(),
            evidence: Vec::new(),
            anchor: Some("6c42fe71aaaaaaaa".to_owned()),
            anchor_ref: None,
            pr: Some(1157),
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
            historical: None,
            inherited_predecessor: None,
        }
    }

    #[test]
    fn a_read_names_the_subject_the_anchor_and_the_stated_pull_request() {
        let report = Report::Read {
            repo: "a-repo".to_owned(),
            read_by: None,
            entries: vec![entry(
                Some("feat/log-queue"),
                Kind::Note,
                "superseded by #1157",
            )],
            matched: 1,
            events: None,
            problems: Vec::new(),
        };
        let text = render(&report);
        assert!(text.contains("feat/log-queue"), "was: {text}");
        assert!(text.contains("@6c42fe71aaaa"), "was: {text}");
        assert!(text.contains("#1157"), "was: {text}");
        assert!(text.contains("note"), "was: {text}");
        assert!(text.contains("superseded by #1157"), "was: {text}");
    }

    #[test]
    fn human_rendering_escapes_control_characters_from_ledger_fields() {
        let report = Report::Read {
            repo: "a-repo".to_owned(),
            read_by: None,
            entries: vec![Entry {
                subject: Some("feat/\u{1b}queue".to_owned()),
                evidence: vec!["review\u{1b}link\rnext".to_owned()],
                anchor: Some("6c42\u{1b}anchor\r".to_owned()),
                ..entry(Some("feat/ignored"), Kind::Note, "stopped\u{1b}now\ragain")
            }],
            matched: 1,
            events: None,
            problems: Vec::new(),
        };

        let text = render(&report);
        assert!(!text.contains('\u{1b}'), "was: {text:?}");
        assert!(!text.contains('\r'), "was: {text:?}");
        assert!(text.contains('\u{fffd}'), "was: {text:?}");
    }

    #[test]
    fn human_rendering_escapes_control_characters_in_problems() {
        // A problem names a file or a path that may have come from another
        // machine's ref or from disk.
        let problem = "…/acme/a-repo/x-\u{1b}]0;pwned\u{7}.md is not an entry".to_owned();
        for entries in [Vec::new(), vec![entry(Some("feat/alpha"), Kind::Note, "a")]] {
            let report = Report::Read {
                repo: "a-repo".to_owned(),
                read_by: None,
                matched: entries.len(),
                entries,
                events: None,
                problems: vec![problem.clone()],
            };

            let text = render(&report);
            assert!(!text.contains('\u{1b}'), "was: {text:?}");
            assert!(!text.contains('\u{7}'), "was: {text:?}");
            assert!(text.contains("!! "), "was: {text:?}");
        }
    }

    #[test]
    fn body_rendering_preserves_line_breaks_and_escapes_other_controls() {
        let report = Report::Read {
            repo: "a-repo".to_owned(),
            read_by: None,
            entries: vec![entry(
                Some("feat/alpha"),
                Kind::Note,
                "one\ntwo\u{1b}three\rfour",
            )],
            matched: 1,
            events: None,
            problems: Vec::new(),
        };

        let text = render(&report);
        assert!(text.contains("    one\n    two"), "was: {text:?}");
        assert!(!text.contains('\u{1b}'), "was: {text:?}");
        assert!(!text.contains('\r'), "was: {text:?}");
        assert!(text.contains('\u{fffd}'), "was: {text:?}");
    }

    #[test]
    fn a_truncated_read_says_how_many_it_did_not_show() {
        // A window that does not announce itself is how a reader concludes a
        // branch has no older history.
        let report = Report::Read {
            repo: "a-repo".to_owned(),
            read_by: None,
            entries: vec![entry(Some("feat/alpha"), Kind::Event, "claimed")],
            matched: 57,
            events: None,
            problems: Vec::new(),
        };
        assert!(
            render(&report).contains("showing the newest 1 of 57"),
            "was: {}",
            render(&report)
        );
    }

    #[test]
    fn an_empty_read_says_so_rather_than_printing_a_bare_repo_name() {
        let report = Report::Read {
            repo: "a-repo".to_owned(),
            read_by: None,
            entries: Vec::new(),
            matched: 0,
            events: None,
            problems: Vec::new(),
        };
        assert_eq!(render(&report), "a-repo  no notches yet");
    }

    #[test]
    fn an_events_read_returns_every_matching_event_without_a_recent_cap() {
        let directory = tempfile::tempdir().expect("ledger directory");
        let ledger = Ledger::at(directory.path().to_owned());
        for second in 0..21 {
            ledger
                .append(&Entry {
                    ts: format!("2026-08-15T22:14:{second:02}Z"),
                    owner: "test".to_owned(),
                    email: None,
                    subject: Some("feat/alpha".to_owned()),
                    kind: Kind::Event,
                    disposition: None,
                    statement: None,
                    text: format!("event {second}"),
                    evidence: Vec::new(),
                    anchor: None,
                    anchor_ref: None,
                    pr: Some(7),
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
                    historical: None,
                    inherited_predecessor: None,
                })
                .expect("record event");
        }
        ledger
            .append(&Entry {
                ts: "2026-08-15T22:15:00Z".to_owned(),
                owner: "test".to_owned(),
                email: None,
                subject: Some("feat/alpha".to_owned()),
                kind: Kind::Note,
                disposition: None,
                statement: None,
                text: "human note".to_owned(),
                evidence: Vec::new(),
                anchor: None,
                anchor_ref: None,
                pr: Some(7),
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
                historical: None,
                inherited_predecessor: None,
            })
            .expect("record note");
        let repo = RepoName::new("demo");
        let entry = crate::config::RepoEntry::new(String::new(), String::new());
        let fork = crate::bind::Fork::at("demo", &entry, directory.path());
        let registry = crate::config::Registry::default();
        let request = Request {
            fork: &fork,
            bound: Bound {
                registry: &registry,
                upstream: None,
            },
            subject: Some("feat/alpha"),
            message: None,
            evidence: &[],
            pr: Some(7),
            disposition: None,
            dispositions: false,
            events: true,
            verify: false,
        };

        let report = read_filtered(&ledger, &repo, &request).expect("read events");
        let Report::Read {
            entries, matched, ..
        } = report
        else {
            panic!("expected a read report");
        };
        assert_eq!(matched, 21);
        assert_eq!(entries.len(), 21);
        assert!(entries.iter().all(|entry| entry.kind == Kind::Event));
    }
    #[test]
    fn a_repo_level_entry_is_headed_by_the_repo_rather_than_an_empty_subject() {
        let report = Report::Written {
            repo: "a-repo".to_owned(),
            wrote: Box::new(Entry {
                anchor: None,
                pr: None,
                ..entry(None, Kind::Note, "the fork needs a cut")
            }),
        };
        assert_eq!(render(&report), "notched a-repo itself");
    }
}
