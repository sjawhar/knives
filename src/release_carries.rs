//! `knives release members`.
//!
//! Content questions about a release, each a gather, an exit code and a
//! renderer over a read-only repository. Bare `members` asks which parents the
//! release has and who still holds each ([`run_release_members`]), and
//! `--verify` reads each member's own lines in it; `--carries REV` asks the
//! other direction, whether a revision's content is actually carried by a
//! release or the trunk ([`run_revision_carries`]); `--census`
//! asks that of every maintained branch ([`run_release_census`]). The parser
//! keeps the three apart, so `main` calls each directly.

use knives::bind::Fork;
use knives::carriage::{
    self, CarriesReport, CarryVerdict, CensusOptions, CensusReport, CheckInput, Target,
    TargetCheck, TargetRole,
};
use knives::cli::{Exit, Output};
use knives::commands::release;
use knives::forge::Forge;
use knives::forge::github::CliForge;
use knives::jj::Repo;

use super::parallelism;

/// Inspect a release's direct parents and, on request, read each member's
/// own lines in it ([`release::audit_cut`]):
/// the release `reference` names, or the one in hand.
///
/// With no `reference`, the release in hand is the plan's, from a ledger
/// pulled first as every release command's is; a pull that failed is one of
/// the report's problems. The plan's other problems (a consumer whose pins
/// could not be read) are not: they are about the next cut, not about which
/// release this is. A named release labels its carriers from the ledger this
/// machine has. `stale`, a failed import of Git's refs before the read, is
/// the report's first problem.
pub(crate) fn run_release_members(
    fork: &Fork<'_>,
    registry: &knives::config::Registry,
    (reference, verify): (Option<&str>, bool),
    (output, stale): (Output, Option<&str>),
) -> anyhow::Result<Exit> {
    let repo = &fork.name;
    let entry = fork.entry;
    let opened = Repo::open(&fork.checkout.path)?;
    let forge = CliForge;
    let cache_root = knives::forge_cache::cache_root();
    let heads = knives::consumer_pins::ConsumerHeadMemo::default();
    let (mut entries, pull_problems) = if reference.is_none() {
        release::pulled_ledger(fork, registry)?
    } else {
        (
            knives::ledger::Ledger::for_fork(fork).read()?.entries,
            Vec::new(),
        )
    };
    // A fixed branch's writes are read in the order of their history, so the
    // record of a release that a newer write descends from is never the
    // newest write.
    knives::release_model::order_writes_by_history(&opened, &entry.release_scheme(), &mut entries)?;
    let reference = if let Some(reference) = reference {
        std::borrow::Cow::Borrowed(reference)
    } else {
        let consumers = release::ConsumerInputs {
            slugs: &entry.consumers,
            locals: &[],
            forge: &forge,
            cache_root: cache_root.as_deref(),
            heads: &heads,
        };
        let plan = release::plan(fork, &consumers, &entries)?;
        let Some(reference) = plan.release else {
            println!("{repo}: no release to inspect; cut one first");
            for problem in stale
                .iter()
                .copied()
                .chain(pull_problems.iter().map(String::as_str))
            {
                println!("!! {}", knives::ledger::problem_human_text(problem));
            }
            return Ok(Exit::Incomplete);
        };
        std::borrow::Cow::Owned(reference)
    };
    let mut report = release::gather_members(&opened, fork, &reference, (&entries, verify))?;
    report.problems.extend(pull_problems);
    report.problems.splice(0..0, stale.map(str::to_owned));
    let exit = members_exit(&report, verify);
    print_members(&report, output)?;
    Ok(exit)
}

/// [`Exit::Incomplete`] for any problem; else, under `--verify`,
/// [`Exit::Findings`] for an audit that did not pass or left a member
/// unresolved, or for any false line of a parent block
/// ([`release::MembersReport::false_parent_lines`]); else [`Exit::Ok`].
fn members_exit(report: &release::MembersReport, verify: bool) -> Exit {
    if !report.problems.is_empty() {
        Exit::Incomplete
    } else if verify
        && (report
            .audit
            .as_ref()
            .is_some_and(|audit| !audit.passed() || !audit.unresolved.is_empty())
            || !report.false_parent_lines.is_empty())
    {
        Exit::Findings
    } else {
        Exit::Ok
    }
}

fn print_members(report: &release::MembersReport, output: Output) -> anyhow::Result<()> {
    if let Some(payload) = knives::cli::machine_payload(output, report)? {
        println!("{payload}");
    } else {
        println!("{}", release::render_members(report));
    }
    Ok(())
}

/// Census every maintained branch against the live releases and upstream
/// trunk. `stale`, a failed import of Git's refs before the read, is the
/// report's first problem.
pub(crate) fn run_release_census(
    fork: &Fork<'_>,
    no_github: bool,
    (output, stale): (Output, Option<&str>),
) -> anyhow::Result<Exit> {
    let forge = CliForge;
    let forge: Option<&dyn Forge> = (!no_github).then_some(&forge);
    let cache_root = knives::forge_cache::cache_root();
    let mut report = carriage::census(
        fork,
        forge,
        CensusOptions {
            cache_root: cache_root.as_deref(),
            workers: parallelism(),
        },
    )?;
    report.problems.splice(0..0, stale.map(str::to_owned));
    let exit = census_exit(&report);
    print_census(&report, output)?;
    Ok(exit)
}

/// Answer one revision's carriage: against `target` alone when given,
/// otherwise against every live release and the upstream trunk. `stale`, a
/// failed import of Git's refs before the read, is the report's first
/// problem, and the answer exits incomplete.
pub(crate) fn run_revision_carries(
    fork: &Fork<'_>,
    registry: &knives::config::Registry,
    (revision, target): (&str, Option<&str>),
    (output, stale): (Output, Option<&str>),
) -> anyhow::Result<Exit> {
    let (mut report, mut exit) = revision_carries(fork, registry, (revision, target))?;
    if let Some(stale) = stale {
        report.problems.insert(0, stale.to_owned());
        exit = Exit::Incomplete;
    }
    print_carries(&report, output)?;
    Ok(exit)
}

/// [`run_revision_carries`]'s report and exit, before any problem of the
/// import ahead of it.
fn revision_carries(
    fork: &Fork<'_>,
    registry: &knives::config::Registry,
    (revision, target): (&str, Option<&str>),
) -> anyhow::Result<(CarriesReport, Exit)> {
    let repo = &fork.name;
    let entry = fork.entry;
    let opened = Repo::open(&fork.checkout.path)?;
    let tip = match opened.resolve_commit(revision) {
        Ok(tip) => tip,
        Err(error) => {
            let report = carries_problem(
                repo,
                revision.to_owned(),
                format!("cannot resolve revision {revision}: {error}"),
            );
            return Ok((report, Exit::Incomplete));
        }
    };
    let trunk_name = entry.trunk_ref();
    let trunk = match opened.resolve_commit(&trunk_name) {
        Ok(trunk) => trunk,
        Err(error) => {
            let report = carries_problem(
                repo,
                carries_revision(revision, &tip),
                format!("cannot resolve upstream trunk {trunk_name}: {error}"),
            );
            return Ok((report, Exit::Incomplete));
        }
    };
    let tips = opened.bookmark_tips()?;
    let all_targets = carriage::targets(
        &tips,
        &entry.release_scheme(),
        (trunk_name.as_str(), trunk.clone()),
        entry.publish_remote(),
    );
    let (mut selected, superseded) = match target {
        Some(target) => match selected_carries_targets(&opened, &all_targets, target) {
            Ok(targets) => (targets, Vec::new()),
            Err(error) => {
                let report = carries_problem(
                    repo,
                    carries_revision(revision, &tip),
                    format!("cannot resolve target {target}: {error}"),
                );
                return Ok((report, Exit::Incomplete));
            }
        },
        None => all_targets
            .into_iter()
            .partition(|target| target.role != TargetRole::SupersededRelease),
    };
    if let (Some(requested), Some(selected_target)) = (target, selected.first_mut())
        && requested == trunk_name
    {
        selected_target.role = TargetRole::UpstreamTrunk;
    }
    let checks = CarriesChecks {
        input: CheckInput::new(&opened, &tip, &trunk),
        fallback: target.unwrap_or(trunk_name.as_str()),
    };
    let mut report = CarriesReport {
        repo: repo.to_string(),
        revision: carries_revision(revision, &tip),
        checks: Vec::with_capacity(selected.len() + superseded.len()),
        notes: Vec::new(),
        problems: Vec::new(),
    };
    checks.append(&mut report, selected);
    let exit = carries_exit(&mut report, &checks, superseded, target);
    if report
        .checks
        .iter()
        .any(|check| check.verdict == CarryVerdict::MergedThenEdited)
    {
        report
            .notes
            .extend(recorded_base_note(fork, registry, revision));
    }
    Ok((report, exit))
}

/// For a merged-then-edited answer about the branch `revision` names, what
/// that branch records it needs (`knives depends`), so a person judging it
/// sees the branch it was built on. A record never decides carriage.
fn recorded_base_note(
    fork: &Fork<'_>,
    registry: &knives::config::Registry,
    revision: &str,
) -> Option<String> {
    let store = knives::store::Store::open(
        knives::store::default_state_path(),
        &registry.former_names(),
        &[&fork.upstream],
    )
    .ok()?;
    let recorded = store.dependencies(&knives::ids::BranchTarget::new(
        fork.upstream.clone(),
        knives::ids::BranchName::new(revision),
    ));
    let on_fork: Vec<String> = recorded
        .iter()
        .filter(|requirement| !matches!(requirement, knives::ids::Requirement::Upstream { .. }))
        .map(ToString::to_string)
        .collect();
    (!on_fork.is_empty()).then(|| {
        format!(
            "{revision} records it needs {}; work there may account for some of what changed, \
             but a record is not read as carriage",
            on_fork.join(", ")
        )
    })
}

/// The outcome: unanswered checks outrank everything; against an explicit
/// `target` every check must carry; bare, a live release or the trunk must,
/// with the superseded releases consulted only after those miss. A miss
/// where a release reaches the revision but work since changed what it
/// brought (merged-then-edited) is no finding to act on blind: it exits
/// incomplete, for a person to judge.
fn carries_exit(
    report: &mut CarriesReport,
    checks: &CarriesChecks<'_>,
    superseded: Vec<Target>,
    target: Option<&str>,
) -> Exit {
    if !report.problems.is_empty() {
        return Exit::Incomplete;
    }
    let carried = if target.is_some() {
        report.checks.iter().all(|check| check.verdict.carried())
    } else {
        if !carries_safe(report) {
            checks.append(report, superseded);
        }
        carries_safe(report)
    };
    if carried {
        Exit::Ok
    } else if report
        .checks
        .iter()
        .any(|check| check.verdict == CarryVerdict::MergedThenEdited)
    {
        Exit::Incomplete
    } else {
        Exit::Findings
    }
}

struct CarriesChecks<'a> {
    input: CheckInput<'a>,
    fallback: &'a str,
}

impl CarriesChecks<'_> {
    fn append(&self, report: &mut CarriesReport, targets: Vec<Target>) {
        for target in targets {
            let target_name = carriage::target_name(&target, self.fallback);
            match carriage::check(&self.input, &target) {
                Ok(check) => {
                    let edited_since = if check.verdict == CarryVerdict::MergedThenEdited {
                        carriage::edited_since(&self.input, &target).unwrap_or_else(|error| {
                            report.notes.push(format!(
                                "cannot list what changed its files in {target_name} since: \
                                 {error}"
                            ));
                            Vec::new()
                        })
                    } else {
                        Vec::new()
                    };
                    report.checks.push(TargetCheck {
                        target: target_name,
                        commit: target.commit,
                        role: target.role,
                        verdict: check.verdict,
                        evidence: check.evidence,
                        edited_since,
                    });
                }
                Err(error) => report
                    .problems
                    .push(format!("cannot check {target_name}: {error}")),
            }
        }
    }
}

fn carries_safe(report: &CarriesReport) -> bool {
    report.checks.iter().any(|check| {
        check.verdict.carried()
            && matches!(
                check.role,
                TargetRole::LiveRelease | TargetRole::UpstreamTrunk
            )
    })
}

fn carries_problem(
    repo: &knives::ids::RepoName,
    revision: String,
    problem: String,
) -> CarriesReport {
    CarriesReport {
        repo: repo.to_string(),
        revision,
        checks: Vec::new(),
        notes: Vec::new(),
        problems: vec![problem],
    }
}

fn selected_carries_targets(
    opened: &Repo,
    known_targets: &[Target],
    target: &str,
) -> anyhow::Result<Vec<Target>> {
    let commit = opened.resolve_commit(target)?;
    let role = known_targets
        .iter()
        .find(|known| known.commit == commit)
        .map_or(TargetRole::SupersededRelease, |known| known.role);
    Ok(vec![Target {
        refs: Vec::new(),
        commit,
        role,
    }])
}

fn carries_revision(revision: &str, tip: &knives::ids::CommitId) -> String {
    format!("{revision} @ {}", tip.short())
}

fn print_carries(report: &CarriesReport, output: Output) -> anyhow::Result<()> {
    if let Some(payload) = knives::cli::machine_payload(output, report)? {
        println!("{payload}");
    } else {
        println!("{}", carriage::render_carries(report));
    }
    Ok(())
}

fn census_exit(report: &CensusReport) -> Exit {
    if !report.problems.is_empty() || report.rows.iter().any(|row| row.in_open_pull.is_none()) {
        Exit::Incomplete
    } else if report.orphans.is_empty() {
        Exit::Ok
    } else {
        Exit::Findings
    }
}

fn print_census(report: &CensusReport, output: Output) -> anyhow::Result<()> {
    if let Some(payload) = knives::cli::machine_payload(output, report)? {
        println!("{payload}");
    } else {
        println!("{}", carriage::render_census(report));
    }
    Ok(())
}
