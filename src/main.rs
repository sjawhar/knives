//! The `knives` binary.
//!
//! Dispatch, the repository selection every command shares, and the report
//! verbs whose work is gather, exit code, render: `status`, `sync`, `audit`,
//! `consumers`, `pushed`, `pr`, `preflight`. The verbs that write — a cut, a
//! rebase, a membership edit, a hand resolution adopted, a file decided at a
//! cut, a branch handed back, a dependency stated — each own a module here:
//! [`release_cut`], [`release_rebase`], [`release_edit`], [`release_adopt`],
//! [`release_decide`], [`branch_verbs`], [`depends`]; the release's content
//! reports are [`release_carries`]. Every command returns an [`Exit`], so the
//! match stays a table.

#![allow(
    clippy::redundant_pub_crate,
    reason = "the verb modules are private to the binary; crate visibility is what their callers in the root have"
)]

mod branch_verbs;
mod depends;
mod ground;
mod release_adopt;
mod release_carries;
mod release_cut;
mod release_decide;
mod release_edit;
mod release_rebase;
mod release_recording;

#[cfg(test)]
mod jj_fixture;
/// The unit tests' environment: the one every integration test runs git, jj
/// and knives in, set once for the process before `main`.
#[cfg(test)]
#[path = "../tests/common/isolation.rs"]
mod test_isolation;

use std::process::ExitCode;

use branch_verbs::{FinishOptions, run_finish, run_track};
use clap::Parser as _;
use ground::{Ground, Scope, Selected, grounded, placed, scan_home};
use knives::bind::Fork;
use knives::cli::{Cli, Command, Exit, LedgerAction, Output, ReleaseAction};
use knives::commands::claim::{Bound, current_identity};
use knives::commands::{
    audit, consumers, hook, ledger, notch, pr, preflight, pushed, register, repos, start, status,
    sync,
};
use knives::config::{Registry, default_config_path, load};
use knives::forge::Forge;
use knives::forge::github::CliForge;
use knives::ids::{BranchName, UpstreamName};
use knives::ledger::{Ledger, Scribe};
use knives::store::{ForkLock, Store, StoreError, SyncLock, default_state_path};
use release_adopt::run_release_adopt;
use release_carries::{run_release_census, run_release_members, run_revision_carries};
use release_cut::{NewBaseArgs, ReleaseInvocation, run_reap, run_release};
use release_decide::run_release_decide;
use release_edit::{ReleaseEdit, run_release_edit};
use release_rebase::run_rebase;

fn main() -> ExitCode {
    let exit = match dispatch() {
        Ok(exit) => exit,
        Err(error) => {
            eprintln!("{}", error_line(&error));
            Exit::Incomplete
        }
    };
    ExitCode::from(send_what_was_written(exit).code())
}

/// Send every entry the command appended to the ledger its fork shares,
/// once, after whatever the command did, however it ended; `exit`, or 3
/// when an entry did not reach its ledger, after a line on stderr for each
/// fork it stayed behind for ([`knives::ledger_sweep::Unsent`]). A sweep
/// log the send could not write is said in one `!!` line, as a claim's
/// change says its problems, since it is the one problem of the send that
/// log cannot hold; it changes no exit.
///
/// Every writer appends through a [`Scribe`], which lists the entry
/// ([`knives::ledger::appended`]), so every write path reaches this; an
/// entry of a fork that shares no ledger is not sent anywhere
/// ([`knives::ledger_sweep::send_now`]). The registry is read again, since
/// `dispatch` hands its copy to the command. A command can remove the
/// directory it ran in (`finish` run from inside the workspace it removes
/// moves to the checkout first, but that move can fail), and git runs in no
/// directory that is gone, so the send then runs in the config home, which
/// holds the ledger.
fn send_what_was_written(exit: Exit) -> Exit {
    let appended = knives::ledger::appended();
    if appended.is_empty() {
        return exit;
    }
    let started = std::time::Instant::now();
    if std::env::current_dir().is_err() {
        let _ = std::env::set_current_dir(knives::config::default_config_home());
    }
    let sent = match load(&default_config_path()) {
        Ok(registry) => knives::ledger_sweep::send_now(
            &knives::ledger::default_ledger_root(),
            &registry,
            &appended,
        ),
        Err(error) => {
            eprintln!(
                "{}",
                error_line(&anyhow::Error::new(error).context(format!(
                    "could not read the registry to send the {} ledger entr{} this command \
                     wrote, which `knives ledger sweep` sends",
                    appended.len(),
                    if appended.len() == 1 { "y" } else { "ies" }
                )))
            );
            return exit.worst(Exit::Incomplete);
        }
    };
    for unsent in &sent.unsent {
        eprintln!("{unsent}");
    }
    if let Some(unlogged) = &sent.unlogged {
        eprintln!("!! {}", knives::ledger::problem_human_text(unlogged));
    }
    if knives::timing::enabled() {
        eprintln!("timing ledger send {}us", started.elapsed().as_micros());
    }
    if sent.unsent.is_empty() {
        exit
    } else {
        exit.worst(Exit::Incomplete)
    }
}

/// The one line a failed command writes to the terminal.
///
/// Every error the dispatch returns passes here, and each carries text this
/// process did not write: jj's and git's stderr through `JjError`, a peer's
/// ledger path through `LedgerError`, a forge's answer, the state file
/// through `StoreError`, the `toml` parser's quotation of `repos.toml`
/// through `ConfigError`, a scanned remote through `BindError`. jj and git
/// print more than one line, so the escape is
/// [`knives::ledger::problem_human_text`]: it folds the lines into one and
/// maps every control character to U+FFFD, which closes the whole channel in
/// this single call.
fn error_line(error: &anyhow::Error) -> String {
    format!(
        "knives: {}",
        knives::ledger::problem_human_text(&format!("{error:#}"))
    )
}

#[allow(
    clippy::too_many_lines,
    reason = "the exhaustive command dispatch is easier to audit as one table"
)]
fn dispatch() -> anyhow::Result<Exit> {
    let cli = Cli::parse();
    let loaded = load(&default_config_path());
    let output = knives::cli::output_format(cli.json, cli.text);
    match cli.command {
        // These act on no fork: a hook event spawns nothing here (the hook
        // binds what its event names), and a vanished cwd is none of their
        // problem. `repos` still takes the sighting — asking what is
        // maintained from inside a fork is a sighting of it — but nothing
        // about it can fail the listing.
        Command::Hook { harness } => Ok(hook::run(harness, loaded)),
        Command::Register { repo, name } => register::run(repo, name, &loaded?),
        Command::Repos => {
            let _ = grounded(&loaded);
            let Some(home) = scan_home() else {
                return Ok(Exit::Usage);
            };
            repos::run(&loaded?, &home, output)
        }
        Command::Gh { args } => match knives::commands::gh::run(&args)? {},
        Command::Consumers { fork, consumer } => {
            let Some(fork) = grounded(&loaded)?.one_fork(fork.as_deref())? else {
                return Ok(Exit::Usage);
            };
            run_consumers(&fork, &consumer, output)
        }
        Command::Pushed { branches, repo } => {
            let ground = grounded(&loaded)?;
            let Some(fork) = ground.one_fork(repo.as_deref())? else {
                return Ok(Exit::Usage);
            };
            run_pushed(ground.registry, &fork, &branches, output)
        }
        Command::Audit {
            repo,
            all,
            no_github,
        } => run_audit(
            grounded(&loaded)?,
            Scope {
                requested: repo.as_deref(),
                all,
            },
            output,
            !no_github,
        ),
        Command::Status {
            repo,
            all,
            verbose,
            no_landed,
            no_github,
        } => run_status(
            grounded(&loaded)?,
            StatusView {
                scope: Scope {
                    requested: repo.as_deref(),
                    all,
                },
                gather: Gather {
                    probe: !no_landed,
                    use_forge: !no_github,
                },
                display: Display { verbose, output },
            },
        ),
        Command::Pr {
            number,
            repo,
            timeline,
        } => {
            let Some(fork) = grounded(&loaded)?.one_fork(repo.as_deref())? else {
                return Ok(Exit::Usage);
            };
            run_pr(&fork, number, timeline, output)
        }
        Command::Sync {
            repo,
            all,
            no_github,
        } => run_sync(
            grounded(&loaded)?,
            Scope {
                requested: repo.as_deref(),
                all,
            },
            output,
            !no_github,
        ),
        Command::Start {
            branch,
            repo,
            why,
            force,
        } => {
            let ground = grounded(&loaded)?;
            let (Some(fork), Some(branch)) =
                (ground.one_fork(repo.as_deref())?, branch_name(&branch))
            else {
                return Ok(Exit::Usage);
            };
            start::run(&fork, &branch, why.as_deref(), force, ground.bound())
        }
        Command::Finish {
            branch,
            repo,
            no_cleanup,
            superseded_by,
            force,
            why,
        } => {
            let ground = grounded(&loaded)?;
            let (Some(fork), Some(branch)) =
                (ground.one_fork(repo.as_deref())?, branch_name(&branch))
            else {
                return Ok(Exit::Usage);
            };
            run_finish(
                &fork,
                &branch,
                &FinishOptions {
                    superseded_by: superseded_by.as_deref(),
                    cleanup: !no_cleanup,
                    force,
                    why: why.as_deref(),
                },
                ground.bound(),
            )
        }
        Command::Track {
            branch,
            pr,
            fork_only,
            forget,
            repo,
        } => {
            let ground = grounded(&loaded)?;
            let (Some(fork), Some(branch)) =
                (ground.one_fork(repo.as_deref())?, branch_name(&branch))
            else {
                return Ok(Exit::Usage);
            };
            run_track(&fork, &branch, pr, fork_only, forget, ground.bound())
        }
        Command::Depends {
            branch,
            on,
            forget,
            repo,
        } => {
            let ground = grounded(&loaded)?;
            let (Some(fork), Some(branch)) =
                (ground.one_fork(repo.as_deref())?, branch_name(&branch))
            else {
                return Ok(Exit::Usage);
            };
            depends::run(
                &fork,
                &branch,
                &depends::Change {
                    on: &on,
                    forget: &forget,
                },
                ground.bound(),
            )
        }
        Command::Notch {
            subject,
            message,
            evidence,
            disposition,
            dispositions,
            events,
            verify,
            pr,
            repo,
        } => {
            if subject
                .as_deref()
                .is_some_and(|name| name.trim().is_empty())
            {
                eprintln!("subject cannot be empty");
                return Ok(Exit::Usage);
            }
            let ground = grounded(&loaded)?;
            let Some(fork) = ground.one_fork(repo.as_deref())? else {
                return Ok(Exit::Usage);
            };
            notch::run(
                &notch::Request {
                    fork: &fork,
                    bound: ground.bound(),
                    subject: subject.as_deref(),
                    message: message.as_deref(),
                    evidence: &evidence,
                    pr,
                    disposition: disposition.as_deref(),
                    dispositions,
                    events,
                    verify,
                },
                output,
            )
        }
        Command::Ledger { action } => match action {
            LedgerAction::Sweep => ledger::run_sweep(output, loaded),
            LedgerAction::Migrate { dry_run } => ledger::run_migrate(output, dry_run, loaded),
            LedgerAction::Retain { repo } => {
                let ground = grounded(&loaded)?;
                let Some(fork) = ground.one_fork(repo.as_deref())? else {
                    return Ok(Exit::Usage);
                };
                ledger::run_retain(&fork, output)
            }
        },
        Command::Preflight { repo } => {
            let ground = grounded(&loaded)?;
            let Some(fork) = ground.one_fork(repo.as_deref())? else {
                return Ok(Exit::Usage);
            };
            run_preflight(ground.registry, &fork)
        }
        Command::Release {
            action,
            repo,
            consumer,
            series,
        } => {
            let ground = grounded(&loaded)?;
            let Some(fork) = ground.one_fork(repo.as_deref())? else {
                return Ok(Exit::Usage);
            };
            // The refusal names the series the caller asked for, as `{:?}`
            // writes it, and the labels the registry holds: an argument of
            // this run and registry values, so neither is escaped here.
            let selected = match series.as_deref().map(|name| fork.entry.for_series(name)) {
                None => None,
                Some(Ok(entry)) => Some(entry),
                Some(Err(message)) => {
                    eprintln!("{}: {message}", fork.name);
                    return Ok(Exit::Usage);
                }
            };
            let fork = match &selected {
                Some(entry) => knives::bind::Fork { entry, ..fork },
                None => fork,
            };
            // Membership needs every series' base; one missing would hand its
            // branches to whichever series is left, so nothing proceeds.
            let unresolved = knives::release_model::unresolved_bases(
                &knives::jj::Repo::open(&fork.checkout.path)?,
                fork.entry,
            );
            // A base is the `trunk_ref` the registry states for each series:
            // a registry value, like every other, and not escaped here.
            if !unresolved.is_empty() {
                println!(
                    "{}: release series base {} does not resolve; fetch it, or set the series' \
                     base_remote to the remote that holds it, before any release verb",
                    fork.name,
                    unresolved.join(", ")
                );
                return Ok(Exit::Incomplete);
            }
            let extra: Vec<&std::path::Path> =
                consumer.iter().map(std::path::PathBuf::as_path).collect();
            dispatch_release(&fork, action, &extra, output, ground.bound())
        }
    }
}

/// The branch a verb acts on, or `None` after saying why the name is not one.
fn branch_name(typed: &str) -> Option<BranchName> {
    match BranchName::parse(typed) {
        Ok(branch) => Some(branch),
        Err(reason) => {
            eprintln!("{reason}");
            None
        }
    }
}

/// Census the checkouts that consume one fork's releases.
fn run_consumers(
    fork: &Fork<'_>,
    extras: &[std::path::PathBuf],
    output: Output,
) -> anyhow::Result<Exit> {
    let mut slugs = fork.entry.consumers.clone();
    slugs.sort();
    slugs.dedup();
    let mut locals = extras.to_vec();
    locals.sort();
    locals.dedup();
    let forge = CliForge;
    let cache_root = knives::forge_cache::cache_root();
    let heads = knives::consumer_pins::ConsumerHeadMemo::default();
    let report = consumers::gather(&consumers::Request {
        fork,
        slugs: &slugs,
        locals: &locals,
        forge: &forge,
        cache_root: cache_root.as_deref(),
        heads: &heads,
    });
    if let Some(payload) = knives::cli::machine_payload(output, &report)? {
        println!("{payload}");
    } else {
        println!("{}", consumers::render(&report));
    }
    Ok(consumers::exit_for(&report))
}

/// Reconcile one fork's local bookmarks with the live refs on their owning remotes.
fn run_pushed(
    registry: &Registry,
    fork: &Fork<'_>,
    branches: &[String],
    output: Output,
) -> anyhow::Result<Exit> {
    let pulled = knives::ledger_sweep::pull(registry, &[&fork.upstream]);
    let store = Store::open(
        default_state_path(),
        &registry.former_names(),
        &[&fork.upstream],
    )?;
    let mut report = pushed::gather(fork, &store, branches);
    report
        .problems
        .extend(pulled.problems_with_store(&store, &fork.upstream));
    if let Some(payload) = knives::cli::machine_payload(output, &report)? {
        println!("{payload}");
    } else {
        println!("{}", pushed::render(&report));
    }
    Ok(pushed::exit_for(&report))
}

/// Reconcile every requested fork's remote refs, release records, and anonymous heads.
fn run_audit(
    ground: Ground<'_>,
    scope: Scope<'_>,
    output: Output,
    use_forge: bool,
) -> anyhow::Result<Exit> {
    let registry = ground.registry;
    let chosen = match ground.selected(scope)? {
        Ok(chosen) => chosen,
        Err(exit) => return Ok(exit),
    };
    let forks = placed(&chosen);
    let pulled = knives::ledger_sweep::pull(registry, &forks);
    let store = open_store_for(registry, &chosen, &forks)?;
    let cli_forge = CliForge;
    let forge = use_forge.then_some(&cli_forge as &dyn Forge);
    let cache_root = knives::forge_cache::cache_root();
    let workers = parallelism();
    let mut worst = Exit::Ok;
    let mut reports = Vec::with_capacity(chosen.len());
    for chosen in &chosen {
        let mut report = match chosen {
            Selected::Bound(fork) if store.unreadable(&fork.upstream).is_some() => {
                let mut report = audit::Report::new(fork.name.to_string());
                report
                    .problems
                    .extend(unreadable_problem(&store, &fork.upstream));
                report
            }
            Selected::Bound(fork) => audit::gather(&audit::AuditInput {
                fork,
                store: &store,
                forge,
                cache_root: cache_root.as_deref(),
                workers,
            }),
            Selected::Unplaced { name, problem, .. } => {
                let mut report = audit::Report::new(name.to_string());
                report.problems.push(problem.clone());
                report
            }
        };
        let upstream = chosen.upstream();
        report
            .problems
            .extend(pulled.problems_with_store(&store, &upstream));
        worst = worst.worst(audit::exit_for(&report));
        reports.push(report);
    }
    knives::cli::emit_reports(output, scope.all, &reports, |reports| {
        knives::cli::joined(reports, "\n", audit::render)
    })?;
    Ok(worst)
}

/// Plan, curate or cut a release.
///
/// `bound` is the registry and the entry the current directory is inside;
/// every action pulls the ledger through the registry's destinations, and
/// one that writes the ledger derives who is acting from both.
///
/// Every verb that writes reads what it decides from under its fork's lock
/// ([`ForkLock`]), as `track` and `depends` do, so the locked reads and
/// writes of two writes about one fork take turns: concurrent records of one
/// name write one event, and each later one reads it. Each takes the lock
/// itself once it has asked the network what it asks: the pull of the
/// ledger and the consumers' pins ([`knives::commands::release::fetch`]),
/// and what `adopt` fetches and `rebase` asks the forge. A reap asks
/// nothing, so it takes the lock here and holds it until its last write.
/// Every verb that records a write (a cut, `cut --at`, a fixed branch's
/// record, `cut --corrects`, `adopt`, `include`, `drop`, `advance`, and
/// `rebase` with its drop of landed members) holds it for two passes
/// ([`release_recording::record_in_two_passes`]): it releases it for the
/// write's ref push, then takes it again and repeats its checks under it
/// before moving bookmarks or appending its events, and holds it until its
/// last write.
/// `decide` records no write: it pulls the ledger, then takes the lock for
/// the commit it reads and the one event it appends. A plan and `members`
/// record no write and take no lock, though the import below may record a
/// jj operation for them, as for every verb.
///
/// Every verb reads the release branch from jj's view of the checkout, and
/// knives reads that view without the import of Git's refs that a plain jj
/// command makes first: after a plain `git push` of the release branch, the
/// view still names the old commit, and a cut judged it and refused the
/// pushed commit as dropped work (INFRA-10245). So every verb first imports
/// Git's refs ([`knives::jj::import_git_refs`]), before it opens the
/// repository, with jj's automatic abandonment off, so the import moves
/// bookmarks and abandons and rewrites no commit. It records an operation
/// only where Git's refs differ from jj's view, or where jj merges
/// divergent operations first, as any jj command does. A verb that records
/// a write imports again under the lock before each of its passes
/// ([`release_recording::record_in_two_passes`]), so a plain push made
/// while the lock was let go is in the view its confirming pass judges.
///
/// The import of a ref jj has not seen keeps the commit it names under a
/// `refs/jj/keep/` ref, so a stale `packed-refs.lock` fails it. A plan and
/// `members` read and write nothing else, so for them a failed import is
/// no error: they still answer, from the view as jj last imported it, and
/// name the failed import as one of their problems, so they exit
/// incomplete and a `--json` reader sees it ([`import_for_a_read`]). Every
/// other verb writes, and fails there.
#[allow(
    clippy::too_many_arguments,
    reason = "the fork, the action, the extra consumers, the output format and the cwd binding are independent inputs"
)]
#[allow(
    clippy::too_many_lines,
    reason = "one match arm per release action, each only a call"
)]
fn dispatch_release(
    fork: &Fork<'_>,
    action: Option<ReleaseAction>,
    extra_consumers: &[&std::path::Path],
    output: Output,
    bound: Bound<'_>,
) -> anyhow::Result<Exit> {
    let stale = if matches!(action, None | Some(ReleaseAction::Members { .. })) {
        import_for_a_read(fork)
    } else {
        knives::jj::import_git_refs(&fork.checkout.path)?;
        None
    };
    let stale = stale.as_deref();
    let _lock = matches!(action, Some(ReleaseAction::Reap))
        .then(|| ForkLock::acquire(&fork.upstream))
        .transpose()?;
    match action {
        None => {
            let exit = run_release(fork, extra_consumers, &ReleaseInvocation::Plan, bound)?;
            Ok(stale.map_or(exit, |problem| {
                println!("!! {}", knives::ledger::problem_human_text(problem));
                exit.worst(Exit::Incomplete)
            }))
        }
        Some(ReleaseAction::Cut {
            name,
            allow_drop,
            allow_loss,
            at,
            predecessor,
            member,
            tree,
            corrects,
            new_base,
            new_base_proof,
        }) => run_release(
            fork,
            extra_consumers,
            &ReleaseInvocation::Cut {
                name,
                allow_drop,
                allow_loss,
                at,
                predecessor,
                member,
                tree,
                corrects,
                // The grammar asks for both halves together
                // ([`knives::cli::ReleaseAction::Cut`]), so the invocation
                // carries the one object they are.
                new_base: new_base
                    .zip(new_base_proof)
                    .map(|(reason, proof)| Box::new(NewBaseArgs { reason, proof })),
            },
            bound,
        ),
        Some(ReleaseAction::Rebase { reference, no_drop }) => {
            let cache_root = knives::forge_cache::cache_root();
            run_rebase(
                fork,
                reference.as_deref(),
                no_drop,
                extra_consumers,
                cache_root.as_deref(),
                bound,
            )
        }
        Some(ReleaseAction::Members {
            reference,
            verify,
            carries,
            census,
            no_github,
        }) => {
            // The parser keeps `--census` apart from REF, `--carries` and
            // `--verify`, so a census request never has a target to lose here.
            match (census, carries.as_deref()) {
                (true, _) => run_release_census(fork, no_github, (output, stale)),
                (false, Some(revision)) => run_revision_carries(
                    fork,
                    bound.registry,
                    (revision, reference.as_deref()),
                    (output, stale),
                ),
                (false, None) => run_release_members(
                    fork,
                    bound.registry,
                    (reference.as_deref(), verify),
                    (output, stale),
                ),
            }
        }
        Some(ReleaseAction::Reap) => run_reap(fork, output, bound),
        Some(ReleaseAction::Include {
            branch,
            why,
            allow_loss,
        }) => run_release_edit(
            fork,
            extra_consumers,
            (&ReleaseEdit::Include { branch, why }, allow_loss.as_deref()),
            bound,
        ),
        Some(ReleaseAction::Drop {
            branch,
            why,
            allow_loss,
        }) => run_release_edit(
            fork,
            extra_consumers,
            (&ReleaseEdit::Drop { branch, why }, allow_loss.as_deref()),
            bound,
        ),
        Some(ReleaseAction::Advance {
            branches,
            from,
            allow_loss,
        }) => {
            let branches = branches.into_iter().map(BranchName::new).collect();
            let edit = (
                &ReleaseEdit::Advance { branches, from },
                allow_loss.as_deref(),
            );
            run_release_edit(fork, extra_consumers, edit, bound)
        }
        Some(ReleaseAction::Adopt {
            reference,
            why,
            allow_loss,
        }) => run_release_adopt(
            fork,
            extra_consumers,
            (reference.as_deref(), why.as_deref(), allow_loss.as_deref()),
            bound,
        ),
        Some(ReleaseAction::Decide {
            release,
            at,
            path,
            evidence,
            resolution_only,
        }) => run_release_decide(
            fork,
            (&release, &at, &path, &evidence),
            resolution_only,
            bound,
        ),
    }
}

/// Import Git's refs for a release verb that only reads, a plan or
/// `members`, and return the problem a failed import leaves the read: the
/// read goes on with jj's view as jj last imported it, since a stale
/// `packed-refs.lock` refuses the keep ref the import of a new ref writes,
/// and the read itself takes no ref lock. The problem is raw text; each
/// report escapes its problems where it prints them.
fn import_for_a_read(fork: &Fork<'_>) -> Option<String> {
    knives::jj::import_git_refs(&fork.checkout.path)
        .err()
        .map(|error| {
            format!(
                "importing Git's refs failed, so this answer reads jj's view as jj last imported \
                 it, without any ref a plain Git command changed since: {error}"
            )
        })
}

/// The ledger writer for a command acting on `fork`, from the fork the current
/// directory is `bound` to.
///
/// The owner is resolved exactly as a claim's is, so one agent's events and its
/// claims carry the same name and a reader can join them. The writer publishes
/// to the fork's publish remote ([`knives::config::RepoEntry::publish_remote`]):
/// a recording command publishes each release write there before it records it
/// ([`knives::ledger_retention::Publication`]), and the writer appends no event
/// of a write that was not published.
fn scribe_for(fork: &Fork<'_>, bound: Bound<'_>) -> anyhow::Result<Scribe> {
    Ok(Scribe::new(
        Ledger::for_fork(fork),
        fork.upstream.clone(),
        fork.checkout.path.clone(),
        current_identity(bound)?.owner,
    )
    .publishing_to(fork.entry.publish_remote()))
}

/// The store a many-fork report reads: one fork's unreadable ledger is that
/// fork's row ([`Store::open_each`]) when there is more than one row, and the
/// command's failure when there is one, as every single-fork command fails.
fn open_store_for(
    registry: &Registry,
    chosen: &[Selected<'_>],
    forks: &[&UpstreamName],
) -> anyhow::Result<Store> {
    let former = registry.former_names();
    Ok(if chosen.len() > 1 {
        Store::open_each(default_state_path(), &former, forks)?
    } else {
        Store::open(default_state_path(), &former, forks)?
    })
}

/// [`open_store_for`] for a report that writes the state file once it has
/// asked the network, as one row of a report of `many` rows or of one: opened
/// with no lock, for the writer to take its fork's itself
/// ([`Store::reread_locked`]).
fn open_store_unlocked(
    registry: &Registry,
    many: bool,
    fork: &UpstreamName,
) -> Result<Store, StoreError> {
    let former = registry.former_names();
    if many {
        Store::open_each(default_state_path(), &former, &[fork])
    } else {
        Store::open(default_state_path(), &former, &[fork])
    }
}

/// The problem a fork's row carries when its ledger could not be read.
fn unreadable_problem(store: &Store, upstream: &UpstreamName) -> Option<String> {
    store
        .unreadable(upstream)
        .map(|error| format!("ledger unavailable: {error}"))
}

/// How a report is produced and shown.
#[derive(Debug, Clone, Copy)]
struct StatusView<'a> {
    scope: Scope<'a>,
    /// What the report gathers, as opposed to how it is displayed.
    gather: Gather,
    display: Display,
}

#[derive(Debug, Clone, Copy)]
struct Gather {
    probe: bool,
    use_forge: bool,
}

#[derive(Debug, Clone, Copy)]
struct Display {
    verbose: bool,
    output: knives::cli::Output,
}

/// How many threads to run at once, from the machine's own answer.
fn parallelism() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
}
/// Headroom under the forge's documented 100-concurrent-request cap.
const MAX_REPO_WORKERS: usize = 64;

fn worker_budget(repositories: usize, parallelism: usize) -> (usize, usize) {
    let repo_workers = repositories.clamp(1, parallelism.min(MAX_REPO_WORKERS));
    let probe_workers = (parallelism / repo_workers).max(1);
    (repo_workers, probe_workers)
}

fn run_pr(
    fork: &Fork<'_>,
    number: u64,
    timeline: bool,
    output: knives::cli::Output,
) -> anyhow::Result<Exit> {
    let repo = &fork.name;
    let forge = CliForge;
    let cache_root = knives::forge_cache::cache_root();
    let report = pr::gather(&pr::Request {
        fork,
        number,
        forge: &forge,
        cache_root: cache_root.as_deref(),
        timeline,
    })?;
    let Some(report) = report else {
        eprintln!("{repo}: the forge did not report #{number}");
        return Ok(Exit::Incomplete);
    };
    if let Some(payload) = knives::cli::machine_payload(output, &report)? {
        println!("{payload}");
    } else {
        println!("{}", pr::render(&report));
    }
    Ok(pr::exit_for(&report))
}

/// One repository's row in the status document, with the timings of the gather
/// that produced it when one did.
///
/// A repository that cannot be gathered is still a row: its report carries the
/// error as a problem, so one broken registry entry does not swallow every other
/// repository's answer. An entry the scan did not place carries the scan's
/// reasons instead, and nothing is opened for it.
fn status_row(
    chosen: &Selected<'_>,
    gather: impl FnOnce(&Fork<'_>) -> anyhow::Result<(status::Report, status::Timings)>,
) -> (status::Report, Option<status::Timings>) {
    match chosen {
        Selected::Bound(fork) => match gather(fork) {
            Ok((report, timings)) => (report, Some(timings)),
            Err(error) => (
                status::Report {
                    repo: fork.name.to_string(),
                    trunk: fork.entry.trunk().to_owned(),
                    problems: vec![format!("could not gather: {error:#}")],
                    ..status::Report::default()
                },
                None,
            ),
        },
        Selected::Unplaced {
            name,
            entry,
            problem,
        } => (
            status::Report {
                repo: name.to_string(),
                trunk: entry.trunk().to_owned(),
                problems: vec![problem.clone()],
                ..status::Report::default()
            },
            None,
        ),
    }
}

fn run_status(ground: Ground<'_>, view: StatusView<'_>) -> anyhow::Result<Exit> {
    let StatusView {
        scope,
        gather: Gather { probe, use_forge },
        display: Display { verbose, output },
    } = view;
    let registry = ground.registry;
    let chosen = match ground.selected(scope)? {
        Ok(list) => list,
        Err(exit) => return Ok(exit),
    };
    let forks = placed(&chosen);
    let pulled = knives::ledger_sweep::pull(registry, &forks);
    let store = open_store_for(registry, &chosen, &forks)?;
    let cli_forge = CliForge;
    let forge: Option<&dyn Forge> = if use_forge { Some(&cli_forge) } else { None };
    let cache_root = knives::forge_cache::cache_root();
    let cache = cache_root.as_deref();

    // Bounded on both axes, because they multiply: repositories are chunked
    // across at most `repo_workers` threads, and each of those divides the
    // machine's parallelism among its probes. Spawning one thread per repository
    // instead would put a ten-repo registry's probe threads at ten times the
    // budget, and this work is index reads and repository handles, not idle
    // waiting. Chunked rather than queued for the same reason the probes are: the
    // bound is the point and a queue would be a dependency.
    let (repo_workers, probe_workers) = worker_budget(chosen.len(), parallelism());
    let chunk = chosen.len().div_ceil(repo_workers).max(1);
    let store = &store;
    let rows: Vec<(status::Report, Option<status::Timings>)> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(repo_workers);
        for slice in chosen.chunks(chunk) {
            handles.push((
                slice,
                scope.spawn(move || {
                    slice
                        .iter()
                        .map(|chosen| {
                            status_row(chosen, |fork| {
                                if let Some(problem) = unreadable_problem(store, &fork.upstream) {
                                    return Ok((
                                        status::Report {
                                            repo: fork.name.to_string(),
                                            trunk: fork.entry.trunk().to_owned(),
                                            problems: vec![problem],
                                            ..status::Report::default()
                                        },
                                        status::Timings::default(),
                                    ));
                                }
                                status::gather_timed(
                                    fork,
                                    store,
                                    &status::Options {
                                        probe,
                                        forge,
                                        cache,
                                        registry: Some(registry),
                                        workers: probe_workers,
                                    },
                                )
                            })
                        })
                        .collect::<Vec<_>>()
                }),
            ));
        }
        handles
            .into_iter()
            .flat_map(|(slice, handle)| {
                handle.join().unwrap_or_else(|_| {
                    slice
                        .iter()
                        .map(|chosen| {
                            status_row(chosen, |fork| {
                                Err(anyhow::anyhow!("gathering {} panicked", fork.name))
                            })
                        })
                        .collect()
                })
            })
            .collect()
    });

    // One document per invocation: an array under `--all`, the object otherwise.
    let mut worst = Exit::Ok;
    let mut reports = Vec::with_capacity(rows.len());
    let backlog = pulled.backlog();
    for ((mut report, timings), chosen) in rows.into_iter().zip(&chosen) {
        let upstream = chosen.upstream();
        report.problems.extend(pulled.problems_for(&upstream));
        report.notes.extend(backlog.for_fork(&upstream));
        // stderr, so a timed run's stdout is still the report a script parses.
        if let Some(timings) = timings
            && knives::timing::enabled()
        {
            eprintln!("{}", timings.line(&report.repo));
        }
        worst = worst.worst(status::exit_for(&report));
        reports.push(report);
    }
    knives::cli::emit_reports(output, scope.all, &reports, |reports| {
        knives::cli::joined(reports, "\n\n", |report| {
            status::render::render(report, verbose)
        })
    })?;
    Ok(worst)
}

fn run_preflight(registry: &Registry, fork: &Fork<'_>) -> anyhow::Result<Exit> {
    // Convention digests and claims only: no branch statement is asked about.
    // A digest records what this run read, whatever another run decided, so
    // no fork's lock is held across the forge calls below; the save replays
    // the digests onto the file as it is then.
    let mut store = Store::open(default_state_path(), &registry.former_names(), &[])?;
    let forge = CliForge;
    let cache_root = knives::forge_cache::cache_root();
    let report = preflight::gather(preflight::GatherInput {
        fork,
        store: &mut store,
        forge: &forge,
        cache: cache_root.as_deref(),
    });
    println!("{}", preflight::render(&report));
    store.save()?;
    Ok(preflight::exit_for(&report))
}

fn run_sync(
    ground: Ground<'_>,
    scope: Scope<'_>,
    output: knives::cli::Output,
    use_forge: bool,
) -> anyhow::Result<Exit> {
    let registry = ground.registry;
    let upstream = ground.bound().upstream.cloned();
    let chosen = match ground.sync_targets(scope)? {
        Ok(list) => list,
        Err(exit) => return Ok(exit),
    };
    let bound = Bound {
        registry,
        upstream: upstream.as_ref(),
    };
    let forks = placed(&chosen);
    let many = chosen.len() > 1;
    let pulled = knives::ledger_sweep::pull(registry, &forks);
    let cli_forge = CliForge;
    let forge = use_forge.then_some(&cli_forge as &dyn Forge);
    let cache_root = knives::forge_cache::cache_root();

    let mut worst = Exit::Ok;
    let mut reports = Vec::with_capacity(chosen.len());
    for chosen in &chosen {
        // A repository that cannot be synced is still a row in the document,
        // carrying the error as a problem; the repositories before it already
        // fetched and wrote their events, and their rows are not lost to it.
        // Each row holds its fork's sync lock for the whole row, so two syncs
        // of one fork take turns and each reads what the other recorded
        // ([`SyncLock`]), and takes its fork's lock for its writes alone, once
        // it has fetched and asked the forge ([`sync::sync_repo`]), so a sync
        // of every fork keeps no other writer of a fork waiting on a fetch or
        // the forge; another sync keeping the fork past the wait is that
        // row's problem.
        let (mut report, store) = match chosen {
            Selected::Bound(fork) => {
                let opened = SyncLock::acquire(&fork.upstream)
                    .map_err(StoreError::from)
                    .and_then(|lock| {
                        open_store_unlocked(registry, many, &fork.upstream)
                            .map(|store| (lock, store))
                    });
                match opened {
                    Ok((_sync, mut store)) => {
                        let report = if store.unreadable(&fork.upstream).is_some() {
                            sync::Report {
                                repo: fork.name.to_string(),
                                problems: unreadable_problem(&store, &fork.upstream)
                                    .into_iter()
                                    .collect(),
                                ..sync::Report::default()
                            }
                        } else {
                            scribe_for(fork, bound)
                                .and_then(|scribe| {
                                    sync::sync_repo(sync::SyncInput {
                                        fork,
                                        store: &mut store,
                                        forge,
                                        scribe: &scribe,
                                        cache: cache_root.as_deref(),
                                    })
                                })
                                .unwrap_or_else(|error| sync::Report {
                                    repo: fork.name.to_string(),
                                    problems: vec![format!("could not sync: {error:#}")],
                                    ..sync::Report::default()
                                })
                        };
                        (report, Some(store))
                    }
                    // A fork whose store could not be opened is that fork's
                    // row when there are others: the forks before it already
                    // synced and wrote, and their rows are not lost to it.
                    Err(error) if many => (
                        sync::Report {
                            repo: fork.name.to_string(),
                            problems: vec![format!("could not sync: {error}")],
                            ..sync::Report::default()
                        },
                        None,
                    ),
                    Err(error) => return Err(error.into()),
                }
            }
            Selected::Unplaced { name, problem, .. } => (
                sync::Report {
                    repo: name.to_string(),
                    problems: vec![problem.clone()],
                    ..sync::Report::default()
                },
                None,
            ),
        };
        let upstream = chosen.upstream();
        report.problems.extend(store.as_ref().map_or_else(
            || pulled.problems_for(&upstream),
            |store| pulled.problems_with_store(store, &upstream),
        ));
        worst = worst.worst(sync::exit_for(&report));
        reports.push(report);
    }
    knives::cli::emit_reports(output, scope.all, &reports, |reports| {
        knives::cli::joined(reports, "\n", sync::render)
    })?;
    Ok(worst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_budget_caps_large_repository_sets_under_the_forge_limit() {
        let (repo_workers, probe_workers) = worker_budget(101, 101);

        assert_eq!(repo_workers, MAX_REPO_WORKERS);
        assert!(repo_workers <= MAX_REPO_WORKERS);
        assert!(probe_workers >= 1);
    }

    #[test]
    fn an_error_reaches_the_terminal_with_every_control_character_escaped() {
        // What jj hands back: two lines, and a bookmark name that carried an
        // escape sequence into the message.
        let error = anyhow::anyhow!(
            "command `jj` failed: Concurrent modification detected\nError: no bookmark \
             \u{1b}[2Jmain\u{7} here"
        );

        let line = error_line(&error);

        assert_eq!(
            line,
            "knives: command `jj` failed: Concurrent modification detected; Error: no bookmark \
             \u{fffd}[2Jmain\u{fffd} here"
        );
    }
}
