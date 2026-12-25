//! `knives pushed`: reconcile local bookmarks against the remotes that own them.

use std::collections::BTreeMap;

use crate::bind::Fork;
use crate::cli::Exit;
use crate::config::{PublishRemote, RepoEntry, Role};
use crate::detect::BookmarkTips;
use crate::ids::{BookmarkRef, BranchName, BranchTarget, CommitId, RepoName, is_release_name};
use crate::jj::{self, Repo};
use crate::store::Store;

const LIVE_PATTERNS: [&str; 2] = ["refs/heads/*", "refs/pull/*/head"];

/// One branch reconciliation result.
#[derive(Debug, serde::Serialize)]
pub struct Report {
    pub repo: String,
    pub rows: Vec<Row>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

/// The local and live state of one requested bookmark.
#[derive(Debug, serde::Serialize)]
pub struct Row {
    pub branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<CommitId>,
    pub verdicts: Vec<Verdict>,
}

/// A fact learned by comparing one ref against the remote that owns it.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "kebab-case", tag = "verdict")]
pub enum Verdict {
    InSync,
    NotOnRemote {
        remote: String,
    },
    Differs {
        remote: String,
        remote_commit: CommitId,
    },
    RemoteOnly {
        remote: String,
        remote_commit: CommitId,
    },
    GoneEverywhere,
    PullHeadDiffers {
        number: u64,
        remote_commit: CommitId,
    },
}

/// The data `reconcile` classifies without opening a checkout or contacting a remote.
pub(crate) struct ReconcileInput<'a> {
    pub tips_local: &'a BTreeMap<BranchName, CommitId>,
    pub live: &'a LiveRefs,
    pub entry: &'a RepoEntry,
    pub tracked: &'a BTreeMap<BranchName, u64>,
    pub requested: &'a [BranchName],
}

/// Live refs read once from each remote that owns a pushable ref class.
pub(crate) struct LiveRefs {
    origin: BTreeMap<String, CommitId>,
    release: Option<BTreeMap<String, CommitId>>,
}

impl LiveRefs {
    /// Live refs as [`live_refs`] reads them: `release` is `None` when the
    /// release role is origin's own remote.
    #[cfg(test)]
    pub(crate) const fn new(
        origin: BTreeMap<String, CommitId>,
        release: Option<BTreeMap<String, CommitId>>,
    ) -> Self {
        Self { origin, release }
    }

    pub(crate) const fn origin(&self) -> &BTreeMap<String, CommitId> {
        &self.origin
    }

    pub(crate) fn release(&self) -> &BTreeMap<String, CommitId> {
        self.release.as_ref().map_or(&self.origin, |refs| refs)
    }

    pub(crate) fn at(&self, remote: PublishRemote) -> &BTreeMap<String, CommitId> {
        match remote {
            PublishRemote::Origin => self.origin(),
            PublishRemote::Release => self.release(),
        }
    }
}

/// Read heads and pull refs once from origin and, when separate, once from release.
pub(crate) fn live_refs(entry: &RepoEntry) -> Result<LiveRefs, crate::jj::JjError> {
    let origin = jj::remote_refs(entry.remote(Role::Origin), &LIVE_PATTERNS)?;
    let release = (entry.remote(Role::Release) != entry.remote(Role::Origin))
        .then(|| jj::remote_refs(entry.remote(Role::Release), &LIVE_PATTERNS))
        .transpose()?;
    Ok(LiveRefs { origin, release })
}

/// Reconcile requested branch names, assigning each ref class to its owning remote role.
pub(crate) fn reconcile(input: &ReconcileInput<'_>) -> Vec<Row> {
    input
        .requested
        .iter()
        .map(|branch| reconcile_branch(input, branch))
        .collect()
}

fn reconcile_branch(input: &ReconcileInput<'_>, branch: &BranchName) -> Row {
    let remote = if is_release_name(branch, &input.entry.release_scheme()) {
        input
            .entry
            .series_publish_override(branch.as_str())
            .unwrap_or(PublishRemote::Release)
    } else {
        PublishRemote::Origin
    };
    let refs = input.live.at(remote);
    let remote = remote.as_str().to_owned();
    let local = input.tips_local.get(branch);
    let remote_head = refs.get(&format!("refs/heads/{branch}"));
    let mut verdicts = match (local, remote_head) {
        (Some(local), Some(remote_head)) if local == remote_head => vec![Verdict::InSync],
        (Some(_), Some(remote_head)) => vec![Verdict::Differs {
            remote,
            remote_commit: remote_head.clone(),
        }],
        (Some(_), None) => vec![Verdict::NotOnRemote { remote }],
        (None, Some(remote_head)) => vec![Verdict::RemoteOnly {
            remote,
            remote_commit: remote_head.clone(),
        }],
        (None, None) => vec![Verdict::GoneEverywhere],
    };
    if let (Some(local), Some(number)) = (local, input.tracked.get(branch))
        && let Some(pull_head) = input.live.origin().get(&format!("refs/pull/{number}/head"))
        && pull_head != local
    {
        verdicts.push(Verdict::PullHeadDiffers {
            number: *number,
            remote_commit: pull_head.clone(),
        });
    }
    Row {
        branch: branch.to_string(),
        local: local.cloned(),
        verdicts,
    }
}

/// Read live remote refs once per owning push remote, then reconcile requested bookmarks.
pub fn gather(fork: &Fork<'_>, store: &Store, named: &[String]) -> Report {
    let repo = &fork.name;
    let entry = fork.entry;
    let path = &fork.checkout.path;
    let opened = match Repo::open(path) {
        Ok(opened) => opened,
        Err(error) => {
            return problem_report(repo, format!("could not open {}: {error}", path.display()));
        }
    };
    let tips = match opened.bookmark_tips() {
        Ok(tips) => local_tips(tips),
        Err(error) => {
            return problem_report(repo, format!("could not read local bookmarks: {error}"));
        }
    };
    let live = match live_refs(entry) {
        Ok(live) => live,
        Err(error) => {
            return problem_report(repo, format!("could not read live push refs: {error}"));
        }
    };
    let requested = requested(&tips, named);
    let tracked = requested
        .iter()
        .filter_map(|branch| {
            store
                .tracked_pull(&BranchTarget::new(fork.upstream.clone(), branch.clone()))
                .map(|number| (branch.clone(), number))
        })
        .collect();
    Report {
        repo: repo.to_string(),
        rows: reconcile(&ReconcileInput {
            tips_local: &tips,
            live: &live,
            entry,
            tracked: &tracked,
            requested: &requested,
        }),
        problems: Vec::new(),
    }
}

pub(crate) fn local_tips(tips: BookmarkTips) -> BTreeMap<BranchName, CommitId> {
    tips.into_iter()
        .filter_map(|(reference, commit)| match reference {
            BookmarkRef::Local(branch) => Some((branch, commit)),
            BookmarkRef::Remote { .. } => None,
        })
        .collect()
}

fn requested(tips: &BTreeMap<BranchName, CommitId>, named: &[String]) -> Vec<BranchName> {
    if named.is_empty() {
        return tips.keys().cloned().collect();
    }
    let mut branches: Vec<BranchName> = named.iter().cloned().map(BranchName::new).collect();
    branches.sort();
    branches.dedup();
    branches
}

fn problem_report(repo: &RepoName, problem: String) -> Report {
    Report {
        repo: repo.to_string(),
        rows: Vec::new(),
        problems: vec![problem],
    }
}

/// Findings outrank a clean read, while a failed live remote read is incomplete.
pub fn exit_for(report: &Report) -> Exit {
    if !report.problems.is_empty() {
        return Exit::Incomplete;
    }
    if report
        .rows
        .iter()
        .flat_map(|row| &row.verdicts)
        .any(is_finding)
    {
        Exit::Findings
    } else {
        Exit::Ok
    }
}

const fn is_finding(verdict: &Verdict) -> bool {
    matches!(
        verdict,
        Verdict::NotOnRemote { .. }
            | Verdict::Differs { .. }
            | Verdict::RemoteOnly { .. }
            | Verdict::PullHeadDiffers { .. }
    )
}

/// Render each requested branch and all of its observed reconciliation facts.
pub fn render(report: &Report) -> String {
    let mut lines = String::new();
    // A problem can name a path from disk or another machine's ledger ref.
    for problem in &report.problems {
        append_line(
            &mut lines,
            &format!(
                "{}: PROBLEM: {}",
                report.repo,
                crate::ledger::problem_human_text(problem)
            ),
        );
    }
    // A row names its branch, a bookmark read from the repository that a
    // remote can give a C1 character. `render_row` also writes the detail of
    // audit's machine-recorded finding, which stays raw, so the escape is
    // here, at the terminal.
    for row in &report.rows {
        append_line(
            &mut lines,
            &format!(
                "{}: {}",
                report.repo,
                crate::ledger::inline_human_text(&render_row(row))
            ),
        );
    }
    lines
}

/// The compact human line for one reconciliation row, reusable by estate reports.
pub(crate) fn render_row(row: &Row) -> String {
    let local = row
        .local
        .as_ref()
        .map_or("no local bookmark", CommitId::short);
    let verdicts = row
        .verdicts
        .iter()
        .map(|verdict| render_verdict(row, verdict))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{}  {}  {verdicts}", row.branch, local)
}

fn append_line(lines: &mut String, line: &str) {
    if !lines.is_empty() {
        lines.push('\n');
    }
    lines.push_str(line);
}

fn render_verdict(row: &Row, verdict: &Verdict) -> String {
    match verdict {
        Verdict::InSync => "in sync".to_owned(),
        Verdict::NotOnRemote { remote } => format!("not on {remote}"),
        Verdict::Differs {
            remote,
            remote_commit,
        } => format!(
            "differs on {remote} (local {}, remote {})",
            row.local.as_ref().map_or("", CommitId::short),
            remote_commit.short()
        ),
        Verdict::RemoteOnly {
            remote,
            remote_commit,
        } => format!(
            "{remote} still has {} at {} (no local bookmark)",
            row.branch,
            remote_commit.short()
        ),
        Verdict::GoneEverywhere => "gone everywhere".to_owned(),
        Verdict::PullHeadDiffers {
            number,
            remote_commit,
        } => format!(
            "pull #{number} head is {} (local {})",
            remote_commit.short(),
            row.local.as_ref().map_or("", CommitId::short)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_name_with_a_control_character_reaches_the_terminal_escaped() {
        // git takes a C1 character in a ref name, and jj imports such a ref.
        let report = Report {
            repo: "demo".to_owned(),
            rows: vec![Row {
                branch: "feat\u{9b}m".to_owned(),
                local: None,
                verdicts: vec![Verdict::RemoteOnly {
                    remote: "origin".to_owned(),
                    remote_commit: CommitId::new("aaaa"),
                }],
            }],
            problems: Vec::new(),
        };

        let rendered = render(&report);

        assert_eq!(
            rendered,
            "demo: feat\u{fffd}m  no local bookmark  origin still has feat\u{fffd}m at aaaa \
             (no local bookmark)"
        );
        // The audit finding built from the same row keeps the raw name.
        assert!(
            report
                .rows
                .first()
                .is_some_and(|row| render_row(row).contains("feat\u{9b}m"))
        );
    }
}
