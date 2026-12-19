//! `knives preflight`: the facts you need before contributing upstream.
//!
//! The programmatic half only. Anything of the form "have you read the
//! contributing guide, and does this change comply" is judgment, which a CLI
//! cannot evaluate and must not pretend to. That half is the skill's job, and
//! it consumes this output.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use crate::bind::Fork;
use crate::cli::Exit;
use crate::detect::{Finding, divergent_changes, stale_parents};
use crate::forge::{Forge, PullSummary};
use crate::ids::{BookmarkRef, is_release_name};
use crate::jj::{self, Repo};
use crate::ledger::inline_human_text;
use crate::snapshot::{self, SnapshotConfig};
use crate::store::Store;

/// The two spellings a forge reads a pull-request template under.
pub const PULL_REQUEST_TEMPLATES: [&str; 2] = [
    ".github/pull_request_template.md",
    ".github/PULL_REQUEST_TEMPLATE.md",
];

/// Files a project uses to state how to contribute.
pub const CONVENTION_FILES: &[&str] = &[
    "AGENTS.md",
    "CONTRIBUTING.md",
    PULL_REQUEST_TEMPLATES[0],
    PULL_REQUEST_TEMPLATES[1],
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Convention {
    Absent {
        file: String,
    },
    Unchanged {
        file: String,
    },
    /// Present and different from the last time we looked. The agent has to
    /// read it again, and saying so is the whole value of storing a digest.
    Changed {
        file: String,
    },
    FirstSeen {
        file: String,
    },
}

impl Convention {
    pub fn render(&self) -> String {
        match self {
            Self::Absent { file } => format!("  {file}: absent"),
            Self::Unchanged { file } => format!("  {file}: present, unchanged since last seen"),
            Self::Changed { file } => {
                format!("  {file}: present, CHANGED since last seen, read it again")
            }
            Self::FirstSeen { file } => format!("  {file}: present, not seen before, read it"),
        }
    }
}

/// FNV-1a, chosen because it is specified.
///
/// `DefaultHasher` is explicitly unspecified across Rust releases, and this
/// value is persisted, so using it meant a toolchain upgrade re-reported every
/// convention file as changed.
pub fn digest(content: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in content.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Any numeric cap the project's own policy states.
///
/// Parsed rather than assumed. Reporting "unknown" is correct when the project
/// does not say; inventing a number would be worse than silence, because an
/// agent would treat it as policy.
pub fn stated_pull_request_cap(policy: &str) -> Option<u32> {
    // Strict on purpose. The skill instructs an agent not to open a pull request
    // once the cap is reached, so a number invented from unrelated prose blocks
    // legitimate contributions. The number must be the token immediately after a
    // limit phrase, in a sentence that names pull requests as a word.
    const LIMITS: &[&str] = &["at most", "no more than", "limit of", "maximum of", "up to"];
    let lowered = policy.to_lowercase();
    for sentence in lowered.split(['.', '\n']) {
        let names_prs = sentence.contains("pull request")
            || sentence
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| word == "pr" || word == "prs");
        if !names_prs {
            continue;
        }
        for phrase in LIMITS {
            let Some(rest) = sentence.split_once(phrase).map(|(_, tail)| tail) else {
                continue;
            };
            let Some(token) = rest.split_whitespace().next() else {
                continue;
            };
            if let Ok(value) = token
                .trim_matches(|c: char| !c.is_ascii_digit())
                .parse::<u32>()
                && value > 0
                && value < 100
            {
                return Some(value);
            }
        }
    }
    None
}

fn owned_open_pull_request_count(pull_requests: &[PullSummary], ours: &BTreeSet<String>) -> usize {
    pull_requests
        .iter()
        .filter(|pull_request| {
            ours.contains(pull_request.head_ref_name.as_str()) && pull_request.is_open()
        })
        .count()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchState {
    pub branch: String,
    pub claimed_by: Option<String>,
    pub stale_release_parent: bool,
    pub divergent: bool,
    pub landed: Option<bool>,
}

impl BranchState {
    /// The branch name and the claim's owner are text this process did not
    /// write: jj named the branch, and whichever session took the claim wrote
    /// its owner name into the state file every session of this machine
    /// reads. Both reach the terminal escaped ([`inline_human_text`]), as
    /// every other printer of a branch name and a claim owner does
    /// (`src/commands/status/render.rs`, `claim_evidence` in
    /// `src/commands/start.rs`). Everything else on this line is this
    /// module's own words about booleans.
    pub fn render(&self) -> String {
        let mut bits = vec![format!("  {}", inline_human_text(&self.branch))];
        bits.push(self.claimed_by.as_ref().map_or_else(
            || "unclaimed".to_owned(),
            |owner| format!("claimed by {}", inline_human_text(owner)),
        ));
        if self.stale_release_parent {
            bits.push("a release still pins an older commit of it".to_owned());
        }
        if self.divergent {
            bits.push("divergent".to_owned());
        }
        bits.push(match self.landed {
            Some(true) => "landed upstream".to_owned(),
            Some(false) => "not landed".to_owned(),
            None => "landed: not probed".to_owned(),
        });
        bits.join("; ")
    }
}

/// Upstream's convention files as its trunk holds them.
#[derive(Debug)]
pub struct Conventions {
    /// The revision they were read at, upstream's trunk.
    pub revision: String,
    pub files: Vec<Convention>,
    /// The open pull request cap CONTRIBUTING.md states; `None` when it states
    /// none or the trunk has no CONTRIBUTING.md.
    pub stated_cap: Option<u32>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub repo: String,
    /// `None` when the convention files could not be read, which is a
    /// problem, not absence: no file and no cap is known then.
    pub conventions: Option<Conventions>,
    pub open_pull_requests: Option<usize>,
    pub claimed_branches: Vec<String>,
    /// Per-branch state the spec asks for. `landed` is absent rather than false
    /// when the probe was not run: the probe mutates, so it is opt-in, and
    /// "not checked" must never render as "not landed".
    pub branch_state: Vec<BranchState>,
    pub findings: Vec<Finding>,
    /// Answers this run could not establish, so a caller must not use a green
    /// exit as evidence that every gate ran.
    pub problems: Vec<String>,
    /// Informational facts that do not change a successful run's exit status.
    pub notes: Vec<String>,
}

pub struct GatherInput<'a> {
    pub fork: &'a Fork<'a>,
    pub store: &'a mut Store,
    pub forge: &'a dyn Forge,
    pub cache: Option<&'a Path>,
}

impl fmt::Debug for GatherInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatherInput")
            .field("has_forge", &true)
            .field("has_cache", &self.cache.is_some())
            .finish()
    }
}
const fn select_none<T>(_: &snapshot::Discovery<'_>, _: &T) -> Vec<u64> {
    Vec::new()
}

/// Upstream's convention files, read at its trunk, each with its state
/// against the digest last seen, which this records.
///
/// The files are upstream's rules for a pull request opened against its
/// trunk, so they are read there. The checkout's working copy can sit on any
/// commit, an old fork base or a release, and once reported upstream's
/// AGENTS.md absent while the trunk had it. A trunk that cannot be read is a
/// problem: an absent file would tell the agent the project states no rules.
fn read_conventions(report: &mut Report, store: &mut Store, fork: &Fork<'_>) {
    let revision = fork.entry.trunk_ref();
    let texts: Vec<(&str, Option<String>)> = match CONVENTION_FILES
        .iter()
        .map(|file| jj::file_text(&fork.checkout.path, &revision, file).map(|text| (*file, text)))
        .collect()
    {
        Ok(texts) => texts,
        Err(error) => {
            report
                .problems
                .push(format!("convention files unread at {revision}: {error}"));
            return;
        }
    };
    let mut conventions = Conventions {
        revision,
        files: Vec::with_capacity(texts.len()),
        stated_cap: None,
    };
    for (file, content) in texts {
        let Some(content) = content else {
            conventions.files.push(Convention::Absent {
                file: file.to_owned(),
            });
            continue;
        };
        let current = digest(&content);
        let state = match store.convention_digest(&fork.upstream, file) {
            None => Convention::FirstSeen {
                file: file.to_owned(),
            },
            Some(seen) if seen == current => Convention::Unchanged {
                file: file.to_owned(),
            },
            Some(_) => Convention::Changed {
                file: file.to_owned(),
            },
        };
        conventions.files.push(state);
        store.record_convention_digest(&fork.upstream, file, &current);

        if file.eq_ignore_ascii_case("CONTRIBUTING.md") {
            conventions.stated_cap = stated_pull_request_cap(&content);
        }
    }
    report.conventions = Some(conventions);
}

pub fn gather(input: GatherInput<'_>) -> Report {
    let GatherInput {
        fork,
        store,
        forge,
        cache,
    } = input;
    let upstream = &fork.upstream;
    let entry = fork.entry;
    let checkout = &fork.checkout.path;
    let mut report = Report {
        repo: fork.name.to_string(),
        ..Report::default()
    };

    read_conventions(&mut report, store, fork);

    match snapshot::open(SnapshotConfig {
        forge,
        path: checkout,
        upstream: entry.remote(crate::config::Role::Upstream),
        remotes: [
            entry.remote(crate::config::Role::Origin),
            entry.remote(crate::config::Role::Release),
        ],
        cache_root: cache,
    }) {
        Ok(opened) => match opened.complete_with(&(), select_none) {
            // The cap counts every open pull request on a local branch. Unlike
            // the snapshot's ours() helper, this deliberately does not filter
            // by head repository owner: that would silently shrink today's
            // count.
            Ok(snapshot) => {
                if let Err(note) = snapshot.persist(None) {
                    report.notes.push(note.to_string());
                }
                match Repo::open(checkout).and_then(|repo| repo.bookmark_tips()) {
                    Ok(tips) => {
                        let ours: BTreeSet<String> = tips
                            .keys()
                            .filter_map(|reference| match reference {
                                BookmarkRef::Local(branch) => Some(branch.to_string()),
                                BookmarkRef::Remote { .. } => None,
                            })
                            .collect();
                        report.open_pull_requests =
                            Some(owned_open_pull_request_count(snapshot.rows(), &ours));
                    }
                    Err(error) => report
                        .problems
                        .push(format!("could not read our branches: {error}")),
                }
            }
            Err(error) => report
                .problems
                .push(format!("open pull request count unavailable: {error}")),
        },
        Err(error) => report
            .problems
            .push(format!("open pull request count unavailable: {error}")),
    }

    let claims = store.claims(Some(upstream));
    report.claimed_branches = claims.iter().map(|claim| claim.branch.clone()).collect();

    // The spec asks for claimed, stale, landed, or divergent. Everything but
    // landed is answerable read-only, so it is answered here; landed needs the
    // mutating probe and is reported as "not probed" rather than guessed.
    match branch_states_with_findings(fork, &claims) {
        Ok((states, findings)) => {
            report.branch_state = states;
            report.findings.extend(findings);
        }
        Err(error) => report
            .problems
            .push(format!("branch state unavailable: {error}")),
    }
    report
}

/// Per-branch state, read-only. Public so an integration test can pin the
/// change-id versus commit-id comparison, which was wrong once already.
pub fn branch_states(
    fork: &Fork<'_>,
    claims: &[&crate::store::Claim],
) -> anyhow::Result<Vec<BranchState>> {
    branch_states_with_findings(fork, claims).map(|(states, _)| states)
}

fn branch_states_with_findings(
    fork: &Fork<'_>,
    claims: &[&crate::store::Claim],
) -> anyhow::Result<(Vec<BranchState>, Vec<Finding>)> {
    let entry = fork.entry;
    let repo = Repo::open(&fork.checkout.path)?;
    let tips = repo.bookmark_tips()?;
    let scheme = entry.release_scheme();
    let ignored = crate::commands::release::superseded_cuts_of_every_series(&tips, entry);
    let divergent: std::collections::BTreeSet<String> =
        divergent_changes(&repo.divergent_changes(&ignored)?)
            .into_iter()
            .map(|finding| finding.subject.to_string())
            .collect();

    // Which branches a release still pins an older commit of.
    let mut stale_branches = std::collections::BTreeSet::new();
    for (reference, commit) in &tips {
        if !is_release_name(reference.branch(), &scheme) {
            continue;
        }
        for finding in stale_parents(&repo.parents_of(commit.as_str())?, &tips) {
            if let crate::detect::Subject::Commit(commit) = finding.subject {
                stale_branches.insert(commit.to_string());
            }
        }
    }

    let mut states: Vec<BranchState> = Vec::new();

    // Divergent branches first: their bookmarks are conflicted, so they are
    // absent from the tip map below and would otherwise never be reported.
    for (reference, _) in repo.conflicted_bookmarks()? {
        if is_release_name(reference.branch(), &scheme)
            || reference.branch().as_str() == entry.trunk()
        {
            continue;
        }
        states.push(BranchState {
            branch: reference.branch().to_string(),
            claimed_by: claims
                .iter()
                .find(|claim| claim.branch == reference.branch().as_str())
                .map(|claim| claim.owner.clone()),
            stale_release_parent: false,
            divergent: true,
            landed: None,
        });
    }

    states.extend(tips.iter().filter_map(|(reference, commit)| {
        match reference {
            BookmarkRef::Local(branch)
                if !is_release_name(branch, &scheme) && branch.as_str() != entry.trunk() =>
            {
                Some(BranchState {
                    branch: branch.to_string(),
                    claimed_by: claims
                        .iter()
                        .find(|claim| claim.branch == branch.as_str())
                        .map(|claim| claim.owner.clone()),
                    stale_release_parent: stale_branches.contains(commit.as_str()),
                    divergent: divergent.contains(commit.as_str()),
                    landed: None,
                })
            }
            BookmarkRef::Local(_) | BookmarkRef::Remote { .. } => None,
        }
    }));
    // The finding a pull request gate needs: a branch whose history past the
    // trunk carries a merge — a release cut, usually — submits everything that
    // merge carried, and the maintainer will ask why. Which trunk point a branch
    // forks from is not a finding: branches follow the upstream trunk, and the
    // release follows them.
    let mut findings = Vec::new();
    let trunks = crate::release_model::trunk_positions(&repo, entry)?;
    if !trunks.is_empty() {
        let releases = crate::release_model::releases_of_every_series(&tips, entry);
        let context = crate::release_model::StackedHistoryContext {
            repo: &repo,
            trunks: &trunks,
            releases: &releases,
            carried: &[],
            written: &std::collections::BTreeSet::new(),
            replaced: None,
            release: None,
        };
        for (branch, tip) in crate::release_model::carried_from_tips(&tips, entry.trunk(), &scheme)
        {
            findings.extend(crate::release_model::stacked_history(
                context, &branch, &tip,
            )?);
        }
    }
    Ok((states, findings))
}

/// The report as a terminal reads it.
///
/// Every value a party other than this process wrote goes out escaped
/// ([`inline_human_text`]): a branch name jj printed, a claim owner from the
/// state file, a finding's detail built from either, and the problems and
/// notes, which quote what jj, the forge and the filesystem said, paths from
/// other machines' refs among them. What stays raw is this module's own
/// prose, the counts and the stated cap (numbers parsed here), the
/// convention file names (this file's own constants) and the repo key, which
/// the registry refuses to load with a control character in it
/// ([`crate::ledger::is_ledger_component`]). This command has no machine
/// surface — `run_preflight` prints this text and nothing else — so the raw
/// values stay where their writers put them: the state file and the ledger,
/// which are records their reader escapes when it prints them.
pub fn render(report: &Report) -> String {
    let mut lines: Vec<String> = report
        .problems
        .iter()
        .chain(&report.notes)
        .map(|message| format!("! {}", inline_human_text(message)))
        .collect();
    lines.push(report.conventions.as_ref().map_or_else(
        || format!("{}: convention files unread", report.repo),
        |read| {
            format!(
                "{}: convention files on {}",
                report.repo,
                inline_human_text(&read.revision)
            )
        },
    ));
    lines.extend(
        report
            .conventions
            .iter()
            .flat_map(|read| &read.files)
            .map(Convention::render),
    );

    // The outer `Option` says whether the files were read, the inner one
    // whether CONTRIBUTING.md states a cap.
    let stated_cap = report.conventions.as_ref().map(|read| read.stated_cap);
    lines.push(match (report.open_pull_requests, stated_cap) {
        (Some(count), Some(Some(cap))) => {
            format!("  open pull requests: {count} of a stated cap of {cap}")
        }
        (Some(count), Some(None)) => {
            format!("  open pull requests (ours): {count}; the project states no cap")
        }
        (Some(count), None) => {
            format!("  open pull requests (ours): {count}; the stated cap is unknown")
        }
        (None, _) => "  open pull requests (ours): unknown".to_owned(),
    });

    if report.claimed_branches.is_empty() {
        lines.push("  claimed branches: none".to_owned());
    } else {
        let shown: Vec<String> = report
            .claimed_branches
            .iter()
            .map(|branch| inline_human_text(branch))
            .collect();
        lines.push(format!("  claimed branches: {}", shown.join(", ")));
    }
    if report.branch_state.is_empty() {
        lines.push("  branches: none".to_owned());
    } else {
        lines.push("  branch state:".to_owned());
        lines.extend(report.branch_state.iter().map(BranchState::render));
    }
    for finding in &report.findings {
        lines.push(format!("  !! {}", inline_human_text(&finding.detail)));
    }
    lines.push("  judgment is not this command's job: run the pre-PR skill next".to_owned());
    lines.join("\n")
}

pub const fn exit_for(report: &Report) -> Exit {
    if !report.problems.is_empty() {
        return Exit::Incomplete;
    }
    if report.findings.is_empty() {
        Exit::Ok
    } else {
        Exit::Findings
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]
    use super::*;

    fn select_numbers(_: &snapshot::Discovery<'_>, numbers: &[u64]) -> Vec<u64> {
        numbers.to_vec()
    }

    #[test]
    fn an_unreadable_trunk_is_the_one_problem_and_no_file_reads_as_absent() {
        // A checkout jj cannot open stands for any trunk jj cannot read: an
        // unfetched upstream, a misnamed base. Absent files, or "the project
        // states no cap", would tell the agent the project states no rules.
        let temp = tempfile::tempdir().expect("scratch directory");
        let entry = crate::config::RepoEntry::new(
            "https://forge.example/org/tool",
            "https://forge.example/ours/tool",
        );
        let fork = Fork::at("tool", &entry, &temp.path().join("not-a-checkout"));
        let mut store = Store::open(
            temp.path().join("state.json"),
            &crate::config::FormerNames::new(),
            &[&fork.upstream],
        )
        .expect("open the store");
        let mut report = Report {
            repo: "tool".to_owned(),
            open_pull_requests: Some(2),
            ..Report::default()
        };

        read_conventions(&mut report, &mut store, &fork);

        assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
        assert!(
            report.problems[0].starts_with("convention files unread at main@upstream: "),
            "{}",
            report.problems[0]
        );
        assert!(report.conventions.is_none(), "{:?}", report.conventions);
        assert!(matches!(exit_for(&report), Exit::Incomplete));
        let text = render(&report);
        assert!(text.contains("tool: convention files unread"), "{text}");
        assert!(text.contains("2; the stated cap is unknown"), "{text}");
        assert!(!text.contains("states no cap"), "{text}");
    }

    #[test]
    fn the_cap_line_tells_a_stated_cap_no_cap_and_an_unread_policy_apart() {
        // "States no cap" is a fact about a policy that was read; with the
        // files unread the cap is unknown, never absent.
        let line = |conventions: Option<Conventions>| {
            let report = Report {
                repo: "tool".to_owned(),
                conventions,
                open_pull_requests: Some(2),
                ..Report::default()
            };
            render(&report)
        };
        let read = |stated_cap| {
            Some(Conventions {
                revision: "main@upstream".to_owned(),
                files: Vec::new(),
                stated_cap,
            })
        };

        assert!(line(read(Some(4))).contains("open pull requests: 2 of a stated cap of 4"));
        assert!(line(read(None)).contains("(ours): 2; the project states no cap"));
        assert!(line(None).contains("(ours): 2; the stated cap is unknown"));
    }

    #[test]
    fn only_open_pulls_on_our_branches_count_toward_a_cap() {
        // Given: our branches with both an open and a merged pull request, plus an
        // open pull request on a branch we do not carry.
        let pull_requests = vec![
            crate::forge::PullSummary {
                number: 1,
                state: "OPEN".to_owned(),
                head_ref_name: "feat/open".to_owned(),
                ..crate::forge::PullSummary::default()
            },
            crate::forge::PullSummary {
                number: 2,
                state: "MERGED".to_owned(),
                head_ref_name: "feat/merged".to_owned(),
                ..crate::forge::PullSummary::default()
            },
            crate::forge::PullSummary {
                number: 3,
                state: "OPEN".to_owned(),
                head_ref_name: "outside/open".to_owned(),
                ..crate::forge::PullSummary::default()
            },
        ];
        let ours = BTreeSet::from(["feat/open".to_owned(), "feat/merged".to_owned()]);

        // When: the cap count is derived from all snapshot rows.
        let count = owned_open_pull_request_count(&pull_requests, &ours);

        // Then: neither merged history nor an open pull request on a branch we
        // do not carry consumes a slot.
        assert_eq!(count, 1);
    }

    #[test]
    fn cache_write_failure_is_a_note_and_does_not_make_preflight_incomplete() {
        let cache = tempfile::tempdir().expect("cache directory");
        std::fs::write(cache.path().join("forge"), "not a directory")
            .expect("block the cache parent");
        let forge = crate::forge::fake::FakeForge {
            pull_requests: std::collections::BTreeMap::from([(
                crate::ids::BranchName::new("feat/alpha"),
                crate::forge::PullRequest {
                    number: 7,
                    head_ref_name: "feat/alpha".to_owned(),
                    ..crate::forge::PullRequest::default()
                },
            )]),
            ..crate::forge::fake::FakeForge::default()
        };
        let opened = snapshot::open(SnapshotConfig {
            forge: &forge,
            path: Path::new("/fake"),
            upstream: "https://forge.invalid/fake-owner/fake-repo",
            remotes: ["origin", "release"],
            cache_root: Some(cache.path()),
        })
        .expect("open snapshot");
        let snapshot = opened
            .complete_with(&[7_u64][..], select_numbers)
            .expect("fetch pull request");
        let mut report = Report::default();

        if let Err(note) = snapshot.persist(None) {
            report.notes.push(note.to_string());
        }

        assert!(
            report
                .notes
                .iter()
                .any(|note| note.starts_with("forge cache not saved:")),
            "was: {report:?}"
        );
        assert!(report.problems.is_empty(), "was: {report:?}");
        assert_eq!(exit_for(&report), Exit::Ok);
    }

    #[test]
    fn an_open_pull_from_another_owner_still_counts_when_its_branch_is_ours() {
        // The cap counts submissions by branch name, exactly as today's unfiltered
        // list did: an owner filter here would silently shrink the count.
        let pull = crate::forge::PullSummary {
            number: 7,
            state: "OPEN".to_owned(),
            head_ref_name: "feat/ours".to_owned(),
            head_repository_owner: Some(crate::forge::Account {
                login: "someone-else".to_owned(),
            }),
            ..crate::forge::PullSummary::default()
        };
        let ours = BTreeSet::from(["feat/ours".to_owned()]);

        assert_eq!(owned_open_pull_request_count(&[pull], &ours), 1);
    }

    #[test]
    fn a_changed_convention_file_is_distinguished_from_an_unchanged_one() {
        assert_ne!(digest("first"), digest("second"));
        assert_eq!(digest("same"), digest("same"));
    }

    #[test]
    fn a_stated_cap_is_read_from_the_policy_text() {
        let policy = "Contributors may have at most 4 open pull requests at a time.";
        assert_eq!(stated_pull_request_cap(policy), Some(4));
    }

    #[test]
    fn no_stated_cap_reports_none_rather_than_a_guess() {
        // Inventing a number would be worse than silence: an agent would treat
        // it as policy and refuse legitimate work.
        let policy = "Please open a pull request against main and be nice.";
        assert_eq!(stated_pull_request_cap(policy), None);
    }

    #[test]
    fn a_line_about_pull_requests_without_a_limit_word_is_not_a_cap() {
        let policy = "Every pull request needs 2 reviewers.";
        assert_eq!(stated_pull_request_cap(policy), None);
    }

    #[test]
    fn the_render_says_judgment_is_elsewhere() {
        // The command reports facts. If it implied it had judged compliance,
        // an agent would skip the gate that actually does.
        let report = Report {
            repo: "a-repo".to_owned(),
            ..Report::default()
        };
        assert!(render(&report).contains("judgment is not this command's job"));
    }

    #[test]
    fn every_value_another_party_wrote_reaches_the_terminal_escaped() {
        // jj named the branch, whichever session took the claim wrote its
        // owner into the state file, and a problem quotes what jj, the forge
        // or the filesystem said: raw, any of them chooses what the terminal
        // of whoever runs `knives preflight` receives.
        let report = Report {
            repo: "demo".to_owned(),
            claimed_branches: vec!["feat-\u{1b}]0;x\u{7}census".to_owned()],
            branch_state: vec![BranchState {
                branch: "feat-\u{1b}]0;x\u{7}census".to_owned(),
                claimed_by: Some("agent\u{1b}]0;held\u{9b}31m-a".to_owned()),
                stale_release_parent: false,
                divergent: false,
                landed: None,
            }],
            problems: vec!["could not read our branches: \u{9b}31m".to_owned()],
            ..Report::default()
        };

        let text = render(&report);

        assert!(
            text.contains(
                "  feat-\u{fffd}]0;x\u{fffd}census; claimed by agent\u{fffd}]0;held\u{fffd}31m-a; \
                 landed: not probed"
            ),
            "was: {text:?}"
        );
        assert!(
            text.contains("claimed branches: feat-\u{fffd}]0;x\u{fffd}census"),
            "was: {text:?}"
        );
        assert!(
            text.contains("! could not read our branches: \u{fffd}31m"),
            "was: {text:?}"
        );
        for character in text.chars() {
            assert!(
                !character.is_control() || character == '\n',
                "{character:?} reached the terminal: {text:?}"
            );
        }
    }
}

#[cfg(test)]
mod cap_tests {
    use super::*;

    #[test]
    fn a_real_stated_cap_is_read() {
        assert_eq!(
            stated_pull_request_cap(
                "Contributors may have at most 4 open pull requests at a time."
            ),
            Some(4)
        );
    }

    #[test]
    fn prose_that_merely_contains_a_number_is_not_a_cap() {
        // Every one of these produced a fabricated cap in the previous parser.
        // The skill tells an agent not to open a pull request once the cap is
        // reached, so a wrong number blocks legitimate contributions.
        for text in [
            "Please limit each PR to one logical change; see section 2.",
            "We limit review scope; see our process for the 3 stages.",
            "Do not limit yourself: open a PR for anything, see PEP 8 and RFC 42.",
            "Every pull request needs 2 reviewers.",
            "Open a pull request against main and be nice.",
        ] {
            assert_eq!(
                stated_pull_request_cap(text),
                None,
                "fabricated a cap from: {text}"
            );
        }
    }

    #[test]
    fn the_digest_is_stable_across_runs_and_toolchains() {
        // Persisted, so an unspecified hash meant a toolchain upgrade reported
        // every convention file as changed.
        assert_eq!(digest("hello"), digest("hello"));
        assert_ne!(digest("hello"), digest("hello "));
        assert_eq!(digest("hello"), "a430d84680aabd0b");
    }
}
